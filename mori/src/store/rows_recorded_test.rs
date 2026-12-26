//! Compare the store ABI with an independent SQLite read on the same handle.
//! Set MORI_STORE_TEST_DB to repeat the comparison on a published index.

use rusqlite::{Connection, ffi::sqlite3};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::{env, ptr, slice};

#[repr(C)]
struct Node {
    id: i64,
    project: *const c_char,
    label: *const c_char,
    name: *const c_char,
    qualified_name: *const c_char,
    file_path: *const c_char,
    start_line: c_int,
    end_line: c_int,
    properties: *const c_char,
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_alloc_init();
    fn cbm_store_open_memory() -> *mut c_void;
    fn cbm_store_open_path_query(path: *const c_char) -> *mut c_void;
    fn cbm_store_get_db(store: *mut c_void) -> *mut sqlite3;
    fn cbm_store_close(store: *mut c_void);
    fn cbm_store_find_nodes_by_label(
        store: *mut c_void,
        project: *const c_char,
        label: *const c_char,
        out: *mut *mut Node,
        count: *mut c_int,
    ) -> c_int;
    fn cbm_store_free_nodes(nodes: *mut Node, count: c_int);
}

#[test]
fn nodes_by_label_in_scan_order() -> Result<(), Box<dyn std::error::Error>> {
    // SQLite allocator registration has to precede every SQLite call in
    // this process. Other tests can already have opened connections.
    const CHILD: &str = "MORI_STORE_ROWS_CHILD";
    if env::var_os(CHILD).is_none() {
        let test = concat!(module_path!(), "::nodes_by_label_in_scan_order");
        let (_, test) = test.split_once("::").expect("a crate name");
        let status = std::process::Command::new(env::current_exe()?)
            .args(["--exact", "--nocapture", test])
            .env(CHILD, "1")
            .status()?;
        assert!(status.success(), "store comparison failed with {status}");
        return Ok(());
    }
    // SAFETY: Only this test runs in the fresh child process.
    unsafe { cbm_alloc_init() };
    compare(None)?;
    if let Some(path) = env::var_os("MORI_STORE_TEST_DB") {
        compare(Some(&CString::new(path.as_encoded_bytes())?))?;
    }
    Ok(())
}

fn compare(path: Option<&CStr>) -> rusqlite::Result<()> {
    // SAFETY: The path lives through open. We close after dropping the borrow.
    let store = unsafe {
        match path {
            Some(path) => cbm_store_open_path_query(path.as_ptr()),
            None => cbm_store_open_memory(),
        }
    };
    assert!(!store.is_null());
    // SAFETY: The open store owns this handle throughout the comparison.
    let db = unsafe { Connection::from_handle(cbm_store_get_db(store))? };
    if path.is_none() {
        db.execute_batch(
            "INSERT INTO projects VALUES ('p', '', ''), ('other', '', '');
             INSERT INTO nodes (project,label,name,qualified_name,file_path,
                                start_line,end_line,properties) VALUES
             ('p','Function','z','a.z','a',3,4,'{}'),
             ('p','File','a','a','a',1,5,'{}'),
             ('other','Function','x','x','x',1,2,'{}'),
             ('p','Function','a','b.a',NULL,6,9,'{ \"test\": true }');",
        )?;
    }
    let project: String = db.query_row(
        "SELECT project FROM nodes WHERE label='Function' GROUP BY project
         ORDER BY count(*) DESC LIMIT 1",
        [],
        |row| row.get(0),
    )?;
    let project = CString::new(project)?;
    let mut nodes = ptr::null_mut();
    let mut count = 0;
    // SAFETY: Both inputs are terminated and the outputs are writable.
    let status = unsafe {
        cbm_store_find_nodes_by_label(
            store,
            project.as_ptr(),
            c"Function".as_ptr(),
            &mut nodes,
            &mut count,
        )
    };
    assert_eq!(status, 0);
    assert!(count >= 2 && !nodes.is_null());
    {
        let mut stmt = db.prepare(
            "SELECT id, project, label, name, qualified_name, file_path, \
             start_line, end_line, properties FROM nodes \
             WHERE project = ?1 AND label = ?2;",
        )?;
        let mut rows =
            stmt.query([project.to_str().expect("project"), "Function"])?;
        // SAFETY: A successful read returns count contiguous rows until free.
        for node in unsafe { slice::from_raw_parts(nodes, count as usize) } {
            let row = rows.next()?.expect("extra native row");
            assert_eq!(node.id, row.get::<_, i64>(0)?);
            assert_eq!(node.start_line, row.get::<_, i32>(6)?);
            assert_eq!(node.end_line, row.get::<_, i32>(7)?);
            for (column, field) in [
                (1, node.project),
                (2, node.label),
                (3, node.name),
                (4, node.qualified_name),
                (5, node.file_path),
                (8, node.properties),
            ] {
                // SAFETY: Non-null text belongs to this live node.
                let actual = (!field.is_null())
                    .then(|| unsafe { CStr::from_ptr(field).to_bytes() });
                assert_eq!(actual, row.get_ref(column)?.as_bytes_or_null()?);
            }
        }
        assert!(rows.next()?.is_none());
    }
    drop(db);
    // SAFETY: Return each allocation once after its last borrow.
    unsafe {
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(store);
    }
    Ok(())
}
