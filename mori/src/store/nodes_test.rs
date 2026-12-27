use crate::store_rows::{Node, Text};
use crate::{
    store_coverage_ffi::{
        cbm_store_coverage_meta_clear, cbm_store_coverage_meta_get,
    },
    store_projects_ffi::cbm_store_get_project,
};
use rusqlite::ffi::*;
use std::{
    ffi::{CStr, c_char, c_void},
    mem::size_of_val,
    ptr::null_mut,
};
type Store = *mut c_void;
type Strings = *mut *mut c_char;
type Cancel = Option<unsafe extern "C" fn(Store) -> bool>;
use super::{
    cbm_store_node_scan_close, cbm_store_node_scan_next,
    cbm_store_node_scan_open, cbm_store_node_scan_paged,
};
use crate::{
    store_coverage_ffi::{Meta, Row},
    store_projects_ffi::Project,
};
#[derive(Default)]
struct Probe {
    calls: i32,
    cancel_on_call: i32,
}
unsafe extern "C" fn file_outline_cancel_probe(p: Store) -> bool {
    // SAFETY: The caller keeps a unique probe for the query.
    let probe = unsafe { &mut *p.cast::<Probe>() };
    probe.calls += 1;
    probe.calls >= probe.cancel_on_call
}
unsafe fn text<'a>(p: Text) -> &'a CStr {
    assert!(!p.is_null());
    // SAFETY: The caller keeps the terminated field live during comparison.
    unsafe { CStr::from_ptr(p) }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Edge {
    id: i64,
    project: Text,
    source_id: i64,
    target_id: i64,
    kind: Text,
    properties_json: Text,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct HashRow {
    project: Text,
    rel_path: Text,
    sha256: Text,
    mtime_ns: i64,
    size: i64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SurfaceRow {
    project: Text,
    rel_path: Text,
    surface_sha: Text,
    defs_json: Text,
    ref_bloom: *const c_void,
    ref_bloom_len: i32,
    config_ctx: Text,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct OutlineRow {
    name: Text,
    label: Text,
    qualified_name: Text,
    start_line: i32,
    end_line: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Link {
    rel_path: Text,
    line: i32,
    syntax: Text,
    raw: Text,
    reason: Text,
}
unsafe extern "C" {
    fn cbm_node_free_fields(row: *mut Node);
    fn cbm_project_free_fields(p: *mut Project);
    fn cbm_store_check_integrity(s: Store) -> bool;
    fn cbm_store_check_integrity_verdict(s: Store) -> i32;
    fn cbm_store_clear_file_hash(row: *mut HashRow);
    fn cbm_store_close(s: Store);
    fn cbm_store_count_edges(s: Store, project: Text) -> i32;
    fn cbm_store_count_nodes(s: Store, p: Text) -> i32;
    fn cbm_store_coverage_get(
        s: Store,
        p: Text,
        out: *mut *mut Row,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_coverage_get_path(
        s: Store,
        p: Text,
        key: Text,
        out: *mut *mut Row,
        n: *mut i32,
    ) -> i32;
    fn cbm_store_coverage_get_scope(
        s: Store,
        p: Text,
        key: Text,
        out: *mut *mut Row,
        n: *mut i32,
    ) -> i32;
    fn cbm_store_coverage_replace(
        s: Store,
        p: Text,
        rows: *const Row,
        n: i32,
    ) -> i32;
    fn cbm_store_coverage_replace_ex(
        s: Store,
        p: Text,
        rows: *const Row,
        n: i32,
        meta: *const Meta,
    ) -> i32;
    fn cbm_store_delete_file_hash(s: Store, project: Text, path: Text) -> i32;
    fn cbm_store_delete_lsp_surfaces(s: Store, project: Text) -> i32;
    fn cbm_store_delete_nodes_by_file(s: Store, p: Text, file: Text) -> i32;
    fn cbm_store_delete_nodes_by_label(s: Store, p: Text, label: Text) -> i32;
    fn cbm_store_delete_nodes_by_project(s: Store, p: Text) -> i32;
    fn cbm_store_delete_project(s: Store, name: Text) -> i32;
    fn cbm_store_doc_links_replace(
        s: Store,
        project: Text,
        rows: *const Link,
        count: i32,
    ) -> i32;
    fn cbm_store_drop_indexes(s: Store) -> i32;
    fn cbm_store_error(s: Store) -> Text;
    fn cbm_store_exec(s: Store, sql: Text) -> i32;
    fn cbm_store_find_edges_by_url_path(
        s: Store,
        project: Text,
        keyword: Text,
        out: *mut *mut Edge,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_find_node_by_id(s: Store, id: i64, out: *mut Node) -> i32;
    fn cbm_store_find_node_by_qn(
        s: Store,
        p: Text,
        qn: Text,
        out: *mut Node,
    ) -> i32;
    fn cbm_store_find_node_by_qn_any(s: Store, qn: Text, out: *mut Node) -> i32;
    fn cbm_store_find_nodes(
        s: Store,
        p: Text,
        out: *mut *mut Node,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_find_nodes_by_file(
        s: Store,
        p: Text,
        key: Text,
        out: *mut *mut Node,
        n: *mut i32,
    ) -> i32;
    fn cbm_store_find_nodes_by_file_overlap(
        store: Store,
        project: Text,
        file: Text,
        start: i32,
        end: i32,
        out: *mut *mut Node,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_find_nodes_by_label(
        s: Store,
        p: Text,
        key: Text,
        out: *mut *mut Node,
        n: *mut i32,
    ) -> i32;
    fn cbm_store_find_nodes_by_name(
        s: Store,
        p: Text,
        key: Text,
        out: *mut *mut Node,
        n: *mut i32,
    ) -> i32;
    fn cbm_store_find_nodes_by_qn_base(
        store: Store,
        project: Text,
        base: Text,
        suffix: bool,
        out: *mut *mut Node,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_find_nodes_by_qn_suffix(
        store: Store,
        project: Text,
        suffix: Text,
        out: *mut *mut Node,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_free_coverage(rows: *mut Row, count: i32);
    fn cbm_store_free_dependent_files(p: Strings, n: i32);
    fn cbm_store_free_edges(p: *mut Edge, n: i32);
    fn cbm_store_free_file_hashes(rows: *mut HashRow, count: i32);
    fn cbm_store_free_file_outline(rows: *mut OutlineRow, count: i32);
    fn cbm_store_free_lsp_surfaces(rows: *mut SurfaceRow, count: i32);
    fn cbm_store_free_nodes(rows: *mut Node, count: i32);
    fn cbm_store_free_projects(p: *mut Project, count: i32);
    fn cbm_store_get_db(s: Store) -> *mut sqlite3;
    fn cbm_store_get_dependent_files(
        s: Store,
        project: Text,
        files: *const Text,
        n: i32,
        out: *mut Strings,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_get_file_hash(
        s: Store,
        project: Text,
        path: Text,
        out: *mut HashRow,
    ) -> i32;
    fn cbm_store_get_file_hashes(
        s: Store,
        project: Text,
        out: *mut *mut HashRow,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_get_file_outline(
        store: Store,
        project: Text,
        file: Text,
        labels: *const Text,
        n: i32,
        limit: i32,
        offset: i32,
        cancel: Cancel,
        context: Store,
        out: *mut *mut OutlineRow,
        count: *mut i32,
        total: *mut i32,
    ) -> i32;
    fn cbm_store_get_lsp_surfaces(
        s: Store,
        project: Text,
        out: *mut *mut SurfaceRow,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_insert_edge(s: Store, e: *const Edge) -> i64;
    fn cbm_store_list_projects(
        s: Store,
        out: *mut *mut Project,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_node_degree(
        s: Store,
        id: i64,
        incoming: *mut i32,
        outgoing: *mut i32,
    );
    fn cbm_store_open_memory() -> Store;
    fn cbm_store_upsert_file_hash(
        s: Store,
        project: Text,
        path: Text,
        hash: Text,
        mtime_ns: i64,
        size: i64,
    ) -> i32;
    fn cbm_store_upsert_file_hash_batch(
        s: Store,
        rows: *const HashRow,
        count: i32,
    ) -> i32;
    fn cbm_store_upsert_lsp_surface_batch(
        s: Store,
        rows: *const SurfaceRow,
        count: i32,
    ) -> i32;
    fn cbm_store_upsert_node(s: Store, p: *const Node) -> i64;
    fn cbm_store_upsert_project(s: Store, name: Text, root: Text) -> i32;
}
const CBM_STORE_OK: i32 = 0;
const CBM_STORE_ERR: i32 = -1;
const CBM_STORE_NOT_FOUND: i32 = -2;
const CBM_STORE_CANCELLED: i32 = -3;
const CBM_STORE_SCAN_LIMIT: i32 = -4;
const CBM_STORE_FILE_OUTLINE_MAX_LIMIT: i32 = 200;
const CBM_STORE_FILE_OUTLINE_MAX_TEXT_BYTES: usize = 262144;
const CBM_INTEGRITY_OK: i32 = 0;
const CBM_INTEGRITY_CORRUPT: i32 = 1;
const CBM_INTEGRITY_TRANSIENT: i32 = 2;
const CBM_NOT_FOUND: i32 = -1;
#[test]
fn store_doc_links_rejected_insert_preserves_rows_and_error() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        let mut link = Link {
            rel_path: c"old.md".as_ptr(),
            reason: c"missing".as_ptr(),
            ..Default::default()
        };
        assert_eq!(
            cbm_store_doc_links_replace(s, c"p".as_ptr(), &link, 1),
            CBM_STORE_OK
        );
        let db = cbm_store_get_db(s);
        assert_eq!(sqlite3_exec(db,c"CREATE TRIGGER reject_link BEFORE INSERT ON doc_link_unresolved BEGIN SELECT RAISE(ABORT, 'rejected link'); END;".as_ptr(),None,null_mut(),null_mut()),SQLITE_OK);
        link.rel_path = c"new.md".as_ptr();
        assert_eq!(
            cbm_store_doc_links_replace(s, c"p".as_ptr(), &link, 1),
            CBM_STORE_ERR
        );
        let retained =
            !libc::strstr(cbm_store_error(s), c"rejected link".as_ptr())
                .is_null();
        assert!(sqlite3_get_autocommit(db) != 0);
        let mut stmt = null_mut::<sqlite3_stmt>();
        assert_eq!(
            sqlite3_prepare_v2(
                db,
                c"SELECT rel_path FROM doc_link_unresolved".as_ptr(),
                -1,
                &mut stmt,
                null_mut()
            ),
            SQLITE_OK
        );
        assert_eq!(sqlite3_step(stmt), SQLITE_ROW);
        assert_eq!(
            text(sqlite3_column_text(stmt, 0) as *const c_char),
            c"old.md"
        );
        assert_eq!(sqlite3_step(stmt), SQLITE_DONE);
        sqlite3_finalize(stmt);
        cbm_store_close(s);
        assert!(retained);
    }
}
#[test]
fn store_open_memory() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        cbm_store_close(s);
    }
}
#[test]
fn store_close_null() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        cbm_store_close(null_mut());
    }
}
#[test]
fn store_open_memory_twice() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s1 = cbm_store_open_memory();
        let s2 = cbm_store_open_memory();
        assert!(!s1.is_null());
        assert!(!s2.is_null());
        cbm_store_close(s1);
        cbm_store_close(s2);
    }
}
#[test]
fn store_project_crud() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        let mut rc = cbm_store_upsert_project(
            s,
            c"myproject".as_ptr(),
            c"/home/user/myproject".as_ptr(),
        );
        assert_eq!(rc, CBM_STORE_OK);
        let mut p = Project::default();
        rc = cbm_store_get_project(s, c"myproject".as_ptr(), &mut p);
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(p.name), c"myproject");
        assert_eq!(text(p.root_path), c"/home/user/myproject");
        assert!(!p.indexed_at.is_null());
        cbm_project_free_fields(&mut p);
        let mut projects = null_mut::<Project>();
        let mut count = 0;
        rc = cbm_store_list_projects(s, &mut projects, &mut count);
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 1);
        assert_eq!(text((*projects).name), c"myproject");
        cbm_store_free_projects(projects, count);
        let mut p2 = Project::default();
        rc = cbm_store_get_project(s, c"nonexistent".as_ptr(), &mut p2);
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        cbm_store_close(s);
    }
}
#[test]
fn store_project_update() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/old/path".as_ptr());
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/new/path".as_ptr());
        let mut p = Project::default();
        cbm_store_get_project(s, c"test".as_ptr(), &mut p);
        assert_eq!(text(p.root_path), c"/new/path");
        cbm_project_free_fields(&mut p);
        let mut projects = null_mut::<Project>();
        let mut count = 0;
        cbm_store_list_projects(s, &mut projects, &mut count);
        assert_eq!(count, 1);
        cbm_store_free_projects(projects, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_project_delete() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let mut rc = cbm_store_delete_project(s, c"test".as_ptr());
        assert_eq!(rc, CBM_STORE_OK);
        let mut p = Project::default();
        rc = cbm_store_get_project(s, c"test".as_ptr(), &mut p);
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        cbm_store_close(s);
    }
}
unsafe fn qn_lookup_node(
    s: *mut c_void,
    name: *const c_char,
    qn: *const c_char,
) {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Method".as_ptr(),
            name,
            qualified_name: qn,
            file_path: c"a.java".as_ptr(),
            start_line: 1,
            end_line: 2,
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);
    }
}
#[test]
fn store_qn_suffix_is_literal() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        qn_lookup_node(s, c"my_func".as_ptr(), c"test.a.my_func".as_ptr());
        qn_lookup_node(s, c"myXfunc".as_ptr(), c"test.a.myXfunc".as_ptr());
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        assert_eq!(
            cbm_store_find_nodes_by_qn_suffix(
                s,
                c"test".as_ptr(),
                c"my_func".as_ptr(),
                &mut nodes,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 1);
        assert_eq!(text((*nodes).qualified_name), c"test.a.my_func");
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_qn_suffix_is_unbounded() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let mut leaf = [0; 601];
        libc::memset(
            leaf.as_mut_ptr().cast(),
            b'a' as i32,
            size_of_val(&leaf) - 1,
        );
        leaf[(size_of_val(&leaf) - 1) as usize] = b'\0' as c_char;
        let mut long_qn = [0; 640];
        let mut long_suffix = [0; 640];
        libc::snprintf(
            long_qn.as_mut_ptr(),
            size_of_val(&long_qn),
            c"test.m.%s".as_ptr(),
            leaf.as_mut_ptr(),
        );
        libc::snprintf(
            long_suffix.as_mut_ptr(),
            size_of_val(&long_suffix),
            c"m.%s".as_ptr(),
            leaf.as_mut_ptr(),
        );
        qn_lookup_node(s, leaf.as_mut_ptr(), long_qn.as_mut_ptr());
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        assert_eq!(
            cbm_store_find_nodes_by_qn_suffix(
                s,
                c"test".as_ptr(),
                long_suffix.as_mut_ptr(),
                &mut nodes,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 1);
        assert_eq!(text((*nodes).qualified_name), text(long_qn.as_mut_ptr()));
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_qn_base_finds_overloads_only() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        qn_lookup_node(s, c"work".as_ptr(), c"test.S.work(int)".as_ptr());
        qn_lookup_node(s, c"work".as_ptr(), c"test.S.work(String)".as_ptr());
        qn_lookup_node(s, c"work".as_ptr(), c"test.S.work".as_ptr());
        qn_lookup_node(s, c"workx".as_ptr(), c"test.S.workx(int)".as_ptr());
        qn_lookup_node(s, c"operator()".as_ptr(), c"test.S.operator()".as_ptr());
        qn_lookup_node(s, c"Work".as_ptr(), c"test.C.Work<T>(T)".as_ptr());
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        assert_eq!(
            cbm_store_find_nodes_by_qn_base(
                s,
                c"test".as_ptr(),
                c"test.S.work".as_ptr(),
                false,
                &mut nodes,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 2);
        cbm_store_free_nodes(nodes, count);
        assert_eq!(
            cbm_store_find_nodes_by_qn_base(
                s,
                c"test".as_ptr(),
                c"S.work".as_ptr(),
                true,
                &mut nodes,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 2);
        cbm_store_free_nodes(nodes, count);
        assert_eq!(
            cbm_store_find_nodes_by_qn_base(
                s,
                c"test".as_ptr(),
                c"test.C.Work".as_ptr(),
                false,
                &mut nodes,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 1);
        cbm_store_free_nodes(nodes, count);
        assert_eq!(
            cbm_store_find_nodes_by_qn_base(
                s,
                c"test".as_ptr(),
                c"test.S.operator".as_ptr(),
                false,
                &mut nodes,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 0);
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_crud() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Foo".as_ptr(),
            qualified_name: c"test.main.Foo".as_ptr(),
            file_path: c"main.go".as_ptr(),
            start_line: 10,
            end_line: 20,
            properties: c"{\"signature\":\"func Foo(x int) error\"}".as_ptr(),
            ..Default::default()
        };
        let id = cbm_store_upsert_node(s, &n);
        assert!(id > 0);
        let mut found = Node::default();
        let mut rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.main.Foo".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(found.name), c"Foo");
        assert_eq!(text(found.label), c"Function");
        assert_eq!(text(found.file_path), c"main.go");
        assert_eq!(found.start_line, 10);
        assert_eq!(found.end_line, 20);
        assert!(!found.properties.is_null());
        cbm_node_free_fields(&mut found);
        let mut found2 = Node::default();
        rc = cbm_store_find_node_by_id(s, id, &mut found2);
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(found2.qualified_name), c"test.main.Foo");
        cbm_node_free_fields(&mut found2);
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        rc = cbm_store_find_nodes_by_name(
            s,
            c"test".as_ptr(),
            c"Foo".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 1);
        assert_eq!(text((*nodes).name), c"Foo");
        cbm_store_free_nodes(nodes, count);
        let cnt = cbm_store_count_nodes(s, c"test".as_ptr());
        assert_eq!(cnt, 1);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_dedup() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Foo".as_ptr(),
            qualified_name: c"test.main.Foo".as_ptr(),
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Foo".as_ptr(),
            qualified_name: c"test.main.Foo".as_ptr(),
            properties: c"{\"updated\":true}".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n1);
        cbm_store_upsert_node(s, &n2);
        let cnt = cbm_store_count_nodes(s, c"test".as_ptr());
        assert_eq!(cnt, 1);
        let mut found = Node::default();
        cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.main.Foo".as_ptr(),
            &mut found,
        );
        assert!(!found.properties.is_null());
        assert!(!libc::strstr(found.properties, c"updated".as_ptr()).is_null());
        cbm_node_free_fields(&mut found);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_find_by_label() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"A".as_ptr(),
            qualified_name: c"test.A".as_ptr(),
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Class".as_ptr(),
            name: c"B".as_ptr(),
            qualified_name: c"test.B".as_ptr(),
            ..Default::default()
        };
        let n3 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"C".as_ptr(),
            qualified_name: c"test.C".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n1);
        cbm_store_upsert_node(s, &n2);
        cbm_store_upsert_node(s, &n3);
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        let mut rc = cbm_store_find_nodes_by_label(
            s,
            c"test".as_ptr(),
            c"Function".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 2);
        cbm_store_free_nodes(nodes, count);
        rc = cbm_store_find_nodes_by_label(
            s,
            c"test".as_ptr(),
            c"Class".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 1);
        assert_eq!(text((*nodes).name), c"B");
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
unsafe fn scan_str_same(a: *const c_char, b: *const c_char) -> bool {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        a.is_null() && b.is_null()
            || !a.is_null() && !b.is_null() && libc::strcmp(a, b) == 0
    }
}
unsafe fn scan_node_same(a: *const Node, b: *const Node) -> bool {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let (a, b) = (&*a, &*b);
        a.id == b.id
            && scan_str_same(a.project, b.project)
            && scan_str_same(a.label, b.label)
            && scan_str_same(a.name, b.name)
            && scan_str_same(a.qualified_name, b.qualified_name)
            && scan_str_same(a.file_path, b.file_path)
            && a.start_line == b.start_line
            && a.end_line == b.end_line
            && scan_str_same(a.properties, b.properties)
    }
}
unsafe fn scan_matches_eager(
    s: *mut c_void,
    project: *const c_char,
    label: *const c_char,
    batch: i32,
    paged: *mut bool,
) -> i32 {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let mut eager = null_mut::<Node>();
        let mut n = 0;
        let rc = if !label.is_null() {
            cbm_store_find_nodes_by_label(s, project, label, &mut eager, &mut n)
        } else {
            cbm_store_find_nodes(s, project, &mut eager, &mut n)
        };
        if rc != CBM_STORE_OK {
            return -1;
        }
        let scan = cbm_store_node_scan_open(s, project, label);
        *paged = cbm_store_node_scan_paged(scan);
        let mut buf = [Node::default(); 64];
        let mut seen = 0;
        let mut same = !scan.is_null() && (batch <= 64);
        let mut got = 0;
        while (same
            && (cbm_store_node_scan_next(
                scan,
                buf.as_mut_ptr(),
                batch,
                &mut got,
            ) == CBM_STORE_OK))
            && (got > 0)
        {
            for i in 0..got {
                same = (same && (seen < n))
                    && scan_node_same(
                        &buf[i as usize],
                        &(*eager.add(seen as usize)),
                    );
                cbm_node_free_fields(&mut buf[i as usize]);
                seen += 1;
            }
            let mut other = null_mut::<Node>();
            let mut other_n = 0;
            cbm_store_find_nodes(s, project, &mut other, &mut other_n);
            cbm_store_free_nodes(other, other_n);
            cbm_store_find_nodes_by_label(
                s,
                project,
                c"Class".as_ptr(),
                &mut other,
                &mut other_n,
            );
            cbm_store_free_nodes(other, other_n);
        }
        same = (same
            && (cbm_store_node_scan_next(
                scan,
                buf.as_mut_ptr(),
                batch,
                &mut got,
            ) == CBM_STORE_OK))
            && (got == 0);
        cbm_store_node_scan_close(scan);
        cbm_store_free_nodes(eager, n);
        if same && (seen == n) { n } else { -1 }
    }
}
#[test]
fn store_node_scan_streams_eager_scan_order() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let scan_nodes = 60;
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        cbm_store_upsert_project(s, c"other".as_ptr(), c"/tmp/other".as_ptr());
        let labels =
            [c"Function".as_ptr(), c"Class".as_ptr(), c"Method".as_ptr()];
        let files = [
            c"b.c".as_ptr(),
            c"a.c".as_ptr(),
            c"".as_ptr(),
            c"c.c".as_ptr(),
        ];
        let mut in_test = 0;
        let mut test_functions = 0;
        let mut other_methods = 0;
        for i in 0..scan_nodes {
            let other = (i % 4) == 3;
            let mut name = [0; 32];
            let mut qn = [0; 64];
            let mut props = [0; 64];
            libc::snprintf(
                name.as_mut_ptr(),
                size_of_val(&name),
                c"n%d".as_ptr(),
                (i * 17) % 40,
            );
            libc::snprintf(
                qn.as_mut_ptr(),
                size_of_val(&qn),
                c"%s.n%d".as_ptr(),
                if other {
                    c"other".as_ptr()
                } else {
                    c"test".as_ptr()
                },
                i,
            );
            libc::snprintf(
                props.as_mut_ptr(),
                size_of_val(&props),
                c"{\"complexity\":%d}".as_ptr(),
                i,
            );
            let n = Node {
                project: if other {
                    c"other".as_ptr()
                } else {
                    c"test".as_ptr()
                },
                label: labels[(i % 3) as usize],
                name: name.as_mut_ptr(),
                qualified_name: qn.as_mut_ptr(),
                file_path: files[((i / 2) % 4) as usize],
                start_line: i,
                end_line: (i + 5),
                properties: if i % 5 != 0 {
                    props.as_mut_ptr()
                } else {
                    null_mut()
                },
                ..Default::default()
            };
            assert!(cbm_store_upsert_node(s, &n) > 0);
            in_test += if other { 0 } else { 1 };
            test_functions += if !other && ((i % 3) == 0) { 1 } else { 0 };
            other_methods += if other && ((i % 3) == 2) { 1 } else { 0 };
        }
        assert_eq!(
            cbm_store_exec(
                s,
                c"UPDATE nodes SET file_path = NULL WHERE start_line % 7 = 0;"
                    .as_ptr()
            ),
            0
        );
        let mut eager = null_mut::<Node>();
        let mut eager_n = 0;
        assert_eq!(
            cbm_store_find_nodes(s, c"test".as_ptr(), &mut eager, &mut eager_n),
            CBM_STORE_OK
        );
        assert!((eager_n > 0) && (*eager).file_path.is_null());
        cbm_store_free_nodes(eager, eager_n);
        let batches = [1, 3, 64];
        let mut paged = false;
        for batch in batches {
            assert_eq!(
                scan_matches_eager(
                    s,
                    c"test".as_ptr(),
                    null_mut(),
                    batch,
                    &mut paged
                ),
                in_test
            );
            assert!(paged);
            assert_eq!(
                scan_matches_eager(
                    s,
                    c"test".as_ptr(),
                    c"Function".as_ptr(),
                    batch,
                    &mut paged
                ),
                test_functions
            );
            assert!(paged);
            assert_eq!(
                scan_matches_eager(
                    s,
                    c"other".as_ptr(),
                    null_mut(),
                    batch,
                    &mut paged
                ),
                (scan_nodes - in_test)
            );
            assert_eq!(
                scan_matches_eager(
                    s,
                    c"other".as_ptr(),
                    c"Method".as_ptr(),
                    batch,
                    &mut paged
                ),
                other_methods
            );
            assert_eq!(
                scan_matches_eager(
                    s,
                    c"test".as_ptr(),
                    c"NoSuchLabel".as_ptr(),
                    batch,
                    &mut paged
                ),
                0
            );
            assert_eq!(
                scan_matches_eager(
                    s,
                    c"missing".as_ptr(),
                    null_mut(),
                    batch,
                    &mut paged
                ),
                0
            );
        }
        assert_eq!(cbm_store_drop_indexes(s), 0);
        assert_eq!(
            scan_matches_eager(s, c"test".as_ptr(), null_mut(), 3, &mut paged),
            in_test
        );
        assert!(!paged);
        assert_eq!(
            scan_matches_eager(
                s,
                c"test".as_ptr(),
                c"Function".as_ptr(),
                3,
                &mut paged
            ),
            test_functions
        );
        assert!(!paged);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_find_by_file() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"A".as_ptr(),
            qualified_name: c"test.A".as_ptr(),
            file_path: c"main.go".as_ptr(),
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"B".as_ptr(),
            qualified_name: c"test.B".as_ptr(),
            file_path: c"util.go".as_ptr(),
            ..Default::default()
        };
        let n3 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"C".as_ptr(),
            qualified_name: c"test.C".as_ptr(),
            file_path: c"main.go".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n1);
        cbm_store_upsert_node(s, &n2);
        cbm_store_upsert_node(s, &n3);
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        let rc = cbm_store_find_nodes_by_file(
            s,
            c"test".as_ptr(),
            c"main.go".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 2);
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_file_outline_is_filtered_stable_bounded_and_cancellable_issue469() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        assert_eq!(
            cbm_store_upsert_project(
                s,
                c"outline".as_ptr(),
                c"/tmp/outline".as_ptr()
            ),
            CBM_STORE_OK
        );
        let nodes = [
            Node {
                project: c"outline".as_ptr(),
                label: c"Method".as_ptr(),
                name: c"omega".as_ptr(),
                qualified_name: c"outline.main.omega".as_ptr(),
                file_path: c"main.c".as_ptr(),
                start_line: 30,
                end_line: 33,
                ..Default::default()
            },
            Node {
                project: c"outline".as_ptr(),
                label: c"Module".as_ptr(),
                name: c"main".as_ptr(),
                qualified_name: c"outline.main".as_ptr(),
                file_path: c"main.c".as_ptr(),
                start_line: 1,
                end_line: 80,
                ..Default::default()
            },
            Node {
                project: c"outline".as_ptr(),
                label: c"Function".as_ptr(),
                name: c"zeta".as_ptr(),
                qualified_name: c"outline.main.zeta".as_ptr(),
                file_path: c"main.c".as_ptr(),
                start_line: 10,
                end_line: 20,
                ..Default::default()
            },
            Node {
                project: c"outline".as_ptr(),
                label: c"Function".as_ptr(),
                name: c"alpha".as_ptr(),
                qualified_name: c"outline.main.alpha".as_ptr(),
                file_path: c"main.c".as_ptr(),
                start_line: 10,
                end_line: 15,
                ..Default::default()
            },
            Node {
                project: c"outline".as_ptr(),
                label: c"Class".as_ptr(),
                name: c"VisibleWithoutFilter".as_ptr(),
                qualified_name: c"outline.main.VisibleWithoutFilter".as_ptr(),
                file_path: c"main.c".as_ptr(),
                start_line: 5,
                end_line: 40,
                ..Default::default()
            },
            Node {
                project: c"outline".as_ptr(),
                label: c"Function".as_ptr(),
                name: c"other".as_ptr(),
                qualified_name: c"outline.other.other".as_ptr(),
                file_path: c"other.c".as_ptr(),
                start_line: 1,
                end_line: 2,
                ..Default::default()
            },
        ];
        for node in &nodes {
            assert!(cbm_store_upsert_node(s, node) > 0);
        }
        let labels = [c"Function".as_ptr(), c"Method".as_ptr()];
        let mut rows = null_mut::<OutlineRow>();
        let mut count = 0;
        let mut total = 0;
        assert_eq!(
            cbm_store_get_file_outline(
                s,
                c"outline".as_ptr(),
                c"main.c".as_ptr(),
                labels.as_ptr(),
                2,
                2,
                0,
                None,
                null_mut(),
                &mut rows,
                &mut count,
                &mut total
            ),
            CBM_STORE_OK
        );
        assert_eq!(total, 3);
        assert_eq!(count, 2);
        assert_eq!(text((*rows).name), c"alpha");
        assert_eq!(text((*rows.add(1)).name), c"zeta");
        cbm_store_free_file_outline(rows, count);
        rows = null_mut();
        count = 0;
        total = 0;
        assert_eq!(
            cbm_store_get_file_outline(
                s,
                c"outline".as_ptr(),
                c"main.c".as_ptr(),
                labels.as_ptr(),
                2,
                2,
                2,
                None,
                null_mut(),
                &mut rows,
                &mut count,
                &mut total
            ),
            CBM_STORE_OK
        );
        assert_eq!(total, 3);
        assert_eq!(count, 1);
        assert_eq!(text((*rows).name), c"omega");
        cbm_store_free_file_outline(rows, count);
        rows = null_mut();
        count = 0;
        total = 0;
        assert_eq!(
            cbm_store_get_file_outline(
                s,
                c"outline".as_ptr(),
                c"main.c".as_ptr(),
                null_mut(),
                0,
                10,
                0,
                None,
                null_mut(),
                &mut rows,
                &mut count,
                &mut total
            ),
            CBM_STORE_OK
        );
        assert_eq!(total, 4);
        assert_eq!(count, 4);
        assert_eq!(text((*rows).name), c"VisibleWithoutFilter");
        assert_eq!(text((*rows.add(1)).name), c"alpha");
        assert_eq!(text((*rows.add(2)).name), c"zeta");
        assert_eq!(text((*rows.add(3)).name), c"omega");
        cbm_store_free_file_outline(rows, count);
        let mut probe = Probe {
            cancel_on_call: 3,
            ..Default::default()
        };
        rows = std::ptr::dangling_mut::<OutlineRow>();
        count = 99;
        total = 99;
        assert_eq!(
            cbm_store_get_file_outline(
                s,
                c"outline".as_ptr(),
                c"main.c".as_ptr(),
                labels.as_ptr(),
                2,
                2,
                0,
                Some(file_outline_cancel_probe),
                std::ptr::from_mut(&mut probe).cast(),
                &mut rows,
                &mut count,
                &mut total
            ),
            CBM_STORE_CANCELLED
        );
        assert!(rows.is_null());
        assert_eq!(count, 0);
        assert_eq!(total, 0);
        assert!(probe.calls >= 3);
        let empty_label = [c"".as_ptr()];
        assert_eq!(
            cbm_store_get_file_outline(
                s,
                c"outline".as_ptr(),
                c"main.c".as_ptr(),
                empty_label.as_ptr(),
                1,
                1,
                0,
                None,
                null_mut(),
                &mut rows,
                &mut count,
                &mut total
            ),
            CBM_STORE_ERR
        );
        assert_eq!(
            cbm_store_get_file_outline(
                s,
                c"outline".as_ptr(),
                c"main.c".as_ptr(),
                null_mut(),
                0,
                CBM_STORE_FILE_OUTLINE_MAX_LIMIT + 1,
                0,
                None,
                null_mut(),
                &mut rows,
                &mut count,
                &mut total
            ),
            CBM_STORE_ERR
        );
        cbm_store_close(s);
    }
}
#[test]
fn store_file_outline_fails_closed_on_text_budget_issue469() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        assert_eq!(
            cbm_store_upsert_project(
                s,
                c"outline-budget".as_ptr(),
                c"/tmp/outline-budget".as_ptr()
            ),
            CBM_STORE_OK
        );
        let qn_size = CBM_STORE_FILE_OUTLINE_MAX_TEXT_BYTES + 64;
        let large_qn = libc::malloc(qn_size + 1).cast::<c_char>();
        assert!(!large_qn.is_null());
        libc::memset(large_qn.cast(), b'q' as i32, qn_size);
        (*large_qn.add(qn_size)) = b'\0' as c_char;
        let node = Node {
            project: c"outline-budget".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"oversized".as_ptr(),
            qualified_name: large_qn,
            file_path: c"large.c".as_ptr(),
            start_line: 1,
            end_line: 2,
            ..Default::default()
        };
        assert!(cbm_store_upsert_node(s, &node) > 0);
        libc::free(large_qn.cast());
        let mut rows = std::ptr::dangling_mut::<OutlineRow>();
        let mut count = 99;
        let mut total = 99;
        assert_eq!(
            cbm_store_get_file_outline(
                s,
                c"outline-budget".as_ptr(),
                c"large.c".as_ptr(),
                null_mut(),
                0,
                1,
                0,
                None,
                null_mut(),
                &mut rows,
                &mut count,
                &mut total
            ),
            CBM_STORE_SCAN_LIMIT
        );
        assert!(rows.is_null());
        assert_eq!(count, 0);
        assert_eq!(total, 0);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_find_not_found() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let mut found = Node::default();
        let mut rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"nonexistent".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        rc = cbm_store_find_node_by_id(s, 99999, &mut found);
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_count_empty() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let cnt = cbm_store_count_nodes(s, c"test".as_ptr());
        assert_eq!(cnt, 0);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_delete_by_file() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"A".as_ptr(),
            qualified_name: c"test.A".as_ptr(),
            file_path: c"main.go".as_ptr(),
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"B".as_ptr(),
            qualified_name: c"test.B".as_ptr(),
            file_path: c"util.go".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n1);
        cbm_store_upsert_node(s, &n2);
        cbm_store_delete_nodes_by_file(s, c"test".as_ptr(), c"main.go".as_ptr());
        let cnt = cbm_store_count_nodes(s, c"test".as_ptr());
        assert_eq!(cnt, 1);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_delete_by_label() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"A".as_ptr(),
            qualified_name: c"test.A".as_ptr(),
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Class".as_ptr(),
            name: c"B".as_ptr(),
            qualified_name: c"test.B".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n1);
        cbm_store_upsert_node(s, &n2);
        cbm_store_delete_nodes_by_label(
            s,
            c"test".as_ptr(),
            c"Function".as_ptr(),
        );
        let cnt = cbm_store_count_nodes(s, c"test".as_ptr());
        assert_eq!(cnt, 1);
        cbm_store_close(s);
    }
}
#[test]
fn store_cascade_delete() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"A".as_ptr(),
            qualified_name: c"test.A".as_ptr(),
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"B".as_ptr(),
            qualified_name: c"test.B".as_ptr(),
            ..Default::default()
        };
        let id1 = cbm_store_upsert_node(s, &n1);
        let id2 = cbm_store_upsert_node(s, &n2);
        let e = Edge {
            project: c"test".as_ptr(),
            source_id: id1,
            target_id: id2,
            kind: c"CALLS".as_ptr(),
            ..Default::default()
        };
        cbm_store_insert_edge(s, &e);
        cbm_store_delete_project(s, c"test".as_ptr());
        let ncnt = cbm_store_count_nodes(s, c"test".as_ptr());
        let ecnt = cbm_store_count_edges(s, c"test".as_ptr());
        assert_eq!(ncnt, 0);
        assert_eq!(ecnt, 0);
        cbm_store_close(s);
    }
}
#[test]
fn store_file_hash_crud() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let mut rc = cbm_store_upsert_file_hash(
            s,
            c"test".as_ptr(),
            c"main.go".as_ptr(),
            c"abc123".as_ptr(),
            1000000,
            512,
        );
        assert_eq!(rc, CBM_STORE_OK);
        let mut hashes = null_mut::<HashRow>();
        let mut count = 0;
        rc = cbm_store_get_file_hashes(
            s,
            c"test".as_ptr(),
            &mut hashes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 1);
        assert_eq!(text((*hashes).rel_path), c"main.go");
        assert_eq!(text((*hashes).sha256), c"abc123");
        assert_eq!((*hashes).mtime_ns, 1000000);
        assert_eq!((*hashes).size, 512);
        cbm_store_free_file_hashes(hashes, count);
        rc = cbm_store_upsert_file_hash(
            s,
            c"test".as_ptr(),
            c"main.go".as_ptr(),
            c"def456".as_ptr(),
            2000000,
            1024,
        );
        assert_eq!(rc, CBM_STORE_OK);
        cbm_store_get_file_hashes(s, c"test".as_ptr(), &mut hashes, &mut count);
        assert_eq!(count, 1);
        assert_eq!(text((*hashes).sha256), c"def456");
        assert_eq!((*hashes).mtime_ns, 2000000);
        cbm_store_free_file_hashes(hashes, count);
        rc =
            cbm_store_delete_file_hash(s, c"test".as_ptr(), c"main.go".as_ptr());
        assert_eq!(rc, CBM_STORE_OK);
        cbm_store_get_file_hashes(s, c"test".as_ptr(), &mut hashes, &mut count);
        assert_eq!(count, 0);
        cbm_store_free_file_hashes(hashes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_lsp_surface_round_trip() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let mut rows = null_mut::<SurfaceRow>();
        let mut count = CBM_NOT_FOUND;
        assert_eq!(
            cbm_store_get_lsp_surfaces(
                s,
                c"test".as_ptr(),
                &mut rows,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 0);
        cbm_store_free_lsp_surfaces(rows, count);
        let bloom = [0x01u8, 0x00, 0xfe, 0x7f, 0x00, 0xab];
        let input = [
            SurfaceRow {
                project: c"test".as_ptr(),
                rel_path: c"pkg/a.go".as_ptr(),
                surface_sha: c"sha-a".as_ptr(),
                defs_json:
                    c"[{\"qn\":\"pkg.A\",\"sn\":\"A\",\"label\":\"Function\"}]"
                        .as_ptr(),
                ref_bloom: bloom.as_ptr().cast(),
                ref_bloom_len: (size_of_val(&bloom) as i32),
                config_ctx: c"cfg-1".as_ptr(),
            },
            SurfaceRow {
                project: c"test".as_ptr(),
                rel_path: c"pkg/b.go".as_ptr(),
                surface_sha: c"sha-b".as_ptr(),
                defs_json: c"[]".as_ptr(),
                ref_bloom: null_mut(),
                ref_bloom_len: 0,
                config_ctx: c"".as_ptr(),
            },
        ];
        assert_eq!(
            cbm_store_upsert_lsp_surface_batch(s, input.as_ptr(), 2),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_get_lsp_surfaces(
                s,
                c"test".as_ptr(),
                &mut rows,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 2);
        assert_eq!(text((*rows).rel_path), c"pkg/a.go");
        assert_eq!(text((*rows).surface_sha), c"sha-a");
        assert_eq!(
            text((*rows).defs_json),
            c"[{\"qn\":\"pkg.A\",\"sn\":\"A\",\"label\":\"Function\"}]"
        );
        assert_eq!(text((*rows).config_ctx), c"cfg-1");
        assert_eq!((*rows).ref_bloom_len, (size_of_val(&bloom) as i32));
        assert!(
            (!(*rows).ref_bloom.is_null()
                && (libc::memcmp(
                    (*rows).ref_bloom.cast(),
                    bloom.as_ptr().cast(),
                    size_of_val(&bloom)
                ) == 0))
        );
        assert_eq!(text((*rows.add(1)).rel_path), c"pkg/b.go");
        assert_eq!(text((*rows.add(1)).defs_json), c"[]");
        assert_eq!((*rows.add(1)).ref_bloom_len, 0);
        assert!((*rows.add(1)).ref_bloom.is_null());
        cbm_store_free_lsp_surfaces(rows, count);
        let update = SurfaceRow {
            project: c"test".as_ptr(),
            rel_path: c"pkg/a.go".as_ptr(),
            surface_sha: c"sha-a2".as_ptr(),
            defs_json: c"[]".as_ptr(),
            ref_bloom: null_mut(),
            ref_bloom_len: 0,
            config_ctx: c"".as_ptr(),
        };
        assert_eq!(
            cbm_store_upsert_lsp_surface_batch(s, &update, 1),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_get_lsp_surfaces(
                s,
                c"test".as_ptr(),
                &mut rows,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 2);
        assert_eq!(text((*rows).surface_sha), c"sha-a2");
        assert_eq!((*rows).ref_bloom_len, 0);
        cbm_store_free_lsp_surfaces(rows, count);
        assert_eq!(
            cbm_store_delete_lsp_surfaces(s, c"test".as_ptr()),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_get_lsp_surfaces(
                s,
                c"test".as_ptr(),
                &mut rows,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 0);
        cbm_store_free_lsp_surfaces(rows, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_dependent_files_lookup() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let files = [
            c"a.py".as_ptr(),
            c"b.py".as_ptr(),
            c"c.py".as_ptr(),
            c"d.py".as_ptr(),
        ];
        let mut ids = [0; 4];
        for i in 0..4 {
            let mut qn = [0; 64];
            libc::snprintf(
                qn.as_mut_ptr(),
                size_of_val(&qn),
                c"test.%s.fn".as_ptr(),
                files[i as usize],
            );
            let n = Node {
                project: c"test".as_ptr(),
                label: c"Function".as_ptr(),
                name: c"fn".as_ptr(),
                qualified_name: qn.as_mut_ptr(),
                file_path: files[i as usize],
                start_line: 1,
                end_line: 2,
                properties: c"{}".as_ptr(),
                ..Default::default()
            };
            ids[i as usize] = cbm_store_upsert_node(s, &n);
            assert!(ids[i as usize] > 0);
        }
        let edge_pairs = [[ids[0], ids[1]], [ids[2], ids[1]], [ids[1], ids[1]]];
        for i in 0..3 {
            let e = Edge {
                project: c"test".as_ptr(),
                source_id: edge_pairs[i as usize][0],
                target_id: edge_pairs[i as usize][1],
                kind: c"CALLS".as_ptr(),
                properties_json: c"{}".as_ptr(),
                ..Default::default()
            };
            assert!(cbm_store_insert_edge(s, &e) > 0);
        }
        let folder = Node {
            project: c"test".as_ptr(),
            label: c"Folder".as_ptr(),
            name: c"pkg".as_ptr(),
            qualified_name: c"test.pkg".as_ptr(),
            file_path: c"{}".as_ptr(),
            start_line: 0,
            end_line: 0,
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        let folder_id = cbm_store_upsert_node(s, &folder);
        assert!(folder_id > 0);
        let contains = Edge {
            project: c"test".as_ptr(),
            source_id: folder_id,
            target_id: ids[1],
            kind: c"CONTAINS_FILE".as_ptr(),
            properties_json: c"{}".as_ptr(),
            ..Default::default()
        };
        assert!(cbm_store_insert_edge(s, &contains) > 0);
        let targets = [c"b.py".as_ptr()];
        let mut deps = null_mut::<*mut c_char>();
        let mut dep_count = 0;
        assert_eq!(
            cbm_store_get_dependent_files(
                s,
                c"test".as_ptr(),
                targets.as_ptr(),
                1,
                &mut deps,
                &mut dep_count
            ),
            CBM_STORE_OK
        );
        assert_eq!(dep_count, 2);
        let mut saw_a = false;
        let mut saw_c = false;
        for i in 0..dep_count {
            saw_a = saw_a
                || (libc::strcmp(*deps.add(i as usize), c"a.py".as_ptr()) == 0);
            saw_c = saw_c
                || (libc::strcmp(*deps.add(i as usize), c"c.py".as_ptr()) == 0);
        }
        assert!(saw_a && saw_c);
        cbm_store_free_dependent_files(deps, dep_count);
        let targets_d = [c"d.py".as_ptr()];
        assert_eq!(
            cbm_store_get_dependent_files(
                s,
                c"test".as_ptr(),
                targets_d.as_ptr(),
                1,
                &mut deps,
                &mut dep_count
            ),
            CBM_STORE_OK
        );
        assert_eq!(dep_count, 0);
        cbm_store_free_dependent_files(deps, dep_count);
        let targets_ab = [c"a.py".as_ptr(), c"b.py".as_ptr()];
        assert_eq!(
            cbm_store_get_dependent_files(
                s,
                c"test".as_ptr(),
                targets_ab.as_ptr(),
                2,
                &mut deps,
                &mut dep_count
            ),
            CBM_STORE_OK
        );
        assert_eq!(dep_count, 1);
        assert_eq!(text(*deps), c"c.py");
        cbm_store_free_dependent_files(deps, dep_count);
        cbm_store_close(s);
    }
}
#[test]
fn store_file_hash_upsert_rejects_null_required_fields() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let mut rc = cbm_store_upsert_file_hash(
            s,
            c"test".as_ptr(),
            c"main.go".as_ptr(),
            c"abc123".as_ptr(),
            1000000,
            512,
        );
        assert_eq!(rc, CBM_STORE_OK);
        rc = cbm_store_upsert_file_hash(
            s,
            c"test".as_ptr(),
            c"other.go".as_ptr(),
            null_mut(),
            2000000,
            1024,
        );
        assert_eq!(rc, CBM_STORE_ERR);
        rc = cbm_store_upsert_file_hash(
            s,
            c"test".as_ptr(),
            null_mut(),
            c"deadbeef".as_ptr(),
            3000000,
            2048,
        );
        assert_eq!(rc, CBM_STORE_ERR);
        rc = cbm_store_upsert_file_hash(
            s,
            null_mut(),
            c"third.go".as_ptr(),
            c"cafebabe".as_ptr(),
            4000000,
            4096,
        );
        assert_eq!(rc, CBM_STORE_ERR);
        let mut hashes = null_mut::<HashRow>();
        let mut count = 0;
        cbm_store_get_file_hashes(s, c"test".as_ptr(), &mut hashes, &mut count);
        assert_eq!(count, 1);
        assert_eq!(text((*hashes).rel_path), c"main.go");
        cbm_store_free_file_hashes(hashes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_properties_json() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Bar".as_ptr(),
            qualified_name: c"test.Bar".as_ptr(),
            properties: c"{\"visibility\":\"public\",\"is_entry_point\":true}"
                .as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);
        let mut found = Node::default();
        cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.Bar".as_ptr(),
            &mut found,
        );
        assert!(!found.properties.is_null());
        assert!(
            !libc::strstr(found.properties, c"visibility".as_ptr()).is_null()
        );
        assert!(!libc::strstr(found.properties, c"public".as_ptr()).is_null());
        cbm_node_free_fields(&mut found);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_null_properties() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Baz".as_ptr(),
            qualified_name: c"test.Baz".as_ptr(),
            properties: null_mut(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);
        let mut found = Node::default();
        cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.Baz".as_ptr(),
            &mut found,
        );
        assert!(!found.properties.is_null());
        assert_eq!(text(found.properties), c"{}");
        cbm_node_free_fields(&mut found);
        cbm_store_close(s);
    }
}
#[test]
fn store_find_by_file_overlap() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let na = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"funcA".as_ptr(),
            qualified_name: c"test.main.funcA".as_ptr(),
            file_path: c"main.go".as_ptr(),
            start_line: 1,
            end_line: 10,
            ..Default::default()
        };
        let nb = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"funcB".as_ptr(),
            qualified_name: c"test.main.funcB".as_ptr(),
            file_path: c"main.go".as_ptr(),
            start_line: 12,
            end_line: 25,
            ..Default::default()
        };
        let nc = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"funcC".as_ptr(),
            qualified_name: c"test.main.funcC".as_ptr(),
            file_path: c"other.go".as_ptr(),
            start_line: 1,
            end_line: 50,
            ..Default::default()
        };
        let nm = Node {
            project: c"test".as_ptr(),
            label: c"Module".as_ptr(),
            name: c"main".as_ptr(),
            qualified_name: c"test.main".as_ptr(),
            file_path: c"main.go".as_ptr(),
            start_line: 1,
            end_line: 100,
            ..Default::default()
        };
        cbm_store_upsert_node(s, &na);
        cbm_store_upsert_node(s, &nb);
        cbm_store_upsert_node(s, &nc);
        cbm_store_upsert_node(s, &nm);
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        let mut rc = cbm_store_find_nodes_by_file_overlap(
            s,
            c"test".as_ptr(),
            c"main.go".as_ptr(),
            5,
            8,
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 1);
        assert_eq!(text((*nodes).name), c"funcA");
        cbm_store_free_nodes(nodes, count);
        rc = cbm_store_find_nodes_by_file_overlap(
            s,
            c"test".as_ptr(),
            c"main.go".as_ptr(),
            8,
            15,
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 2);
        cbm_store_free_nodes(nodes, count);
        rc = cbm_store_find_nodes_by_file_overlap(
            s,
            c"test".as_ptr(),
            c"main.go".as_ptr(),
            26,
            30,
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 0);
        cbm_store_free_nodes(nodes, count);
        rc = cbm_store_find_nodes_by_file_overlap(
            s,
            c"test".as_ptr(),
            c"other.go".as_ptr(),
            1,
            50,
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 1);
        assert_eq!(text((*nodes).name), c"funcC");
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_find_by_qn_suffix_single() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"HandleRequest".as_ptr(),
            qualified_name: c"test.cmd.server.main.HandleRequest".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        let rc = cbm_store_find_nodes_by_qn_suffix(
            s,
            c"test".as_ptr(),
            c"main.HandleRequest".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 1);
        assert_eq!(text((*nodes).name), c"HandleRequest");
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_find_by_qn_suffix_no_match() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Foo".as_ptr(),
            qualified_name: c"test.main.Foo".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        let rc = cbm_store_find_nodes_by_qn_suffix(
            s,
            c"test".as_ptr(),
            c"main.Bar".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 0);
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_find_by_qn_suffix_multiple() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Run".as_ptr(),
            qualified_name: c"test.cmd.server.Run".as_ptr(),
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Run".as_ptr(),
            qualified_name: c"test.cmd.worker.Run".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n1);
        cbm_store_upsert_node(s, &n2);
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        let rc = cbm_store_find_nodes_by_qn_suffix(
            s,
            c"test".as_ptr(),
            c"Run".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 2);
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_find_by_qn_suffix_dot_boundary() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"HandleRequest".as_ptr(),
            qualified_name: c"test.main.HandleRequest".as_ptr(),
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"MyHandleRequestHelper".as_ptr(),
            qualified_name: c"test.main.MyHandleRequestHelper".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n1);
        cbm_store_upsert_node(s, &n2);
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        let rc = cbm_store_find_nodes_by_qn_suffix(
            s,
            c"test".as_ptr(),
            c"HandleRequest".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 1);
        assert_eq!(text((*nodes).name), c"HandleRequest");
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_degree() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let na = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"A".as_ptr(),
            qualified_name: c"test.A".as_ptr(),
            ..Default::default()
        };
        let nb = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"B".as_ptr(),
            qualified_name: c"test.B".as_ptr(),
            ..Default::default()
        };
        let nc = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"C".as_ptr(),
            qualified_name: c"test.C".as_ptr(),
            ..Default::default()
        };
        let id_a = cbm_store_upsert_node(s, &na);
        let id_b = cbm_store_upsert_node(s, &nb);
        let id_c = cbm_store_upsert_node(s, &nc);
        let e1 = Edge {
            project: c"test".as_ptr(),
            source_id: id_a,
            target_id: id_b,
            kind: c"CALLS".as_ptr(),
            ..Default::default()
        };
        let e2 = Edge {
            project: c"test".as_ptr(),
            source_id: id_a,
            target_id: id_c,
            kind: c"CALLS".as_ptr(),
            ..Default::default()
        };
        let e3 = Edge {
            project: c"test".as_ptr(),
            source_id: id_b,
            target_id: id_c,
            kind: c"CALLS".as_ptr(),
            ..Default::default()
        };
        let e4 = Edge {
            project: c"test".as_ptr(),
            source_id: id_a,
            target_id: id_c,
            kind: c"USAGE".as_ptr(),
            ..Default::default()
        };
        cbm_store_insert_edge(s, &e1);
        cbm_store_insert_edge(s, &e2);
        cbm_store_insert_edge(s, &e3);
        cbm_store_insert_edge(s, &e4);
        let mut in_a = Default::default();
        let mut out_a = Default::default();
        let mut in_b = Default::default();
        let mut out_b = Default::default();
        let mut in_c = Default::default();
        let mut out_c = Default::default();
        cbm_store_node_degree(s, id_a, &mut in_a, &mut out_a);
        assert_eq!(in_a, 0);
        assert_eq!(out_a, 2);
        cbm_store_node_degree(s, id_b, &mut in_b, &mut out_b);
        assert_eq!(in_b, 1);
        assert_eq!(out_b, 1);
        cbm_store_node_degree(s, id_c, &mut in_c, &mut out_c);
        assert_eq!(in_c, 2);
        assert_eq!(out_c, 0);
        cbm_store_close(s);
    }
}
#[test]
fn store_file_hash_batch() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let mut hashes = [
            HashRow {
                project: c"test".as_ptr(),
                rel_path: c"a.go".as_ptr(),
                sha256: c"h1".as_ptr(),
                mtime_ns: 1000,
                size: 100,
            },
            HashRow {
                project: c"test".as_ptr(),
                rel_path: c"b.go".as_ptr(),
                sha256: c"h2".as_ptr(),
                mtime_ns: 2000,
                size: 200,
            },
            HashRow {
                project: c"test".as_ptr(),
                rel_path: c"c.go".as_ptr(),
                sha256: c"h3".as_ptr(),
                mtime_ns: 3000,
                size: 300,
            },
        ];
        let mut rc = cbm_store_upsert_file_hash_batch(s, hashes.as_ptr(), 3);
        assert_eq!(rc, CBM_STORE_OK);
        let mut stored = null_mut::<HashRow>();
        let mut count = 0;
        rc = cbm_store_get_file_hashes(
            s,
            c"test".as_ptr(),
            &mut stored,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 3);
        cbm_store_free_file_hashes(stored, count);
        hashes[0].sha256 = c"updated".as_ptr();
        hashes[0].mtime_ns = 9000;
        rc = cbm_store_upsert_file_hash_batch(s, hashes.as_ptr(), 3);
        assert_eq!(rc, CBM_STORE_OK);
        rc = cbm_store_get_file_hashes(
            s,
            c"test".as_ptr(),
            &mut stored,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 3);
        let mut found = 0;
        for i in 0..count {
            if libc::strcmp((*stored.add(i as usize)).rel_path, c"a.go".as_ptr())
                == 0
            {
                assert_eq!(text((*stored.add(i as usize)).sha256), c"updated");
                assert_eq!((*stored.add(i as usize)).mtime_ns, 9000);
                found = 1;
            }
        }
        assert!(found != 0);
        cbm_store_free_file_hashes(stored, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_file_hash_batch_equals_loop() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let rows = [
            HashRow {
                project: c"p".as_ptr(),
                rel_path: c"a.c".as_ptr(),
                sha256: c"".as_ptr(),
                mtime_ns: 111,
                size: 10,
            },
            HashRow {
                project: c"p".as_ptr(),
                rel_path: c"b/c.c".as_ptr(),
                sha256: c"".as_ptr(),
                mtime_ns: 222,
                size: 20,
            },
            HashRow {
                project: c"p".as_ptr(),
                rel_path: c"d.rs".as_ptr(),
                sha256: c"".as_ptr(),
                mtime_ns: 333,
                size: 30,
            },
            HashRow {
                project: c"p".as_ptr(),
                rel_path: c"e.py".as_ptr(),
                sha256: c"".as_ptr(),
                mtime_ns: 444,
                size: 40,
            },
        ];
        let a = cbm_store_open_memory();
        cbm_store_upsert_project(a, c"p".as_ptr(), c"/tmp/p".as_ptr());
        for i in 0..4 {
            assert_eq!(
                cbm_store_upsert_file_hash(
                    a,
                    rows[i as usize].project,
                    rows[i as usize].rel_path,
                    rows[i as usize].sha256,
                    rows[i as usize].mtime_ns,
                    rows[i as usize].size
                ),
                CBM_STORE_OK
            );
        }
        let b = cbm_store_open_memory();
        cbm_store_upsert_project(b, c"p".as_ptr(), c"/tmp/p".as_ptr());
        assert_eq!(
            cbm_store_upsert_file_hash_batch(b, rows.as_ptr(), 4),
            CBM_STORE_OK
        );
        let mut ha = null_mut::<HashRow>();
        let mut hb = null_mut::<HashRow>();
        let mut ca = 0;
        let mut cb = 0;
        assert_eq!(
            cbm_store_get_file_hashes(a, c"p".as_ptr(), &mut ha, &mut ca),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_get_file_hashes(b, c"p".as_ptr(), &mut hb, &mut cb),
            CBM_STORE_OK
        );
        assert_eq!(ca, 4);
        assert_eq!(cb, 4);
        for i in 0..ca {
            let mut found = 0;
            for j in 0..cb {
                if libc::strcmp(
                    (*ha.add(i as usize)).rel_path,
                    (*hb.add((j) as usize)).rel_path,
                ) == 0
                {
                    assert_eq!(
                        text((*ha.add(i as usize)).sha256),
                        text((*hb.add((j) as usize)).sha256)
                    );
                    assert_eq!(
                        (*ha.add(i as usize)).mtime_ns,
                        (*hb.add((j) as usize)).mtime_ns
                    );
                    assert_eq!(
                        (*ha.add(i as usize)).size,
                        (*hb.add((j) as usize)).size
                    );
                    found = 1;
                    break;
                }
            }
            assert!(found != 0);
        }
        cbm_store_free_file_hashes(ha, ca);
        cbm_store_free_file_hashes(hb, cb);
        cbm_store_close(a);
        cbm_store_close(b);
    }
}
#[test]
fn store_find_edges_by_url_path() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let ns = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"caller".as_ptr(),
            qualified_name: c"test.caller".as_ptr(),
            ..Default::default()
        };
        let nt = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"handler".as_ptr(),
            qualified_name: c"test.handler".as_ptr(),
            ..Default::default()
        };
        let src_id = cbm_store_upsert_node(s, &ns);
        let tgt_id = cbm_store_upsert_node(s, &nt);
        let e = Edge {
            project: c"test".as_ptr(),
            source_id: src_id,
            target_id: tgt_id,
            kind: c"HTTP_CALLS".as_ptr(),
            properties_json:
                c"{\"url_path\":\"/api/orders/create\",\"confidence\":0.8}"
                    .as_ptr(),
            ..Default::default()
        };
        cbm_store_insert_edge(s, &e);
        let mut edges = null_mut::<Edge>();
        let mut count = 0;
        let mut rc = cbm_store_find_edges_by_url_path(
            s,
            c"test".as_ptr(),
            c"orders".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 1);
        assert!(
            !libc::strstr(
                (*edges).properties_json,
                c"/api/orders/create".as_ptr()
            )
            .is_null()
        );
        cbm_store_free_edges(edges, count);
        rc = cbm_store_find_edges_by_url_path(
            s,
            c"test".as_ptr(),
            c"users".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 0);
        cbm_store_free_edges(edges, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_pragma_settings() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"X".as_ptr(),
            qualified_name: c"test.X".as_ptr(),
            ..Default::default()
        };
        let id = cbm_store_upsert_node(s, &n);
        assert!(id > 0);
        cbm_store_close(s);
    }
}
#[test]
fn store_integrity_clean() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        cbm_store_upsert_project(
            s,
            c"test-proj".as_ptr(),
            c"/tmp/test".as_ptr(),
        );
        assert!(cbm_store_check_integrity(s));
        cbm_store_close(s);
    }
}
#[test]
fn store_integrity_empty() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        assert!(cbm_store_check_integrity(s));
        cbm_store_close(s);
    }
}
#[test]
fn store_integrity_corrupt_bad_path() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        let db = cbm_store_get_db(s);
        sqlite3_exec(db,c"INSERT INTO projects (name, indexed_at, root_path) VALUES ('some-project', '2024-01-01', '826');".as_ptr(),None,null_mut(),null_mut());
        assert!(!cbm_store_check_integrity(s));
        cbm_store_close(s);
    }
}
#[test]
fn store_integrity_windows_lowercase_drive_issue367() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        cbm_store_upsert_project(
            s,
            c"lc-drive".as_ptr(),
            c"c:/Users/dev/repo".as_ptr(),
        );
        assert!(cbm_store_check_integrity(s));
        cbm_store_close(s);
    }
}
#[test]
fn store_integrity_corrupt_too_many_rows() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        let db = cbm_store_get_db(s);
        for i in 0..10 {
            let mut sql = [0; 256];
            libc::snprintf(sql.as_mut_ptr(),size_of_val(&sql),c"INSERT INTO projects (name, indexed_at, root_path) VALUES ('proj-%d', '2024-01-01', '/tmp/%d');".as_ptr(),i,i);
            sqlite3_exec(db, sql.as_mut_ptr(), None, null_mut(), null_mut());
        }
        assert!(!cbm_store_check_integrity(s));
        cbm_store_close(s);
    }
}
#[test]
fn store_integrity_verdict_healthy_is_ok() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        cbm_store_upsert_project(
            s,
            c"healthy-proj".as_ptr(),
            c"/tmp/healthy".as_ptr(),
        );
        assert_eq!(cbm_store_check_integrity_verdict(s), CBM_INTEGRITY_OK);
        cbm_store_close(s);
    }
}
#[test]
fn store_integrity_verdict_real_corruption_is_corrupt() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        let db = cbm_store_get_db(s);
        sqlite3_exec(db,c"INSERT INTO projects (name, indexed_at, root_path) VALUES ('broken', '2024-01-01', '826');".as_ptr(),None,null_mut(),null_mut());
        assert_eq!(cbm_store_check_integrity_verdict(s), CBM_INTEGRITY_CORRUPT);
        cbm_store_close(s);
    }
}
#[test]
fn store_integrity_verdict_unopenable_is_transient_not_corrupt() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        assert_eq!(
            cbm_store_check_integrity_verdict(null_mut()),
            CBM_INTEGRITY_TRANSIENT
        );
    }
}
#[test]
fn store_integrity_null_check() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        assert!(!cbm_store_check_integrity(null_mut()));
    }
}
#[test]
fn store_node_null_project() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        let n = Node {
            project: null_mut(),
            label: c"Function".as_ptr(),
            name: c"Foo".as_ptr(),
            qualified_name: c"null.Foo".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);

        cbm_store_close(s);
    }
}
#[test]
fn store_node_null_qn() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Bar".as_ptr(),
            qualified_name: null_mut(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);

        cbm_store_close(s);
    }
}
#[test]
fn store_node_empty_strings() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"".as_ptr(),
            name: c"".as_ptr(),
            qualified_name: c"".as_ptr(),
            file_path: c"".as_ptr(),
            start_line: 0,
            end_line: 0,
            properties: c"".as_ptr(),
            ..Default::default()
        };
        let id = cbm_store_upsert_node(s, &n);
        assert!(id > 0);
        let mut found = Node::default();
        let rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(found.name), c"");
        assert_eq!(text(found.label), c"");
        cbm_node_free_fields(&mut found);
        cbm_store_close(s);
    }
}
#[test]
fn store_find_by_id_not_found() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let mut found = Node::default();
        let mut rc = cbm_store_find_node_by_id(s, 999999, &mut found);
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        rc = cbm_store_find_node_by_id(s, -1, &mut found);
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        cbm_store_close(s);
    }
}
#[test]
fn store_find_by_qn_not_found() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Exists".as_ptr(),
            qualified_name: c"test.Exists".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);
        let mut found = Node::default();
        let mut rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.DoesNotExist".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        rc = cbm_store_find_node_by_qn(
            s,
            c"other-project".as_ptr(),
            c"test.Exists".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        cbm_store_close(s);
    }
}
#[test]
fn store_find_by_qn_any_cross_project() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"proj-a".as_ptr(), c"/tmp/a".as_ptr());
        cbm_store_upsert_project(s, c"proj-b".as_ptr(), c"/tmp/b".as_ptr());
        let na = Node {
            project: c"proj-a".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"SharedFunc".as_ptr(),
            qualified_name: c"proj-a.main.SharedFunc".as_ptr(),
            ..Default::default()
        };
        let nb = Node {
            project: c"proj-b".as_ptr(),
            label: c"Class".as_ptr(),
            name: c"Widget".as_ptr(),
            qualified_name: c"proj-b.pkg.Widget".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &na);
        cbm_store_upsert_node(s, &nb);
        let mut found = Node::default();
        let mut rc = cbm_store_find_node_by_qn_any(
            s,
            c"proj-a.main.SharedFunc".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(found.name), c"SharedFunc");
        assert_eq!(text(found.project), c"proj-a");
        cbm_node_free_fields(&mut found);
        rc = cbm_store_find_node_by_qn_any(
            s,
            c"proj-b.pkg.Widget".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(found.name), c"Widget");
        assert_eq!(text(found.project), c"proj-b");
        cbm_node_free_fields(&mut found);
        rc = cbm_store_find_node_by_qn_any(
            s,
            c"nonexistent.Nope".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        cbm_store_close(s);
    }
}
#[test]
fn store_find_by_file_no_match() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Foo".as_ptr(),
            qualified_name: c"test.Foo".as_ptr(),
            file_path: c"main.go".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);
        let mut nodes = null_mut::<Node>();
        let mut count = 0;
        let rc = cbm_store_find_nodes_by_file(
            s,
            c"test".as_ptr(),
            c"nonexistent.go".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(count, 0);
        cbm_store_free_nodes(nodes, count);
        cbm_store_close(s);
    }
}
#[test]
fn store_delete_by_label_verify_remaining() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"FuncA".as_ptr(),
            qualified_name: c"test.FuncA".as_ptr(),
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Class".as_ptr(),
            name: c"ClassB".as_ptr(),
            qualified_name: c"test.ClassB".as_ptr(),
            ..Default::default()
        };
        let n3 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"FuncC".as_ptr(),
            qualified_name: c"test.FuncC".as_ptr(),
            ..Default::default()
        };
        let n4 = Node {
            project: c"test".as_ptr(),
            label: c"Method".as_ptr(),
            name: c"MethodD".as_ptr(),
            qualified_name: c"test.MethodD".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n1);
        cbm_store_upsert_node(s, &n2);
        cbm_store_upsert_node(s, &n3);
        cbm_store_upsert_node(s, &n4);
        let mut rc = cbm_store_delete_nodes_by_label(
            s,
            c"test".as_ptr(),
            c"Function".as_ptr(),
        );
        assert_eq!(rc, CBM_STORE_OK);
        let cnt = cbm_store_count_nodes(s, c"test".as_ptr());
        assert_eq!(cnt, 2);
        let mut found = Node::default();
        rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.ClassB".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(found.label), c"Class");
        cbm_node_free_fields(&mut found);
        rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.MethodD".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(found.label), c"Method");
        cbm_node_free_fields(&mut found);
        rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.FuncA".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.FuncC".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        cbm_store_close(s);
    }
}
#[test]
fn store_delete_by_file_verify_remaining() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"A".as_ptr(),
            qualified_name: c"test.A".as_ptr(),
            file_path: c"delete_me.go".as_ptr(),
            ..Default::default()
        };
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"B".as_ptr(),
            qualified_name: c"test.B".as_ptr(),
            file_path: c"keep_me.go".as_ptr(),
            ..Default::default()
        };
        let n3 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"C".as_ptr(),
            qualified_name: c"test.C".as_ptr(),
            file_path: c"delete_me.go".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n1);
        cbm_store_upsert_node(s, &n2);
        cbm_store_upsert_node(s, &n3);
        let mut rc = cbm_store_delete_nodes_by_file(
            s,
            c"test".as_ptr(),
            c"delete_me.go".as_ptr(),
        );
        assert_eq!(rc, CBM_STORE_OK);
        let cnt = cbm_store_count_nodes(s, c"test".as_ptr());
        assert_eq!(cnt, 1);
        let mut found = Node::default();
        rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.B".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(found.file_path), c"keep_me.go");
        cbm_node_free_fields(&mut found);
        rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.A".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            c"test.C".as_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_NOT_FOUND);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_upsert_updates_fields() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n1 = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"MyFunc".as_ptr(),
            qualified_name: c"test.MyFunc".as_ptr(),
            file_path: c"old.go".as_ptr(),
            start_line: 1,
            end_line: 10,
            properties: c"{\"version\":1}".as_ptr(),
            ..Default::default()
        };
        let id1 = cbm_store_upsert_node(s, &n1);
        assert!(id1 > 0);
        let n2 = Node {
            project: c"test".as_ptr(),
            label: c"Method".as_ptr(),
            name: c"MyFunc".as_ptr(),
            qualified_name: c"test.MyFunc".as_ptr(),
            file_path: c"new.go".as_ptr(),
            start_line: 50,
            end_line: 60,
            properties: c"{\"version\":2}".as_ptr(),
            ..Default::default()
        };
        let id2 = cbm_store_upsert_node(s, &n2);
        assert_eq!(id1, id2);
        let cnt = cbm_store_count_nodes(s, c"test".as_ptr());
        assert_eq!(cnt, 1);
        let mut found = Node::default();
        let rc = cbm_store_find_node_by_id(s, id1, &mut found);
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(found.label), c"Method");
        assert_eq!(text(found.file_path), c"new.go");
        assert_eq!(found.start_line, 50);
        assert_eq!(found.end_line, 60);
        assert!(!libc::strstr(found.properties, c"version".as_ptr()).is_null());
        assert!(!libc::strstr(found.properties, c"2".as_ptr()).is_null());
        cbm_node_free_fields(&mut found);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_long_qn() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let mut long_qn = [0; 1201];
        libc::memset(long_qn.as_mut_ptr().cast(), b'a' as i32, 1200);
        long_qn[0] = b't' as c_char;
        for i in (50..1200).step_by(50) {
            long_qn[i as usize] = b'.' as c_char;
        }
        long_qn[1200] = b'\0' as c_char;
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"LongName".as_ptr(),
            qualified_name: long_qn.as_mut_ptr(),
            file_path: c"big.go".as_ptr(),
            ..Default::default()
        };
        let id = cbm_store_upsert_node(s, &n);
        assert!(id > 0);
        let mut found = Node::default();
        let rc = cbm_store_find_node_by_qn(
            s,
            c"test".as_ptr(),
            long_qn.as_mut_ptr(),
            &mut found,
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(text(found.qualified_name), text(long_qn.as_mut_ptr()));
        assert_eq!(text(found.name), c"LongName");
        cbm_node_free_fields(&mut found);
        cbm_store_close(s);
    }
}
#[test]
fn store_node_properties_special_chars() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let props = c"{\"desc\":\"line1\\nline2\",\"path\":\"C:\\\\Users\\\\test\",\"emoji\":\"\\u2603\",\"nested\":{\"key\":\"val with \\\"quotes\\\"\"}}".as_ptr();
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"SpecialFunc".as_ptr(),
            qualified_name: c"test.SpecialFunc".as_ptr(),
            properties: props,
            ..Default::default()
        };
        let id = cbm_store_upsert_node(s, &n);
        assert!(id > 0);
        let mut found = Node::default();
        let rc = cbm_store_find_node_by_id(s, id, &mut found);
        assert_eq!(rc, CBM_STORE_OK);
        assert!(!found.properties.is_null());
        assert_eq!(text(found.properties), text(props));
        cbm_node_free_fields(&mut found);
        cbm_store_close(s);
    }
}
#[test]
fn store_delete_nodes_nonexistent() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"Survivor".as_ptr(),
            qualified_name: c"test.Survivor".as_ptr(),
            file_path: c"main.go".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);
        let mut rc = cbm_store_delete_nodes_by_file(
            s,
            c"test".as_ptr(),
            c"ghost.go".as_ptr(),
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(cbm_store_count_nodes(s, c"test".as_ptr()), 1);
        rc = cbm_store_delete_nodes_by_label(
            s,
            c"test".as_ptr(),
            c"Interface".as_ptr(),
        );
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(cbm_store_count_nodes(s, c"test".as_ptr()), 1);
        rc = cbm_store_delete_nodes_by_project(s, c"no-such-project".as_ptr());
        assert_eq!(rc, CBM_STORE_OK);
        assert_eq!(cbm_store_count_nodes(s, c"test".as_ptr()), 1);
        cbm_store_close(s);
    }
}
#[test]
fn store_count_nodes_unknown_project() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        let cnt = cbm_store_count_nodes(s, c"ghost-project".as_ptr());
        assert_eq!(cnt, 0);
        cbm_store_close(s);
    }
}
#[test]
fn store_count_failed_read_is_not_zero() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        let n = Node {
            project: c"test".as_ptr(),
            label: c"File".as_ptr(),
            name: c"main.c".as_ptr(),
            qualified_name: c"test.main.c".as_ptr(),
            file_path: c"main.c".as_ptr(),
            ..Default::default()
        };
        cbm_store_upsert_node(s, &n);
        assert_eq!(cbm_store_count_nodes(s, c"test".as_ptr()), 1);
        assert!(cbm_store_count_edges(s, c"test".as_ptr()) >= 0);
        assert_eq!(cbm_store_exec(s, c"DROP TABLE nodes;".as_ptr()), 0);
        assert_eq!(cbm_store_exec(s, c"DROP TABLE edges;".as_ptr()), 0);
        assert!(cbm_store_count_nodes(s, c"test".as_ptr()) < 0);
        assert!(cbm_store_count_edges(s, c"test".as_ptr()) < 0);
        cbm_store_close(s);
    }
}
#[test]
fn store_coverage_roundtrip_prune_shadow() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        cbm_store_upsert_project(s, c"test".as_ptr(), c"/tmp/test".as_ptr());
        cbm_store_upsert_file_hash(
            s,
            c"test".as_ptr(),
            c"src/a.py".as_ptr(),
            c"".as_ptr(),
            1,
            10,
        );
        let rows = [
            Row {
                fields: [
                    c"src/a.py".as_ptr(),
                    c"parse_partial".as_ptr(),
                    c"4-7".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"gone.py".as_ptr(),
                    c"oversized".as_ptr(),
                    c"too big".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"secret.py".as_ptr(),
                    c"not_indexed_file".as_ptr(),
                    c"gitignore".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"generated".as_ptr(),
                    c"not_indexed_dir".as_ptr(),
                    c"excluded subtree".as_ptr(),
                ],
            },
        ];
        assert_eq!(
            cbm_store_coverage_replace(s, c"test".as_ptr(), rows.as_ptr(), 4),
            CBM_STORE_OK
        );
        let mut got = null_mut::<Row>();
        let mut n = 0;
        assert_eq!(
            cbm_store_coverage_get(s, c"test".as_ptr(), &mut got, &mut n),
            CBM_STORE_OK
        );
        assert_eq!(n, 3);
        let mut saw_partial = 0;
        let mut saw_by_design = 0;
        for i in 0..n {
            if libc::strcmp(
                (*got.add(i as usize)).fields[1],
                c"parse_partial".as_ptr(),
            ) == 0
            {
                saw_partial += 1;
            }
            if libc::strncmp(
                (*got.add(i as usize)).fields[1],
                c"not_indexed".as_ptr(),
                11,
            ) == 0
            {
                saw_by_design += 1;
            }
        }
        assert_eq!(saw_partial, 1);
        assert_eq!(saw_by_design, 2);
        cbm_store_free_coverage(got, n);
        let mut nodes = null_mut::<Node>();
        let mut nc = 0;
        assert_eq!(
            cbm_store_find_nodes_by_label(
                s,
                c"test::missed".as_ptr(),
                c"File".as_ptr(),
                &mut nodes,
                &mut nc
            ),
            CBM_STORE_OK
        );
        assert_eq!(nc, 1);
        assert_eq!(text((*nodes).file_path), c"src/a.py");
        assert!(
            !libc::strstr(
                (*nodes).properties,
                c"\"kind\":\"parse_partial\"".as_ptr()
            )
            .is_null()
        );
        assert!(
            !libc::strstr((*nodes).properties, c"\"detail\":\"4-7\"".as_ptr())
                .is_null()
        );
        cbm_store_free_nodes(nodes, nc);
        nodes = null_mut();
        nc = 0;
        assert_eq!(
            cbm_store_find_nodes_by_label(
                s,
                c"test::missed".as_ptr(),
                c"Folder".as_ptr(),
                &mut nodes,
                &mut nc
            ),
            CBM_STORE_OK
        );
        assert_eq!(nc, 1);
        assert_eq!(text((*nodes).name), c"src");
        cbm_store_free_nodes(nodes, nc);
        assert_eq!(
            cbm_store_coverage_replace(s, c"test".as_ptr(), null_mut(), 0),
            CBM_STORE_OK
        );
        got = null_mut();
        n = 0;
        assert_eq!(
            cbm_store_coverage_get(s, c"test".as_ptr(), &mut got, &mut n),
            CBM_STORE_OK
        );
        assert_eq!(n, 0);
        libc::free(got.cast());
        nodes = null_mut();
        nc = 0;
        assert_eq!(
            cbm_store_find_nodes_by_label(
                s,
                c"test::missed".as_ptr(),
                c"File".as_ptr(),
                &mut nodes,
                &mut nc
            ),
            CBM_STORE_OK
        );
        assert_eq!(nc, 0);
        cbm_store_free_nodes(nodes, nc);
        cbm_store_close(s);
    }
}
#[test]
fn store_coverage_targeted_path_and_scope_lookup() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        assert_eq!(
            cbm_store_upsert_project(
                s,
                c"coverage-targeted".as_ptr(),
                c"/tmp/coverage-targeted".as_ptr()
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                c"coverage-targeted".as_ptr(),
                c"src/partial.c".as_ptr(),
                c"".as_ptr(),
                10,
                20
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                c"coverage-targeted".as_ptr(),
                c"src/skipped.c".as_ptr(),
                c"".as_ptr(),
                11,
                21
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                c"coverage-targeted".as_ptr(),
                c"src2/other.c".as_ptr(),
                c"".as_ptr(),
                12,
                22
            ),
            CBM_STORE_OK
        );
        let rows = [
            Row {
                fields: [
                    c"src/partial.c".as_ptr(),
                    c"parse_partial".as_ptr(),
                    c"7-9".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"src/skipped.c".as_ptr(),
                    c"oversized".as_ptr(),
                    c"too large".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"src2/other.c".as_ptr(),
                    c"extract".as_ptr(),
                    c"parser failed".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"generated".as_ptr(),
                    c"not_indexed_dir".as_ptr(),
                    c"excluded subtree".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"secret.c".as_ptr(),
                    c"not_indexed_file".as_ptr(),
                    c"gitignore".as_ptr(),
                ],
            },
        ];
        assert_eq!(
            cbm_store_coverage_replace(
                s,
                c"coverage-targeted".as_ptr(),
                rows.as_ptr(),
                5
            ),
            CBM_STORE_OK
        );
        let mut got = null_mut::<Row>();
        let mut count = 0;
        assert_eq!(
            cbm_store_coverage_get_path(
                s,
                c"coverage-targeted".as_ptr(),
                c"src/partial.c".as_ptr(),
                &mut got,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 1);
        assert_eq!(text((*got).fields[0]), c"src/partial.c");
        assert_eq!(text((*got).fields[1]), c"parse_partial");
        assert_eq!(text((*got).fields[2]), c"7-9");
        cbm_store_free_coverage(got, count);
        got = null_mut();
        count = 0;
        assert_eq!(
            cbm_store_coverage_get_path(
                s,
                c"coverage-targeted".as_ptr(),
                c"generated/nested/file.c".as_ptr(),
                &mut got,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 1);
        assert_eq!(text((*got).fields[0]), c"generated");
        assert_eq!(text((*got).fields[1]), c"not_indexed_dir");
        cbm_store_free_coverage(got, count);
        got = null_mut();
        count = 0;
        assert_eq!(
            cbm_store_coverage_get_path(
                s,
                c"coverage-targeted".as_ptr(),
                c"generated2/file.c".as_ptr(),
                &mut got,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 0);
        cbm_store_free_coverage(got, count);
        got = null_mut();
        count = 0;
        assert_eq!(
            cbm_store_coverage_get_scope(
                s,
                c"coverage-targeted".as_ptr(),
                c"src".as_ptr(),
                &mut got,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 2);
        assert_eq!(text((*got).fields[0]), c"src/partial.c");
        assert_eq!(text((*got.add(1)).fields[0]), c"src/skipped.c");
        cbm_store_free_coverage(got, count);
        got = null_mut();
        count = 0;
        assert_eq!(
            cbm_store_coverage_get_scope(
                s,
                c"coverage-targeted".as_ptr(),
                c"generated/nested".as_ptr(),
                &mut got,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 1);
        assert_eq!(text((*got).fields[0]), c"generated");
        cbm_store_free_coverage(got, count);
        let mut hash = HashRow::default();
        assert_eq!(
            cbm_store_get_file_hash(
                s,
                c"coverage-targeted".as_ptr(),
                c"src/partial.c".as_ptr(),
                &mut hash
            ),
            CBM_STORE_OK
        );
        assert_eq!(text(hash.project), c"coverage-targeted");
        assert_eq!(text(hash.rel_path), c"src/partial.c");
        assert_eq!(hash.mtime_ns, 10);
        assert_eq!(hash.size, 20);
        cbm_store_clear_file_hash(&mut hash);
        assert!(hash.project.is_null());
        assert!(hash.rel_path.is_null());
        assert!(hash.sha256.is_null());
        assert_eq!(
            cbm_store_get_file_hash(
                s,
                c"coverage-targeted".as_ptr(),
                c"missing.c".as_ptr(),
                &mut hash
            ),
            CBM_STORE_NOT_FOUND
        );
        cbm_store_clear_file_hash(&mut hash);
        cbm_store_close(s);
    }
}
#[test]
fn store_coverage_meta_zero_row_truncation_and_delete() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        assert_eq!(
            cbm_store_upsert_project(
                s,
                c"coverage-meta".as_ptr(),
                c"/tmp/coverage-meta".as_ptr()
            ),
            CBM_STORE_OK
        );
        let write_meta = Meta {
            fields: [
                std::ptr::null(),
                c"generation-42".as_ptr(),
                c"fast".as_ptr(),
                std::ptr::null(),
                c"truncated".as_ptr(),
            ],
            stored: 2000,
            total: 2501,
            version: 1,
            hashes: false,
            ..Default::default()
        };
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-meta".as_ptr(),
                null_mut(),
                0,
                &write_meta
            ),
            CBM_STORE_OK
        );
        let mut rows = null_mut::<Row>();
        let mut count = 0;
        assert_eq!(
            cbm_store_coverage_get(
                s,
                c"coverage-meta".as_ptr(),
                &mut rows,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 0);
        cbm_store_free_coverage(rows, count);
        let mut got = Meta::default();
        assert_eq!(
            cbm_store_coverage_meta_get(s, c"coverage-meta".as_ptr(), &mut got),
            CBM_STORE_OK
        );
        assert_eq!(text(got.fields[0]), c"coverage-meta");
        assert_eq!(text(got.fields[1]), c"generation-42");
        assert!(!got.fields[3].is_null());
        assert_eq!(text(got.fields[2]), c"fast");
        assert_eq!(text(got.fields[4]), c"truncated");
        assert_eq!(got.stored, 2000);
        assert_eq!(got.total, 2501);
        assert_eq!(got.version, 1);
        assert!(!got.hashes);
        cbm_store_coverage_meta_clear(&mut got);
        assert!(got.fields[0].is_null());
        assert!(got.fields[1].is_null());
        assert!(got.fields[3].is_null());
        assert!(got.fields[2].is_null());
        assert!(got.fields[4].is_null());
        assert_eq!(
            cbm_store_coverage_replace(
                s,
                c"coverage-meta".as_ptr(),
                null_mut(),
                0
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_coverage_meta_get(s, c"coverage-meta".as_ptr(), &mut got),
            CBM_STORE_NOT_FOUND
        );
        cbm_store_coverage_meta_clear(&mut got);
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                c"coverage-meta".as_ptr(),
                c"bad.c".as_ptr(),
                c"".as_ptr(),
                1,
                1
            ),
            CBM_STORE_OK
        );
        let failure = Row {
            fields: [
                c"bad.c".as_ptr(),
                c"parse_partial".as_ptr(),
                c"1-2".as_ptr(),
            ],
        };
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-meta".as_ptr(),
                &failure,
                1,
                &write_meta
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_delete_project(s, c"coverage-meta".as_ptr()),
            CBM_STORE_OK
        );
        rows = null_mut();
        count = 0;
        assert_eq!(
            cbm_store_coverage_get(
                s,
                c"coverage-meta".as_ptr(),
                &mut rows,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 0);
        cbm_store_free_coverage(rows, count);
        assert_eq!(
            cbm_store_coverage_meta_get(s, c"coverage-meta".as_ptr(), &mut got),
            CBM_STORE_NOT_FOUND
        );
        cbm_store_coverage_meta_clear(&mut got);
        let mut shadow = Project::default();
        assert_eq!(
            cbm_store_get_project(
                s,
                c"coverage-meta::missed".as_ptr(),
                &mut shadow
            ),
            CBM_STORE_NOT_FOUND
        );
        cbm_project_free_fields(&mut shadow);
        cbm_store_close(s);
    }
}
#[test]
fn store_coverage_replace_rejects_invalid_row_arguments() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        assert_eq!(
            cbm_store_upsert_project(
                s,
                c"coverage-invalid".as_ptr(),
                c"/tmp/coverage-invalid".as_ptr()
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                c"coverage-invalid".as_ptr(),
                c"kept.c".as_ptr(),
                c"".as_ptr(),
                1,
                1
            ),
            CBM_STORE_OK
        );
        let kept = Row {
            fields: [
                c"kept.c".as_ptr(),
                c"parse_partial".as_ptr(),
                c"3-4".as_ptr(),
            ],
        };
        let original_meta = Meta {
            fields: [
                std::ptr::null(),
                c"before-invalid-call".as_ptr(),
                c"full".as_ptr(),
                std::ptr::null(),
                c"complete".as_ptr(),
            ],
            version: 1,
            hashes: true,
            ..Default::default()
        };
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-invalid".as_ptr(),
                &kept,
                1,
                &original_meta
            ),
            CBM_STORE_OK
        );
        let mut replacement_meta = original_meta;
        replacement_meta.fields[1] = c"must-not-commit".as_ptr();
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-invalid".as_ptr(),
                &kept,
                -1,
                &replacement_meta
            ),
            CBM_STORE_ERR
        );
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-invalid".as_ptr(),
                null_mut(),
                1,
                &replacement_meta
            ),
            CBM_STORE_ERR
        );
        let mut rows = null_mut::<Row>();
        let mut count = 0;
        assert_eq!(
            cbm_store_coverage_get(
                s,
                c"coverage-invalid".as_ptr(),
                &mut rows,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 1);
        assert_eq!(text((*rows).fields[0]), c"kept.c");
        assert_eq!(text((*rows).fields[2]), c"3-4");
        cbm_store_free_coverage(rows, count);
        let mut got = Meta::default();
        assert_eq!(
            cbm_store_coverage_meta_get(
                s,
                c"coverage-invalid".as_ptr(),
                &mut got
            ),
            CBM_STORE_OK
        );
        assert_eq!(text(got.fields[1]), c"before-invalid-call");
        cbm_store_coverage_meta_clear(&mut got);
        cbm_store_close(s);
    }
}
#[test]
fn store_coverage_replace_rolls_back_when_shadow_rebuild_fails() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        assert_eq!(
            cbm_store_upsert_project(
                s,
                c"coverage-shadow".as_ptr(),
                c"/tmp/coverage-shadow".as_ptr()
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                c"coverage-shadow".as_ptr(),
                c"old.c".as_ptr(),
                c"".as_ptr(),
                1,
                1
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                c"coverage-shadow".as_ptr(),
                c"new.c".as_ptr(),
                c"".as_ptr(),
                2,
                2
            ),
            CBM_STORE_OK
        );
        let old_row = Row {
            fields: [
                c"old.c".as_ptr(),
                c"parse_partial".as_ptr(),
                c"old-detail".as_ptr(),
            ],
        };
        let old_meta = Meta {
            fields: [
                std::ptr::null(),
                c"old-generation".as_ptr(),
                c"full".as_ptr(),
                std::ptr::null(),
                c"complete".as_ptr(),
            ],
            version: 1,
            hashes: true,
            ..Default::default()
        };
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-shadow".as_ptr(),
                &old_row,
                1,
                &old_meta
            ),
            CBM_STORE_OK
        );
        let old_shadow_nodes =
            cbm_store_count_nodes(s, c"coverage-shadow::missed".as_ptr());
        assert!(old_shadow_nodes > 0);
        assert_eq!(cbm_store_exec(s,c"CREATE TRIGGER fail_missed_insert BEFORE INSERT ON nodes WHEN NEW.project = 'coverage-shadow::missed' BEGIN SELECT RAISE(ABORT, 'forced missed shadow failure'); END;".as_ptr()),CBM_STORE_OK);
        let new_row = Row {
            fields: [
                c"new.c".as_ptr(),
                c"parse_partial".as_ptr(),
                c"new-detail".as_ptr(),
            ],
        };
        let mut new_meta = old_meta;
        new_meta.fields[1] = c"new-generation".as_ptr();
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-shadow".as_ptr(),
                &new_row,
                1,
                &new_meta
            ),
            CBM_STORE_ERR
        );
        let mut rows = null_mut::<Row>();
        let mut count = 0;
        assert_eq!(
            cbm_store_coverage_get(
                s,
                c"coverage-shadow".as_ptr(),
                &mut rows,
                &mut count
            ),
            CBM_STORE_OK
        );
        assert_eq!(count, 1);
        assert_eq!(text((*rows).fields[0]), c"old.c");
        assert_eq!(text((*rows).fields[2]), c"old-detail");
        cbm_store_free_coverage(rows, count);
        let mut got = Meta::default();
        assert_eq!(
            cbm_store_coverage_meta_get(
                s,
                c"coverage-shadow".as_ptr(),
                &mut got
            ),
            CBM_STORE_OK
        );
        assert_eq!(text(got.fields[1]), c"old-generation");
        cbm_store_coverage_meta_clear(&mut got);
        assert_eq!(
            cbm_store_count_nodes(s, c"coverage-shadow::missed".as_ptr()),
            old_shadow_nodes
        );
        cbm_store_close(s);
    }
}
unsafe fn coverage_shadow_fp(
    s: *mut c_void,
    project: *const c_char,
    out: *mut c_char,
    cap: usize,
) {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        (*out) = b'\0' as c_char;
        let mut key = [0; 256];
        libc::snprintf(
            key.as_mut_ptr(),
            size_of_val(&key),
            c"coverage_shadow_fp:%s".as_ptr(),
            project,
        );
        let mut stmt = null_mut::<sqlite3_stmt>();
        if sqlite3_prepare_v2(
            cbm_store_get_db(s),
            c"SELECT v FROM store_meta WHERE k = ?1;".as_ptr(),
            -1,
            &mut stmt,
            null_mut(),
        ) != SQLITE_OK
        {
            return;
        }
        sqlite3_bind_text(stmt, 1, key.as_mut_ptr(), -1, SQLITE_TRANSIENT());
        if (sqlite3_step(stmt) == SQLITE_ROW)
            && !sqlite3_column_text(stmt, 0).is_null()
        {
            libc::snprintf(
                out,
                cap,
                c"%s".as_ptr(),
                sqlite3_column_text(stmt, 0) as *const c_char,
            );
        }
        sqlite3_finalize(stmt);
    }
}
#[test]
fn store_coverage_shadow_excludes_unresolved_calls() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        let only = c"cov-unres-only".as_ptr();
        let mixed = c"cov-unres-mixed".as_ptr();
        let plain = c"cov-unres-plain".as_ptr();
        assert_eq!(
            cbm_store_upsert_project(s, only, c"/tmp/cov-unres-only".as_ptr()),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_project(s, mixed, c"/tmp/cov-unres-mixed".as_ptr()),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_project(s, plain, c"/tmp/cov-unres-plain".as_ptr()),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                only,
                c"src/a.go".as_ptr(),
                c"".as_ptr(),
                1,
                1
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                only,
                c"src/b.go".as_ptr(),
                c"".as_ptr(),
                2,
                2
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                mixed,
                c"src/both.go".as_ptr(),
                c"".as_ptr(),
                3,
                3
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                mixed,
                c"lib/calls.go".as_ptr(),
                c"".as_ptr(),
                4,
                4
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                plain,
                c"src/both.go".as_ptr(),
                c"".as_ptr(),
                3,
                3
            ),
            CBM_STORE_OK
        );
        let only_rows = [
            Row {
                fields: [
                    c"src/a.go".as_ptr(),
                    c"unresolved_calls".as_ptr(),
                    c"[{\"candidate\":\"a.f\"}]".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"src/b.go".as_ptr(),
                    c"unresolved_calls".as_ptr(),
                    c"[{\"candidate\":\"b.g\"}]".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"vendor".as_ptr(),
                    c"not_indexed_dir".as_ptr(),
                    c"excluded subtree".as_ptr(),
                ],
            },
        ];
        assert_eq!(
            cbm_store_coverage_replace(s, only, only_rows.as_ptr(), 3),
            CBM_STORE_OK
        );
        let mut got = null_mut::<Row>();
        let mut n = 0;
        assert_eq!(
            cbm_store_coverage_get(s, only, &mut got, &mut n),
            CBM_STORE_OK
        );
        assert_eq!(n, 3);
        cbm_store_free_coverage(got, n);
        assert_eq!(
            cbm_store_count_nodes(s, c"cov-unres-only::missed".as_ptr()),
            0
        );
        let mut shadow = Project::default();
        assert_eq!(
            cbm_store_get_project(
                s,
                c"cov-unres-only::missed".as_ptr(),
                &mut shadow
            ),
            CBM_STORE_NOT_FOUND
        );
        cbm_project_free_fields(&mut shadow);
        let mixed_rows = [
            Row {
                fields: [
                    c"src/both.go".as_ptr(),
                    c"parse_partial".as_ptr(),
                    c"3-4".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"src/both.go".as_ptr(),
                    c"unresolved_calls".as_ptr(),
                    c"[{\"candidate\":\"both.h\"}]".as_ptr(),
                ],
            },
            Row {
                fields: [
                    c"lib/calls.go".as_ptr(),
                    c"unresolved_calls".as_ptr(),
                    c"[{\"candidate\":\"calls.k\"}]".as_ptr(),
                ],
            },
        ];
        assert_eq!(
            cbm_store_coverage_replace(s, mixed, mixed_rows.as_ptr(), 3),
            CBM_STORE_OK
        );
        let mut nodes = null_mut::<Node>();
        let mut nc = 0;
        assert_eq!(
            cbm_store_find_nodes_by_label(
                s,
                c"cov-unres-mixed::missed".as_ptr(),
                c"File".as_ptr(),
                &mut nodes,
                &mut nc
            ),
            CBM_STORE_OK
        );
        assert_eq!(nc, 1);
        assert_eq!(text((*nodes).file_path), c"src/both.go");
        assert!(
            !libc::strstr(
                (*nodes).properties,
                c"\"kind\":\"parse_partial\"".as_ptr()
            )
            .is_null()
        );
        assert!(
            !libc::strstr((*nodes).properties, c"\"detail\":\"3-4\"".as_ptr())
                .is_null()
        );
        assert!(
            libc::strstr((*nodes).properties, c"unresolved_calls".as_ptr())
                .is_null()
        );
        cbm_store_free_nodes(nodes, nc);
        nodes = null_mut();
        nc = 0;
        assert_eq!(
            cbm_store_find_nodes_by_label(
                s,
                c"cov-unres-mixed::missed".as_ptr(),
                c"Folder".as_ptr(),
                &mut nodes,
                &mut nc
            ),
            CBM_STORE_OK
        );
        assert_eq!(nc, 1);
        assert_eq!(text((*nodes).name), c"src");
        cbm_store_free_nodes(nodes, nc);
        let plain_row = Row {
            fields: [
                c"src/both.go".as_ptr(),
                c"parse_partial".as_ptr(),
                c"3-4".as_ptr(),
            ],
        };
        assert_eq!(
            cbm_store_coverage_replace(s, plain, &plain_row, 1),
            CBM_STORE_OK
        );
        let mut fp_mixed = [0; 128];
        let mut fp_plain = [0; 128];
        coverage_shadow_fp(
            s,
            mixed,
            fp_mixed.as_mut_ptr(),
            size_of_val(&fp_mixed),
        );
        coverage_shadow_fp(
            s,
            plain,
            fp_plain.as_mut_ptr(),
            size_of_val(&fp_plain),
        );
        assert!(fp_plain[0] != b'\0' as c_char);
        assert_eq!(text(fp_mixed.as_mut_ptr()), text(fp_plain.as_mut_ptr()));
        cbm_store_close(s);
    }
}
#[test]
fn store_coverage_meta_indexed_checkout_sha_roundtrip_and_rollback() {
    // SAFETY: Inputs live through each ABI call. Read owned rows before releasing them.
    unsafe {
        let s = cbm_store_open_memory();
        assert!(!s.is_null());
        assert_eq!(
            cbm_store_upsert_project(
                s,
                c"coverage-sha".as_ptr(),
                c"/tmp/coverage-sha".as_ptr()
            ),
            CBM_STORE_OK
        );
        assert_eq!(
            cbm_store_upsert_file_hash(
                s,
                c"coverage-sha".as_ptr(),
                c"keep.c".as_ptr(),
                c"".as_ptr(),
                1,
                1
            ),
            CBM_STORE_OK
        );
        let row = Row {
            fields: [
                c"keep.c".as_ptr(),
                c"parse_partial".as_ptr(),
                c"1-2".as_ptr(),
            ],
        };
        let no_sha_meta = Meta {
            fields: [
                std::ptr::null(),
                c"gen-0".as_ptr(),
                c"full".as_ptr(),
                std::ptr::null(),
                c"complete".as_ptr(),
            ],
            version: 1,
            hashes: true,
            ..Default::default()
        };
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-sha".as_ptr(),
                &row,
                1,
                &no_sha_meta
            ),
            CBM_STORE_OK
        );
        let mut got = Meta::default();
        assert_eq!(
            cbm_store_coverage_meta_get(s, c"coverage-sha".as_ptr(), &mut got),
            CBM_STORE_OK
        );
        assert!(got.checkout.is_null());
        cbm_store_coverage_meta_clear(&mut got);
        let mut sha_meta = no_sha_meta;
        sha_meta.fields[1] = c"gen-1".as_ptr();
        sha_meta.checkout = c"0123456789abcdef0123456789abcdef01234567".as_ptr();
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-sha".as_ptr(),
                &row,
                1,
                &sha_meta
            ),
            CBM_STORE_OK
        );
        got = Meta::default();
        assert_eq!(
            cbm_store_coverage_meta_get(s, c"coverage-sha".as_ptr(), &mut got),
            CBM_STORE_OK
        );
        assert_eq!(
            text(got.checkout),
            c"0123456789abcdef0123456789abcdef01234567"
        );
        assert_eq!(text(got.fields[1]), c"gen-1");
        cbm_store_coverage_meta_clear(&mut got);
        let mut new_meta = sha_meta;
        new_meta.fields[1] = c"gen-2".as_ptr();
        new_meta.checkout = c"abcdef0123456789abcdef0123456789abcdef01".as_ptr();
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-sha".as_ptr(),
                &row,
                1,
                &new_meta
            ),
            CBM_STORE_OK
        );
        got = Meta::default();
        assert_eq!(
            cbm_store_coverage_meta_get(s, c"coverage-sha".as_ptr(), &mut got),
            CBM_STORE_OK
        );
        assert_eq!(
            text(got.checkout),
            c"abcdef0123456789abcdef0123456789abcdef01"
        );
        assert_eq!(text(got.fields[1]), c"gen-2");
        cbm_store_coverage_meta_clear(&mut got);
        assert_eq!(cbm_store_exec(s,c"CREATE TRIGGER fail_sha_missed_insert BEFORE INSERT ON nodes WHEN NEW.project = 'coverage-sha::missed' BEGIN SELECT RAISE(ABORT, 'forced sha shadow failure'); END;".as_ptr()),CBM_STORE_OK);
        let mut failed_meta = new_meta;
        failed_meta.fields[1] = c"gen-must-not-commit".as_ptr();
        failed_meta.checkout =
            c"deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".as_ptr();
        let mut failed_row = row;
        failed_row.fields[2] = c"changed-to-force-shadow-rebuild".as_ptr();
        assert_eq!(
            cbm_store_coverage_replace_ex(
                s,
                c"coverage-sha".as_ptr(),
                &failed_row,
                1,
                &failed_meta
            ),
            CBM_STORE_ERR
        );
        got = Meta::default();
        assert_eq!(
            cbm_store_coverage_meta_get(s, c"coverage-sha".as_ptr(), &mut got),
            CBM_STORE_OK
        );
        assert_eq!(text(got.fields[1]), c"gen-2");
        assert_eq!(
            text(got.checkout),
            c"abcdef0123456789abcdef0123456789abcdef01"
        );
        cbm_store_coverage_meta_clear(&mut got);
        cbm_store_close(s);
    }
}
