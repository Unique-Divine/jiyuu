//! Native ownership for coverage rows, checkout metadata and graph writes.
use crate::{
    ffi_output::{c_str, lend, write, written},
    store_coverage::{self as coverage, Writer},
    store_rows::{Node, Text},
};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::{self, null_mut},
};
type Store = *mut c_void;
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Row {
    pub(crate) fields: [Text; 3],
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Meta {
    pub(crate) fields: [Text; 5],
    pub(crate) stored: i32,
    pub(crate) total: i32,
    pub(crate) version: i32,
    pub(crate) hashes: bool,
    pub(crate) unresolved: bool,
    pub(crate) checkout: Text,
}
use crate::store_rows::Edge;
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_get_db(s: Store) -> *mut sqlite3;
    fn cbm_store_upsert_project(s: Store, p: Text, root: Text) -> i32;
    fn cbm_store_upsert_node(s: Store, row: *const Node) -> i64;
    fn cbm_store_insert_edge(s: Store, row: *const Edge) -> i64;
    fn store_set_error_sqlite(s: Store, op: Text);
    fn iso_now(buf: *mut c_char, len: usize);
    fn cbm_mem_strdup(class: i32, s: Text) -> Text;
    fn cbm_free(class: i32, p: *mut c_void);
    fn cbm_log(level: i32, msg: Text, ...);
}
const STORE: i32 = 10;
unsafe fn bytes<'a>(p: Text) -> &'a [u8] {
    if p.is_null() {
        return b"";
    }
    // SAFETY: The caller lends a terminated input for this operation.
    unsafe { CStr::from_ptr(p) }.to_bytes()
}
unsafe fn connection(s: Store) -> Option<Connection> {
    // SAFETY: All statements end before the caller may close the store.
    unsafe {
        let p = cbm_store_get_db(s);
        if p.is_null() {
            return None;
        }
        Connection::from_handle(p).ok()
    }
}
unsafe fn error(s: Store, op: &CStr) -> i32 {
    // SAFETY: The store copies the operation name immediately.
    if !op.is_empty() {
        unsafe { store_set_error_sqlite(s, c_str(op)) }
    }
    -1
}
struct Shadow {
    store: Store,
    project: CString,
    count: i32,
}
impl Writer for Shadow {
    fn project(&mut self, shadow: &[u8]) -> coverage::Result<()> {
        self.project = CString::new(shadow).map_err(|_| c"")?;
        // SAFETY: The writer lives only while the native store is borrowed.
        if unsafe {
            cbm_store_upsert_project(
                self.store,
                c_str(&self.project),
                c_str(c""),
            )
        } != 0
        {
            return Err(c"");
        }
        Ok(())
    }
    fn node(
        &mut self,
        label: &'static CStr,
        name: &[u8],
        qualified: &[u8],
        path: &[u8],
        props: &[u8],
    ) -> coverage::Result<i64> {
        let [name, qualified, path, props] =
            [name, qualified, path, props].map(CString::new);
        let (Ok(name), Ok(qualified), Ok(path), Ok(props)) =
            (name, qualified, path, props)
        else {
            return Err(c"");
        };
        let row = Node {
            project: c_str(&self.project),
            label: c_str(label),
            name: c_str(&name),
            qualified_name: c_str(&qualified),
            file_path: c_str(&path),
            properties: c_str(&props),
            ..Node::default()
        };
        // SAFETY: The row and all referenced fields outlive the synchronous insert.
        let id = unsafe { cbm_store_upsert_node(self.store, lend(&row)) };
        (id > 0).then_some(id).ok_or(c"")
    }
    fn edge(
        &mut self,
        parent: i64,
        child: i64,
        kind: &'static CStr,
    ) -> coverage::Result<()> {
        let row = Edge {
            id: 0,
            project: c_str(&self.project),
            source: parent,
            target: child,
            kind: c_str(kind),
            props: c_str(c"{}"),
        };
        // SAFETY: The row references only live project and static strings.
        let id = unsafe { cbm_store_insert_edge(self.store, lend(&row)) };
        (id > 0).then_some(()).ok_or(c"")
    }
    fn report(&mut self, op: &'static CStr) {
        // SAFETY: Called before rollback while the store is still live.
        unsafe {
            error(self.store, op);
        }
    }
    fn timing(&mut self, elapsed: [u128; 5], bytes: usize) {
        let [a, b, c, d, e, n, size] = [
            elapsed[0],
            elapsed[1],
            elapsed[2],
            elapsed[3],
            elapsed[4],
            self.count as u128,
            bytes as u128,
        ]
        .map(|v| CString::new(v.to_string()).expect("decimal counter"));
        // SAFETY: Log key/value pairs are terminated by a null pointer.
        unsafe {
            cbm_log(
                1,
                c_str(c"publish.timing.coverage"),
                c_str(c"del"),
                c_str(&a),
                c_str(c"rows"),
                c_str(&b),
                c_str(c"prune"),
                c_str(&c),
                c_str(c"meta"),
                c_str(&d),
                c_str(c"commit"),
                c_str(&e),
                c_str(c"row_count"),
                c_str(&n),
                c_str(c"detail_bytes"),
                c_str(&size),
                ptr::null::<c_char>(),
            )
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_coverage_shadow_project(
    out: *mut c_char,
    size: usize,
    project: Text,
) {
    if out.is_null() || size == 0 {
        return;
    }
    // SAFETY: Copy at most size-1 bytes of the name plus its terminator.
    unsafe {
        let name = [bytes(project), b"::missed"].concat();
        let n = name.len().min(size - 1);
        ptr::copy_nonoverlapping(name.as_ptr(), out.cast(), n);
        out.add(n).write(0);
        written(out, n + 1)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_coverage_replace_ex(
    s: Store,
    p: Text,
    rows: *const Row,
    n: i32,
    meta: *const Meta,
) -> i32 {
    if p.is_null() || n < 0 || n > 0 && rows.is_null() {
        return -1;
    }
    // SAFETY: All n records and optional metadata are borrowed through commit.
    // The shadow writer never outlives this store call.
    unsafe {
        let Some(db) = connection(s) else { return -1 };
        let input = (0..n).filter_map(|i| {
            let [path, kind, detail] = (*rows.add(i as usize)).fields;
            if path.is_null() || kind.is_null() {
                return None;
            }
            Some([bytes(path), bytes(kind), bytes(detail)])
        });
        let meta = meta.as_ref().map(|m| coverage::Meta {
            fields: m.fields.map(|p| bytes(p)),
            stored: m.stored,
            total: m.total,
            version: m.version,
            hashes: m.hashes,
            unresolved: m.unresolved,
            checkout: Some(bytes(m.checkout)),
        });
        let mut now = [0; 64];
        iso_now(now.as_mut_ptr(), now.len());
        let mut writer = Shadow {
            store: s,
            project: CString::default(),
            count: n,
        };
        coverage::replace(
            &db,
            bytes(p),
            input,
            meta,
            bytes(now.as_ptr()),
            &mut writer,
        )
        .map_or_else(|op| error(s, op), |_| 0)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_coverage_replace(
    s: Store,
    p: Text,
    rows: *const Row,
    n: i32,
) -> i32 {
    // SAFETY: Identical row contract with absent metadata.
    unsafe { cbm_store_coverage_replace_ex(s, p, rows, n, ptr::null()) }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_free_coverage(
    rows: *mut Row,
    count: i32,
) {
    if rows.is_null() {
        return;
    }
    // SAFETY: The caller returns an initialized libc array and all field copies.
    unsafe {
        for i in 0..count {
            for p in (*rows.add(i as usize)).fields {
                libc::free(p.cast_mut().cast())
            }
        }
        libc::free(rows.cast())
    }
}

unsafe fn query(
    s: Store,
    p: Text,
    filter: Option<(&str, Text)>,
    out: *mut *mut Row,
    count: *mut i32,
) -> i32 {
    if out.is_null() || count.is_null() {
        return -1;
    }
    // SAFETY: Inputs remain borrowed for the query. Both output slots are
    // writable, and a partial allocation is never transferred.
    unsafe {
        write(out, null_mut());
        write(count, 0);
        if p.is_null() || filter.is_some_and(|(_, v)| v.is_null()) {
            return -1;
        }
        let Some(db) = connection(s) else { return -1 };
        let rows = match coverage::read(
            &db,
            bytes(p),
            filter.map(|(sql, v)| (sql, bytes(v))),
        ) {
            Ok(rows) => rows,
            Err(op) => return error(s, op),
        };
        let n = rows.len();
        let data = libc::calloc(n.max(1), size_of::<Row>()).cast::<Row>();
        if data.is_null() {
            return -1;
        }
        for (i, row) in rows.into_iter().enumerate() {
            let mut failed = false;
            let fields = row.map(|v| {
                let Some(v) = v else { return ptr::null() };
                let p = libc::strdup(c_str(&v));
                failed |= p.is_null();
                p.cast_const()
            });
            write(data.add(i), Row { fields });
            if failed {
                cbm_store_free_coverage(data, i as i32 + 1);
                return -1;
            }
        }
        write(out, data);
        write(count, n as i32)
    }
    0
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_coverage_get(
    s: Store,
    p: Text,
    out: *mut *mut Row,
    count: *mut i32,
) -> i32 {
    // SAFETY: Forward the caller's input and output slots unchanged.
    unsafe { query(s, p, None, out, count) }
}
macro_rules! targeted {
    ($name:ident,$sql:ident) => {
        #[unsafe(no_mangle)]
        pub(crate) unsafe extern "C" fn $name(
            s: Store,
            p: Text,
            key: Text,
            out: *mut *mut Row,
            count: *mut i32,
        ) -> i32 {
            // SAFETY: The selector is a caller-owned string, borrowed until return.
            unsafe { query(s, p, Some((coverage::sql::$sql, key)), out, count) }
        }
    };
}
targeted!(cbm_store_coverage_get_path, PATH);
targeted!(cbm_store_coverage_get_scope, SCOPE);
targeted!(cbm_store_coverage_get_unresolved_path, UNRESOLVED);

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_coverage_has_unresolved_candidate(
    s: Store,
    p: Text,
    key: Text,
    out: *mut bool,
) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: The caller supplies a writable bool and two borrowed strings.
    unsafe {
        write(out, false);
        if p.is_null() || key.is_null() {
            return -1;
        }
        let Some(db) = connection(s) else { return -1 };
        match coverage::has_candidate(&db, bytes(p), bytes(key)) {
            Ok(found) => {
                write(out, found);
                0
            }
            Err(op) => error(s, op),
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_coverage_meta_clear(out: *mut Meta) {
    // SAFETY: Checkout uses STORE. All other owned fields use libc.
    unsafe {
        if let Some(m) = out.as_mut() {
            for field in m.fields {
                libc::free(field.cast_mut().cast())
            }
            cbm_free(STORE, m.checkout.cast_mut().cast());
            write(m, Meta::default())
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_coverage_meta_get(
    s: Store,
    p: Text,
    out: *mut Meta,
) -> i32 {
    if out.is_null() {
        return -1;
    }
    // SAFETY: The caller supplies one writable metadata row and a borrowed key.
    // On failure, clear all partial copies with their matching allocator.
    unsafe {
        write(out, Meta::default());
        if p.is_null() {
            return -1;
        }
        let Some(db) = connection(s) else { return -1 };
        let m = match coverage::metadata(&db, bytes(p)) {
            Err(op) => return error(s, op),
            Ok(None) => return -2,
            Ok(Some(m)) => m,
        };
        let fields = m.fields.map(|v| libc::strdup(c_str(&v)).cast_const());
        let checkout = m
            .checkout
            .as_ref()
            .map_or(ptr::null(), |v| cbm_mem_strdup(STORE, c_str(v)));
        write(
            out,
            Meta {
                fields,
                checkout,
                stored: m.stored,
                total: m.total,
                version: m.version,
                hashes: m.hashes,
                unresolved: m.unresolved,
            },
        );
        if fields.contains(&ptr::null())
            || m.checkout.is_some() && checkout.is_null()
        {
            cbm_store_coverage_meta_clear(out);
            return -1;
        }
    }
    0
}
