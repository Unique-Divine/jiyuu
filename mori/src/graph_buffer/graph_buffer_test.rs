use super::*;
use std::ffi::CString;

fn buffer() -> *mut Buffer {
    // SAFETY: The constructor copies both strings.
    let g = unsafe { cbm_gbuf_new(c"test".as_ptr(), c"/tmp".as_ptr()) };
    assert!(!g.is_null());
    g
}
unsafe fn str_value<'a>(p: *const c_char) -> &'a str {
    assert!(!p.is_null());
    // SAFETY: Tests borrow terminated fields only until mutation or free.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap()
}
fn fail_growth(class: i32) {
    allocation_failure::arm(class, None);
}
fn fail_string(n: usize) {
    allocation_failure::arm(STRING, Some(n));
}
fn injected() -> bool {
    allocation_failure::consumed()
}
#[test]
fn gbuf_create_free() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = cbm_gbuf_new(c"test-proj".as_ptr(), c"/tmp/repo".as_ptr());
        assert!(!gb.is_null());
        assert_eq!(cbm_gbuf_node_count(gb), 0);
        assert_eq!(cbm_gbuf_edge_count(gb), 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_free_null() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        cbm_gbuf_free(ptr::null_mut());
    }
}
#[test]
fn gbuf_upsert_node() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let id = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"main".as_ptr(),
            c"pkg.main".as_ptr(),
            c"main.go".as_ptr(),
            1,
            10,
            c"{}".as_ptr(),
        );
        assert!(id > 0);
        assert_eq!(cbm_gbuf_node_count(gb), 1);
        let n = cbm_gbuf_find_by_qn(gb, c"pkg.main".as_ptr());
        assert!(!n.is_null());
        assert_eq!(str_value((*n).label), "Function");
        assert_eq!(str_value((*n).name), "main");
        assert_eq!(str_value((*n).qualified_name), "pkg.main");
        assert_eq!(str_value((*n).file_path), "main.go");
        assert_eq!((*n).start_line, 1);
        assert_eq!((*n).end_line, 10);
        assert_eq!((*n).id, id);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_upsert_updates() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let id1 = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"main".as_ptr(),
            c"pkg.main".as_ptr(),
            c"main.go".as_ptr(),
            1,
            10,
            c"{}".as_ptr(),
        );
        let id2 = cbm_gbuf_upsert_node(
            gb,
            c"Method".as_ptr(),
            c"main".as_ptr(),
            c"pkg.main".as_ptr(),
            c"main.go".as_ptr(),
            5,
            20,
            c"{\"key\":\"val\"}".as_ptr(),
        );
        assert_eq!(id1, id2);
        assert_eq!(cbm_gbuf_node_count(gb), 1);
        let n = cbm_gbuf_find_by_qn(gb, c"pkg.main".as_ptr());
        assert!(!n.is_null());
        assert_eq!(str_value((*n).label), "Method");
        assert_eq!((*n).end_line, 20);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_by_id() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let id = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"foo".as_ptr(),
            c"pkg.foo".as_ptr(),
            c"foo.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let n = cbm_gbuf_find_by_id(gb, id);
        assert!(!n.is_null());
        assert_eq!(str_value((*n).name), "foo");
        assert!(cbm_gbuf_find_by_id(gb, 999).is_null());
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_by_label() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"foo".as_ptr(),
            c"pkg.foo".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"bar".as_ptr(),
            c"pkg.bar".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Class".as_ptr(),
            c"Baz".as_ptr(),
            c"pkg.Baz".as_ptr(),
            c"f.go".as_ptr(),
            11,
            20,
            c"{}".as_ptr(),
        );
        let mut nodes = ptr::null();
        let mut count = 0;
        let mut rc = cbm_gbuf_find_by_label(
            gb,
            c"Function".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, 0);
        assert_eq!(count, 2);
        rc = cbm_gbuf_find_by_label(
            gb,
            c"Class".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, 0);
        assert_eq!(count, 1);
        rc = cbm_gbuf_find_by_label(
            gb,
            c"Module".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, 0);
        assert_eq!(count, 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_by_name() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"main".as_ptr(),
            c"a.main".as_ptr(),
            c"a.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"main".as_ptr(),
            c"b.main".as_ptr(),
            c"b.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let mut nodes = ptr::null();
        let mut count = 0;
        let rc =
            cbm_gbuf_find_by_name(gb, c"main".as_ptr(), &mut nodes, &mut count);
        assert_eq!(rc, 0);
        assert_eq!(count, 2);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_insert_edge() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let n1 = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let n2 = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        let eid =
            cbm_gbuf_insert_edge(gb, n1, n2, c"CALLS".as_ptr(), c"{}".as_ptr());
        assert!(eid > 0);
        assert_eq!(cbm_gbuf_edge_count(gb), 1);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_edge_append_oom_is_not_success() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        assert!(!gb.is_null());
        let source = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let target = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        assert!(source > 0);
        assert!(target > 0);
        assert_eq!(cbm_gbuf_edge_count(gb), 0);
        fail_growth(ARRAY);
        let failed = cbm_gbuf_insert_edge(
            gb,
            source,
            target,
            c"CALLS".as_ptr(),
            c"{}".as_ptr(),
        );
        let injected = injected();
        let after_failure = cbm_gbuf_edge_count(gb);
        let retry = cbm_gbuf_insert_edge(
            gb,
            source,
            target,
            c"CALLS".as_ptr(),
            c"{}".as_ptr(),
        );
        let after_retry = cbm_gbuf_edge_count(gb);
        cbm_gbuf_free(gb);
        assert!(injected);
        assert_eq!(failed, 0);
        assert_eq!(after_failure, 0);
        assert!(retry > 0);
        assert_eq!(after_retry, 1);
    }
}
#[test]
fn gbuf_edge_dedup() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let n1 = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let n2 = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        let eid1 =
            cbm_gbuf_insert_edge(gb, n1, n2, c"CALLS".as_ptr(), c"{}".as_ptr());
        let eid2 = cbm_gbuf_insert_edge(
            gb,
            n1,
            n2,
            c"CALLS".as_ptr(),
            c"{\"weight\":5}".as_ptr(),
        );
        assert_eq!(eid1, eid2);
        assert_eq!(cbm_gbuf_edge_count(gb), 1);
        let eid3 = cbm_gbuf_insert_edge(
            gb,
            n1,
            n2,
            c"IMPORTS".as_ptr(),
            c"{}".as_ptr(),
        );
        assert_ne!(eid1, eid3);
        assert_eq!(cbm_gbuf_edge_count(gb), 2);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_edge_props_merge_is_order_independent() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let lsp = c"{\"callee\":\"f\",\"confidence\":0.95,\"strategy\":\"lsp\"}"
            .as_ptr();
        let txt =
            c"{\"callee\":\"f\",\"confidence\":0.40,\"strategy\":\"registry\"}"
                .as_ptr();
        let fwd = buffer();
        let a1 = cbm_gbuf_upsert_node(
            fwd,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b1 = cbm_gbuf_upsert_node(
            fwd,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(fwd, a1, b1, c"CALLS".as_ptr(), lsp);
        cbm_gbuf_insert_edge(fwd, a1, b1, c"CALLS".as_ptr(), txt);
        let rev = buffer();
        let a2 = cbm_gbuf_upsert_node(
            rev,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b2 = cbm_gbuf_upsert_node(
            rev,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(rev, a2, b2, c"CALLS".as_ptr(), txt);
        cbm_gbuf_insert_edge(rev, a2, b2, c"CALLS".as_ptr(), lsp);
        let mut fe = ptr::null();
        let mut re = ptr::null();
        let mut fc = 0;
        let mut rc = 0;
        cbm_gbuf_find_edges_by_type(fwd, c"CALLS".as_ptr(), &mut fe, &mut fc);
        cbm_gbuf_find_edges_by_type(rev, c"CALLS".as_ptr(), &mut re, &mut rc);
        assert_eq!(fc, 1);
        assert_eq!(rc, 1);
        assert_eq!(
            str_value((**fe).properties_json),
            str_value((**re).properties_json)
        );
        cbm_gbuf_free(fwd);
        cbm_gbuf_free(rev);
    }
}
#[test]
fn gbuf_edge_props_merge_prefers_higher_confidence() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let lsp = c"{\"callee\":\"f\",\"confidence\":0.95,\"strategy\":\"lsp\"}"
            .as_ptr();
        let txt =
            c"{\"callee\":\"f\",\"confidence\":0.40,\"strategy\":\"registry\"}"
                .as_ptr();
        let gb = buffer();
        let a = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), lsp);
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), txt);
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_type(
            gb,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 1);
        assert!(
            str_value((**edges).properties_json)
                .contains(str_value(c"\"strategy\":\"lsp\"".as_ptr()))
        );
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_edge_props_unreadable_confidence_does_not_displace_absent() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let no_conf = c"{\"callee\":\"f\",\"strategy\":\"lsp\"}".as_ptr();
        let bad_conf =
            c"{\"callee\":\"f\",\"confidence\":null,\"strategy\":\"registry\"}"
                .as_ptr();
        let gb = buffer();
        let a = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), no_conf);
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), bad_conf);
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_type(
            gb,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 1);
        assert!(
            str_value((**edges).properties_json)
                .contains(str_value(c"\"strategy\":\"lsp\"".as_ptr()))
        );
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_edge_props_merge_keeps_existing_on_empty() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let lsp = c"{\"callee\":\"f\",\"confidence\":0.95,\"strategy\":\"lsp\"}"
            .as_ptr();
        let gb = buffer();
        let a = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), lsp);
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), c"{}".as_ptr());
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_type(
            gb,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 1);
        assert!(
            str_value((**edges).properties_json)
                .contains(str_value(c"\"strategy\":\"lsp\"".as_ptr()))
        );
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_imports_multi_symbol_dedup() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let consumer = cbm_gbuf_upsert_node(
            gb,
            c"File".as_ptr(),
            c"consumer.ts".as_ptr(),
            c"pkg.consumer".as_ptr(),
            c"consumer.ts".as_ptr(),
            1,
            1,
            c"{}".as_ptr(),
        );
        let lib = cbm_gbuf_upsert_node(
            gb,
            c"File".as_ptr(),
            c"lib.ts".as_ptr(),
            c"pkg.lib".as_ptr(),
            c"lib.ts".as_ptr(),
            1,
            1,
            c"{}".as_ptr(),
        );
        let eid_a = cbm_gbuf_insert_edge(
            gb,
            consumer,
            lib,
            c"IMPORTS".as_ptr(),
            c"{\"local_name\":\"A\"}".as_ptr(),
        );
        let eid_b = cbm_gbuf_insert_edge(
            gb,
            consumer,
            lib,
            c"IMPORTS".as_ptr(),
            c"{\"local_name\":\"B\"}".as_ptr(),
        );
        assert!(eid_a > 0);
        assert!(eid_b > 0);
        assert_ne!(eid_a, eid_b);
        assert_eq!(cbm_gbuf_edge_count(gb), 2);
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_source_type(
            gb,
            consumer,
            c"IMPORTS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 2);
        assert!(
            str_value((**edges).properties_json)
                .contains(str_value(c"\"local_name\":\"A\"".as_ptr()))
                || str_value((**edges.add(1)).properties_json)
                    .contains(str_value(c"\"local_name\":\"A\"".as_ptr()))
        );
        assert!(
            str_value((**edges).properties_json)
                .contains(str_value(c"\"local_name\":\"B\"".as_ptr()))
                || str_value((**edges.add(1)).properties_json)
                    .contains(str_value(c"\"local_name\":\"B\"".as_ptr()))
        );
        let eid_a_again = cbm_gbuf_insert_edge(
            gb,
            consumer,
            lib,
            c"IMPORTS".as_ptr(),
            c"{\"local_name\":\"A\"}".as_ptr(),
        );
        assert_eq!(eid_a_again, eid_a);
        assert_eq!(cbm_gbuf_edge_count(gb), 2);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_edges_by_source_type() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let a = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        let c = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"c".as_ptr(),
            c"pkg.c".as_ptr(),
            c"f.go".as_ptr(),
            11,
            15,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, a, c, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, a, b, c"IMPORTS".as_ptr(), c"{}".as_ptr());
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_source_type(
            gb,
            a,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 2);
        cbm_gbuf_find_edges_by_source_type(
            gb,
            a,
            c"IMPORTS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 1);
        cbm_gbuf_find_edges_by_source_type(
            gb,
            b,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_edges_by_target_type() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let a = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), c"{}".as_ptr());
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_target_type(
            gb,
            b,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 1);
        cbm_gbuf_find_edges_by_target_type(
            gb,
            a,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_edges_by_type() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let a = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, b, a, c"CALLS".as_ptr(), c"{}".as_ptr());
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_type(
            gb,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 2);
        cbm_gbuf_find_edges_by_type(
            gb,
            c"IMPORTS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_edge_count_by_type() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let a = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        let c = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"c".as_ptr(),
            c"pkg.c".as_ptr(),
            c"f.go".as_ptr(),
            11,
            15,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, a, c, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, b, c, c"IMPORTS".as_ptr(), c"{}".as_ptr());
        assert_eq!(cbm_gbuf_edge_count_by_type(gb, c"CALLS".as_ptr()), 2);
        assert_eq!(cbm_gbuf_edge_count_by_type(gb, c"IMPORTS".as_ptr()), 1);
        assert_eq!(cbm_gbuf_edge_count_by_type(gb, c"HTTP_CALLS".as_ptr()), 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_upsert_null_qn() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let id = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"foo".as_ptr(),
            ptr::null_mut(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        assert_eq!(id, 0);
        assert_eq!(cbm_gbuf_node_count(gb), 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_upsert_empty_qn() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let id = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"anon".as_ptr(),
            c"".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        assert!(id > 0);
        assert_eq!(cbm_gbuf_node_count(gb), 1);
        let n = cbm_gbuf_find_by_qn(gb, c"".as_ptr());
        assert!(!n.is_null());
        assert_eq!(str_value((*n).qualified_name), "");
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_upsert_same_qn_updates_all_fields() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let id1 = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"old_name".as_ptr(),
            c"pkg.fn".as_ptr(),
            c"old.go".as_ptr(),
            1,
            10,
            c"{\"k\":\"v1\"}".as_ptr(),
        );
        let id2 = cbm_gbuf_upsert_node(
            gb,
            c"Method".as_ptr(),
            c"new_name".as_ptr(),
            c"pkg.fn".as_ptr(),
            c"new.go".as_ptr(),
            20,
            30,
            c"{\"k\":\"v2\"}".as_ptr(),
        );
        assert_eq!(id1, id2);
        assert_eq!(cbm_gbuf_node_count(gb), 1);
        cbm_gbuf_settle_variants(gb);
        let n = cbm_gbuf_find_by_qn(gb, c"pkg.fn".as_ptr());
        assert!(!n.is_null());
        assert_eq!(str_value((*n).label), "Method");
        assert_eq!(str_value((*n).name), "new_name");
        assert_eq!(str_value((*n).file_path), "new.go");
        assert_eq!((*n).start_line, 20);
        assert_eq!((*n).end_line, 30);
        assert_eq!(str_value((*n).properties_json),str_value(c"{\"k\":\"v2\",\"variants\":[{\"file_path\":\"new.go\",\"start_line\":20,\"end_line\":30},{\"file_path\":\"old.go\",\"start_line\":1,\"end_line\":10}]}".as_ptr()));
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_upsert_definition_beats_same_qn_macro_c1() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"assert".as_ptr(),
            c"p.cond.assert".as_ptr(),
            c"cond.clsp".as_ptr(),
            742,
            779,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Macro".as_ptr(),
            c"assert".as_ptr(),
            c"p.cond.assert".as_ptr(),
            c"cond.clsp".as_ptr(),
            781,
            782,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Macro".as_ptr(),
            c"curry".as_ptr(),
            c"p.util.curry".as_ptr(),
            c"util.clib".as_ptr(),
            464,
            465,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"curry".as_ptr(),
            c"p.util.curry".as_ptr(),
            c"util.clib".as_ptr(),
            3193,
            3209,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Constant".as_ptr(),
            c"limit".as_ptr(),
            c"p.x.limit".as_ptr(),
            c"x.clsp".as_ptr(),
            653,
            653,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Macro".as_ptr(),
            c"limit".as_ptr(),
            c"p.x.limit".as_ptr(),
            c"x.clib".as_ptr(),
            9,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Macro".as_ptr(),
            c"M".as_ptr(),
            c"p.m.M".as_ptr(),
            c"m.clib".as_ptr(),
            1,
            2,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Macro".as_ptr(),
            c"M".as_ptr(),
            c"p.m.M".as_ptr(),
            c"m.clib".as_ptr(),
            9,
            10,
            c"{}".as_ptr(),
        );
        let mut n = cbm_gbuf_find_by_qn(gb, c"p.cond.assert".as_ptr());
        assert!(!n.is_null());
        assert_eq!(str_value((*n).label), "Function");
        assert_eq!((*n).start_line, 742);
        n = cbm_gbuf_find_by_qn(gb, c"p.util.curry".as_ptr());
        assert!(!n.is_null());
        assert_eq!(str_value((*n).label), "Function");
        assert_eq!((*n).start_line, 3193);
        n = cbm_gbuf_find_by_qn(gb, c"p.x.limit".as_ptr());
        assert!(!n.is_null());
        assert_eq!(str_value((*n).label), "Constant");
        assert_eq!(str_value((*n).file_path), "x.clsp");
        n = cbm_gbuf_find_by_qn(gb, c"p.m.M".as_ptr());
        assert!(!n.is_null());
        assert_eq!((*n).start_line, 9);
        let mut macros = ptr::null();
        let mut macro_count = -1;
        assert_eq!(
            cbm_gbuf_find_by_label(
                gb,
                c"Macro".as_ptr(),
                &mut macros,
                &mut macro_count
            ),
            0
        );
        assert_eq!(macro_count, 1);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_by_qn_missing() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"foo".as_ptr(),
            c"pkg.foo".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        assert!(cbm_gbuf_find_by_qn(gb, c"does.not.exist".as_ptr()).is_null());
        assert!(cbm_gbuf_find_by_qn(gb, c"".as_ptr()).is_null());
        assert!(cbm_gbuf_find_by_qn(gb, c"pkg.FOO".as_ptr()).is_null());
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_by_id_missing() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"foo".as_ptr(),
            c"pkg.foo".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        assert!(cbm_gbuf_find_by_id(gb, 0).is_null());
        assert!(cbm_gbuf_find_by_id(gb, -1).is_null());
        assert!(cbm_gbuf_find_by_id(gb, 999).is_null());
        assert!(cbm_gbuf_find_by_id(gb, i64::MAX).is_null());
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_by_label_no_matches() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"foo".as_ptr(),
            c"pkg.foo".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let mut nodes = ptr::null();
        let mut count = 0;
        let rc = cbm_gbuf_find_by_label(
            gb,
            c"Route".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, 0);
        assert_eq!(count, 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_by_name_multiple() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"init".as_ptr(),
            c"a.init".as_ptr(),
            c"a.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"init".as_ptr(),
            c"b.init".as_ptr(),
            c"b.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Method".as_ptr(),
            c"init".as_ptr(),
            c"c.S.init".as_ptr(),
            c"c.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"other".as_ptr(),
            c"d.other".as_ptr(),
            c"d.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let mut nodes = ptr::null();
        let mut count = 0;
        let mut rc =
            cbm_gbuf_find_by_name(gb, c"init".as_ptr(), &mut nodes, &mut count);
        assert_eq!(rc, 0);
        assert_eq!(count, 3);
        rc =
            cbm_gbuf_find_by_name(gb, c"other".as_ptr(), &mut nodes, &mut count);
        assert_eq!(rc, 0);
        assert_eq!(count, 1);
        rc = cbm_gbuf_find_by_name(
            gb,
            c"missing".as_ptr(),
            &mut nodes,
            &mut count,
        );
        assert_eq!(rc, 0);
        assert_eq!(count, 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_delete_unreferenced_cascades_edges() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let f = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"fn".as_ptr(),
            c"pkg.fn".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let c = cbm_gbuf_upsert_node(
            gb,
            c"Class".as_ptr(),
            c"Cls".as_ptr(),
            c"pkg.Cls".as_ptr(),
            c"f.go".as_ptr(),
            10,
            20,
            c"{}".as_ptr(),
        );
        let m = cbm_gbuf_upsert_node(
            gb,
            c"Method".as_ptr(),
            c"meth".as_ptr(),
            c"pkg.Cls.meth".as_ptr(),
            c"f.go".as_ptr(),
            12,
            18,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(gb, f, c, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, f, m, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, m, f, c"CALLS".as_ptr(), c"{}".as_ptr());
        assert_eq!(cbm_gbuf_edge_count(gb), 3);
        let types = [c"IMPORTS".as_ptr(), ptr::null()];
        assert_eq!(
            cbm_gbuf_delete_unreferenced(gb, c"Class".as_ptr(), types.as_ptr()),
            1
        );
        assert_eq!(cbm_gbuf_node_count(gb), 2);
        assert_eq!(cbm_gbuf_edge_count(gb), 2);
        let mut edges = ptr::null();
        let mut ecount = 0;
        cbm_gbuf_find_edges_by_source_type(
            gb,
            f,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut ecount,
        );
        assert_eq!(ecount, 1);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_node_count_empty() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        assert_eq!(cbm_gbuf_node_count(gb), 0);
        assert_eq!(cbm_gbuf_node_count(ptr::null_mut()), 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_edge_nonexistent_endpoints() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let eid = cbm_gbuf_insert_edge(
            gb,
            9999,
            8888,
            c"CALLS".as_ptr(),
            c"{}".as_ptr(),
        );
        assert!(eid > 0);
        assert_eq!(cbm_gbuf_edge_count(gb), 1);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_edge_dedup_merges_properties() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let a = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        let eid1 = cbm_gbuf_insert_edge(
            gb,
            a,
            b,
            c"CALLS".as_ptr(),
            c"{\"weight\":1}".as_ptr(),
        );
        let eid2 = cbm_gbuf_insert_edge(
            gb,
            a,
            b,
            c"CALLS".as_ptr(),
            c"{\"weight\":5}".as_ptr(),
        );
        assert_eq!(eid1, eid2);
        assert_eq!(cbm_gbuf_edge_count(gb), 1);
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_source_type(
            gb,
            a,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 1);
        assert_eq!(
            str_value((**edges).properties_json),
            str_value(c"{\"weight\":5}".as_ptr())
        );
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_edge_count_empty() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        assert_eq!(cbm_gbuf_edge_count(gb), 0);
        assert_eq!(cbm_gbuf_edge_count(ptr::null_mut()), 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_edge_count_by_type_missing() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        assert_eq!(cbm_gbuf_edge_count_by_type(gb, c"CALLS".as_ptr()), 0);
        assert_eq!(cbm_gbuf_edge_count_by_type(gb, c"UNKNOWN".as_ptr()), 0);
        assert_eq!(cbm_gbuf_edge_count_by_type(gb, c"".as_ptr()), 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_delete_edges_preserves_other_types() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let a = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        let c = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"c".as_ptr(),
            c"pkg.c".as_ptr(),
            c"f.go".as_ptr(),
            11,
            15,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, b, c, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, a, b, c"IMPORTS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, a, c, c"HTTP_CALLS".as_ptr(), c"{}".as_ptr());
        assert_eq!(cbm_gbuf_edge_count(gb), 4);
        let mut calls = ptr::null();
        let mut n = 0;
        assert_eq!(
            cbm_gbuf_find_edges_by_type(
                gb,
                c"CALLS".as_ptr(),
                &mut calls,
                &mut n
            ),
            0
        );
        assert_eq!(n, 2);
        let mut remove = [*calls, *calls.add(1)];
        assert_eq!(cbm_gbuf_delete_edges(gb, remove.as_mut_ptr(), n), 0);
        assert_eq!(cbm_gbuf_edge_count(gb), 2);
        assert_eq!(cbm_gbuf_edge_count_by_type(gb, c"CALLS".as_ptr()), 0);
        assert_eq!(cbm_gbuf_edge_count_by_type(gb, c"IMPORTS".as_ptr()), 1);
        assert_eq!(cbm_gbuf_edge_count_by_type(gb, c"HTTP_CALLS".as_ptr()), 1);
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_source_type(
            gb,
            a,
            c"IMPORTS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 1);
        cbm_gbuf_find_edges_by_target_type(
            gb,
            c,
            c"HTTP_CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 1);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_find_edges_by_target_type_multiple() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let a = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        let c = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"c".as_ptr(),
            c"pkg.c".as_ptr(),
            c"f.go".as_ptr(),
            11,
            15,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(gb, a, b, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_insert_edge(gb, c, b, c"CALLS".as_ptr(), c"{}".as_ptr());
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_target_type(
            gb,
            b,
            c"CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 2);
        cbm_gbuf_find_edges_by_target_type(
            gb,
            b,
            c"IMPORTS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 0);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_merge_overlapping_qns() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let dst = buffer();
        let src = buffer();
        cbm_gbuf_upsert_node(
            dst,
            c"Function".as_ptr(),
            c"fn_old".as_ptr(),
            c"pkg.fn".as_ptr(),
            c"old.go".as_ptr(),
            1,
            10,
            c"{\"from\":\"dst\"}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            dst,
            c"Function".as_ptr(),
            c"unique_dst".as_ptr(),
            c"pkg.unique_dst".as_ptr(),
            c"u.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            src,
            c"Method".as_ptr(),
            c"fn_new".as_ptr(),
            c"pkg.fn".as_ptr(),
            c"new.go".as_ptr(),
            20,
            30,
            c"{\"from\":\"src\"}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            src,
            c"Function".as_ptr(),
            c"unique_src".as_ptr(),
            c"pkg.unique_src".as_ptr(),
            c"s.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let rc = cbm_gbuf_merge(dst, src);
        assert_eq!(rc, 0);
        assert_eq!(cbm_gbuf_node_count(dst), 3);
        cbm_gbuf_settle_variants(dst);
        let n = cbm_gbuf_find_by_qn(dst, c"pkg.fn".as_ptr());
        assert!(!n.is_null());
        assert_eq!(str_value((*n).label), "Method");
        assert_eq!(str_value((*n).name), "fn_new");
        assert_eq!(str_value((*n).file_path), "new.go");
        assert_eq!((*n).start_line, 20);
        assert_eq!(str_value((*n).properties_json),str_value(c"{\"from\":\"src\",\"variants\":[{\"file_path\":\"new.go\",\"start_line\":20,\"end_line\":30},{\"file_path\":\"old.go\",\"start_line\":1,\"end_line\":10}]}".as_ptr()));
        assert!(!cbm_gbuf_find_by_qn(dst, c"pkg.unique_dst".as_ptr()).is_null());
        assert!(!cbm_gbuf_find_by_qn(dst, c"pkg.unique_src".as_ptr()).is_null());
        cbm_gbuf_free(dst);
        cbm_gbuf_free(src);
    }
}
#[test]
fn gbuf_merge_edge_dedup() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let shared = AtomicI64::new(1);
        let dst = cbm_gbuf_new_shared_ids(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::from_ref(&shared).cast_mut(),
        );
        let src = cbm_gbuf_new_shared_ids(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::from_ref(&shared).cast_mut(),
        );
        let a = cbm_gbuf_upsert_node(
            dst,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            dst,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(dst, a, b, c"CALLS".as_ptr(), c"{}".as_ptr());
        cbm_gbuf_upsert_node(
            src,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            src,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        let sa = cbm_gbuf_find_by_qn(src, c"pkg.a".as_ptr())
            .as_ref()
            .unwrap()
            .id;
        let sb = cbm_gbuf_find_by_qn(src, c"pkg.b".as_ptr())
            .as_ref()
            .unwrap()
            .id;
        cbm_gbuf_insert_edge(src, sa, sb, c"CALLS".as_ptr(), c"{}".as_ptr());
        let rc = cbm_gbuf_merge(dst, src);
        assert_eq!(rc, 0);
        assert_eq!(cbm_gbuf_node_count(dst), 2);
        assert_eq!(cbm_gbuf_edge_count(dst), 1);
        cbm_gbuf_free(dst);
        cbm_gbuf_free(src);
    }
}
#[test]
fn gbuf_merge_empty_src_into_populated_dst() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let dst = buffer();
        let src = buffer();
        cbm_gbuf_upsert_node(
            dst,
            c"Function".as_ptr(),
            c"foo".as_ptr(),
            c"pkg.foo".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        cbm_gbuf_upsert_node(
            dst,
            c"Function".as_ptr(),
            c"bar".as_ptr(),
            c"pkg.bar".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        let rc = cbm_gbuf_merge(dst, src);
        assert_eq!(rc, 0);
        assert_eq!(cbm_gbuf_node_count(dst), 2);
        cbm_gbuf_free(dst);
        cbm_gbuf_free(src);
    }
}
#[test]
fn gbuf_worker_merge_keeps_canonical_ids_and_edge_order() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let shared = AtomicI64::new(1);
        let dst = cbm_gbuf_new_shared_ids(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::from_ref(&shared).cast_mut(),
        );
        let src = cbm_gbuf_new_worker(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::from_ref(&shared).cast_mut(),
        );
        let folder = cbm_gbuf_upsert_node(
            dst,
            c"Folder".as_ptr(),
            c"pkg".as_ptr(),
            c"pkg".as_ptr(),
            c"pkg".as_ptr(),
            0,
            0,
            c"{}".as_ptr(),
        );
        let function = cbm_gbuf_upsert_node(
            dst,
            c"Function".as_ptr(),
            c"f".as_ptr(),
            c"pkg.f".as_ptr(),
            c"z.go".as_ptr(),
            1,
            4,
            c"{}".as_ptr(),
        );
        let module = cbm_gbuf_upsert_node(
            src,
            c"Module".as_ptr(),
            c"pkg".as_ptr(),
            c"pkg".as_ptr(),
            c"a.go".as_ptr(),
            1,
            4,
            c"{}".as_ptr(),
        );
        let worker_fn = cbm_gbuf_upsert_node(
            src,
            c"Function".as_ptr(),
            c"f".as_ptr(),
            c"pkg.f".as_ptr(),
            c"a.go".as_ptr(),
            1,
            4,
            c"{\"worker\":true}".as_ptr(),
        );
        let new_fn = cbm_gbuf_upsert_node(
            src,
            c"Function".as_ptr(),
            c"g".as_ptr(),
            c"pkg.g".as_ptr(),
            c"a.go".as_ptr(),
            6,
            8,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(
            src,
            module,
            worker_fn,
            c"CALLS".as_ptr(),
            c"{\"ordinal\":1}".as_ptr(),
        );
        cbm_gbuf_insert_edge(
            src,
            worker_fn,
            new_fn,
            c"CALLS".as_ptr(),
            c"{\"ordinal\":2}".as_ptr(),
        );
        assert_eq!(cbm_gbuf_merge(dst, src), 0);
        cbm_gbuf_free(src);
        assert_eq!(cbm_gbuf_merge(dst, dst), 0);
        let container = cbm_gbuf_find_by_qn(dst, c"pkg".as_ptr());
        assert!(!container.is_null());
        assert_eq!((*container).id, folder);
        assert_eq!(str_value((*container).label), "Folder");
        let updated = cbm_gbuf_find_by_qn(dst, c"pkg.f".as_ptr());
        assert!(!updated.is_null());
        assert_eq!((*updated).id, function);
        assert_eq!(str_value((*updated).file_path), "a.go");
        assert_eq!(
            str_value((*updated).properties_json),
            str_value(c"{\"worker\":true}".as_ptr())
        );
        let copied = cbm_gbuf_find_by_qn(dst, c"pkg.g".as_ptr());
        assert!(!copied.is_null());
        assert_eq!((*copied).id, new_fn);
        let mut edges = ptr::null();
        let mut count = 0;
        assert_eq!(
            cbm_gbuf_find_edges_by_type(
                dst,
                c"CALLS".as_ptr(),
                &mut edges,
                &mut count
            ),
            0
        );
        assert_eq!(count, 2);
        assert_eq!((**edges).source_id, folder);
        assert_eq!((**edges).target_id, function);
        assert_eq!(
            str_value((**edges).properties_json),
            str_value(c"{\"ordinal\":1}".as_ptr())
        );
        assert_eq!((**edges.add(1)).source_id, function);
        assert_eq!((**edges.add(1)).target_id, new_fn);
        assert_eq!(
            str_value((**edges.add(1)).properties_json),
            str_value(c"{\"ordinal\":2}".as_ptr())
        );
        cbm_gbuf_free(dst);
    }
}
#[test]
fn gbuf_merge_keeps_collision_fields_on_property_failure() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let properties =
            c"{\"provenance\":\"winning worker definition\"}".as_ptr();
        let shared = AtomicI64::new(1);
        let dst = cbm_gbuf_new_shared_ids(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::from_ref(&shared).cast_mut(),
        );
        let src = cbm_gbuf_new_worker(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::from_ref(&shared).cast_mut(),
        );
        assert!(!dst.is_null());
        assert!(!src.is_null());
        let canonical = cbm_gbuf_upsert_node(
            dst,
            c"Function".as_ptr(),
            c"original".as_ptr(),
            c"pkg.f".as_ptr(),
            c"z.go".as_ptr(),
            1,
            4,
            c"{}".as_ptr(),
        );
        assert!(canonical > 0);
        assert!(
            cbm_gbuf_upsert_node(
                src,
                c"Method".as_ptr(),
                c"winner".as_ptr(),
                c"pkg.f".as_ptr(),
                c"a.go".as_ptr(),
                2,
                8,
                properties
            ) > 0
        );
        fail_string(str_value(properties).len() + 1);
        let rc = cbm_gbuf_merge(dst, src);
        let injected = injected();
        assert!(injected);
        assert_eq!(rc, -1);
        let node = cbm_gbuf_find_by_qn(dst, c"pkg.f".as_ptr());
        assert!(!node.is_null());
        assert_eq!((*node).id, canonical);
        assert_eq!(str_value((*node).label), "Function");
        assert_eq!(str_value((*node).name), "original");
        assert_eq!(str_value((*node).file_path), "z.go");
        assert_eq!((*node).start_line, 1);
        assert_eq!((*node).end_line, 4);
        assert_eq!(str_value((*node).properties_json), "{}");
        cbm_gbuf_free(src);
        cbm_gbuf_free(dst);
    }
}
#[test]
fn gbuf_merge_reports_missing_dense_id_after_registration() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let dst = buffer();
        let src = cbm_gbuf_new_worker(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::null_mut(),
        );
        assert!(!dst.is_null());
        assert!(!src.is_null());
        let id = cbm_gbuf_upsert_node(
            src,
            c"Function".as_ptr(),
            c"f".as_ptr(),
            c"pkg.f".as_ptr(),
            c"f.go".as_ptr(),
            1,
            4,
            c"{}".as_ptr(),
        );
        assert!(id > 0);
        fail_growth(INDEX);
        let rc = cbm_gbuf_merge(dst, src);
        let injected = injected();
        cbm_gbuf_free(src);
        assert!(injected);
        assert_eq!(rc, -1);
        assert!(cbm_gbuf_find_by_id(dst, id).is_null());
        let node = cbm_gbuf_find_by_qn(dst, c"pkg.f".as_ptr());
        assert!(!node.is_null());
        let mut nodes = ptr::null();
        let mut count = 0;
        assert_eq!(
            cbm_gbuf_find_by_label(
                dst,
                c"Function".as_ptr(),
                &mut nodes,
                &mut count
            ),
            0
        );
        assert_eq!(count, 1);
        assert!((*nodes).cast_const() == node);
        assert_eq!(
            cbm_gbuf_find_by_name(dst, c"f".as_ptr(), &mut nodes, &mut count),
            0
        );
        assert_eq!(count, 1);
        assert!((*nodes).cast_const() == node);
        cbm_gbuf_free(dst);
    }
}
#[test]
fn gbuf_merge_reports_node_append_failure() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let dst = buffer();
        let src = cbm_gbuf_new_worker(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::null_mut(),
        );
        assert!(!dst.is_null());
        assert!(!src.is_null());
        assert!(
            cbm_gbuf_upsert_node(
                src,
                c"Function".as_ptr(),
                c"f".as_ptr(),
                c"pkg.f".as_ptr(),
                c"f.go".as_ptr(),
                1,
                4,
                c"{}".as_ptr()
            ) > 0
        );
        fail_growth(ARRAY);
        let rc = cbm_gbuf_merge(dst, src);
        let injected = injected();
        let nodes = cbm_gbuf_node_count(dst);
        cbm_gbuf_free(src);
        cbm_gbuf_free(dst);
        assert!(injected);
        assert_eq!(rc, -1);
        assert_eq!(nodes, 0);
    }
}
#[test]
fn gbuf_merge_reports_edge_append_failure() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let shared = AtomicI64::new(1);
        let dst = cbm_gbuf_new_shared_ids(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::from_ref(&shared).cast_mut(),
        );
        let src = cbm_gbuf_new_worker(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::from_ref(&shared).cast_mut(),
        );
        assert!(!dst.is_null());
        assert!(!src.is_null());
        let from = cbm_gbuf_upsert_node(
            dst,
            c"Function".as_ptr(),
            c"f".as_ptr(),
            c"pkg.f".as_ptr(),
            c"f.go".as_ptr(),
            1,
            4,
            c"{}".as_ptr(),
        );
        let to = cbm_gbuf_upsert_node(
            dst,
            c"Function".as_ptr(),
            c"g".as_ptr(),
            c"pkg.g".as_ptr(),
            c"f.go".as_ptr(),
            6,
            8,
            c"{}".as_ptr(),
        );
        assert!(from > 0);
        assert!(to > 0);
        assert!(
            cbm_gbuf_insert_edge(
                src,
                from,
                to,
                c"CALLS".as_ptr(),
                c"{}".as_ptr()
            ) > 0
        );
        fail_growth(ARRAY);
        let rc = cbm_gbuf_merge(dst, src);
        let injected = injected();
        let edges = cbm_gbuf_edge_count(dst);
        cbm_gbuf_free(src);
        cbm_gbuf_free(dst);
        assert!(injected);
        assert_eq!(rc, -1);
        assert_eq!(edges, 0);
    }
}
#[test]
fn gbuf_merge_populated_src_into_empty_dst() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let dst = buffer();
        let src = buffer();
        let a = cbm_gbuf_upsert_node(
            src,
            c"Function".as_ptr(),
            c"foo".as_ptr(),
            c"pkg.foo".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let b = cbm_gbuf_upsert_node(
            src,
            c"Function".as_ptr(),
            c"bar".as_ptr(),
            c"pkg.bar".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        cbm_gbuf_insert_edge(src, a, b, c"CALLS".as_ptr(), c"{}".as_ptr());
        let rc = cbm_gbuf_merge(dst, src);
        assert_eq!(rc, 0);
        assert_eq!(cbm_gbuf_node_count(dst), 2);
        assert_eq!(cbm_gbuf_edge_count(dst), 1);
        assert!(!cbm_gbuf_find_by_qn(dst, c"pkg.foo".as_ptr()).is_null());
        assert!(!cbm_gbuf_find_by_qn(dst, c"pkg.bar".as_ptr()).is_null());
        cbm_gbuf_free(dst);
        cbm_gbuf_free(src);
    }
}
#[test]
fn gbuf_merge_null_args() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        assert_eq!(cbm_gbuf_merge(ptr::null_mut(), gb), -1);
        assert_eq!(cbm_gbuf_merge(gb, ptr::null_mut()), -1);
        assert_eq!(cbm_gbuf_merge(ptr::null_mut(), ptr::null_mut()), -1);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_shared_ids_unique() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let shared = AtomicI64::new(1);
        let gb1 = cbm_gbuf_new_shared_ids(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::from_ref(&shared).cast_mut(),
        );
        let gb2 = cbm_gbuf_new_shared_ids(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::from_ref(&shared).cast_mut(),
        );
        let id1 = cbm_gbuf_upsert_node(
            gb1,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        let id2 = cbm_gbuf_upsert_node(
            gb2,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        let id3 = cbm_gbuf_upsert_node(
            gb1,
            c"Function".as_ptr(),
            c"c".as_ptr(),
            c"pkg.c".as_ptr(),
            c"f.go".as_ptr(),
            11,
            15,
            c"{}".as_ptr(),
        );
        let id4 = cbm_gbuf_upsert_node(
            gb2,
            c"Function".as_ptr(),
            c"d".as_ptr(),
            c"pkg.d".as_ptr(),
            c"f.go".as_ptr(),
            16,
            20,
            c"{}".as_ptr(),
        );
        assert_ne!(id1, id2);
        assert_ne!(id1, id3);
        assert_ne!(id1, id4);
        assert_ne!(id2, id3);
        assert_ne!(id2, id4);
        assert_ne!(id3, id4);
        assert_eq!(id1, 1);
        assert_eq!(id2, 2);
        assert_eq!(id3, 3);
        assert_eq!(id4, 4);
        cbm_gbuf_free(gb1);
        cbm_gbuf_free(gb2);
    }
}
#[test]
fn gbuf_shared_ids_null_fallback() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = cbm_gbuf_new_shared_ids(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ptr::null_mut(),
        );
        assert!(!gb.is_null());
        let id = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        assert_eq!(id, 1);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_next_id_set_next_id_roundtrip() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        assert_eq!(cbm_gbuf_next_id(gb), 1);
        cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"a".as_ptr(),
            c"pkg.a".as_ptr(),
            c"f.go".as_ptr(),
            1,
            5,
            c"{}".as_ptr(),
        );
        assert_eq!(cbm_gbuf_next_id(gb), 2);
        cbm_gbuf_set_next_id(gb, 100);
        assert_eq!(cbm_gbuf_next_id(gb), 100);
        let id = cbm_gbuf_upsert_node(
            gb,
            c"Function".as_ptr(),
            c"b".as_ptr(),
            c"pkg.b".as_ptr(),
            c"f.go".as_ptr(),
            6,
            10,
            c"{}".as_ptr(),
        );
        assert_eq!(id, 100);
        assert_eq!(cbm_gbuf_next_id(gb), 101);
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_next_id_null_safe() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        assert_eq!(cbm_gbuf_next_id(ptr::null_mut()), 1);
        cbm_gbuf_set_next_id(ptr::null_mut(), 42);
    }
}
#[test]
fn gbuf_graphql_operations_union_exact_properties() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        let first = c"{\"callee\":\"JSON.stringify\",\"operation\":\"First\",\"operation_type\":\"query\",\"field_path\":\"perp.trades\",\"confidence\":0.80,\"operations\":[\"First\"]}".as_ptr();
        cbm_gbuf_insert_edge(gb, 1, 2, c"GRAPHQL_CALLS".as_ptr(), first);
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_type(
            gb,
            c"GRAPHQL_CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 1);
        assert_eq!(str_value((**edges).properties_json), str_value(first));
        cbm_gbuf_insert_edge( gb, 1, 2, c"GRAPHQL_CALLS".as_ptr(), c"{\"callee\":\"JSON.stringify\",\"operation\":\"Second\",\"operation_type\":\"query\",\"field_path\":\"perp.trades\",\"confidence\":0.80,\"operations\":[\"Second\"]}".as_ptr());
        assert_eq!(cbm_gbuf_edge_count(gb), 1);
        assert_eq!(str_value((**edges).properties_json),str_value(c"{\"callee\":\"JSON.stringify\",\"operation_type\":\"query\",\"field_path\":\"perp.trades\",\"confidence\":0.8,\"operation\":\"First\",\"operations\":[\"First\",\"Second\"]}".as_ptr()));
        cbm_gbuf_free(gb);
    }
}
#[test]
fn gbuf_graphql_operations_compare_serialized_bases() {
    // SAFETY: Inputs live through each call. Index rows are borrowed before mutation or free.
    unsafe {
        let gb = buffer();
        cbm_gbuf_insert_edge(
            gb,
            1,
            2,
            c"GRAPHQL_CALLS".as_ptr(),
            c"{\"confidence\":0.80,\"callee\":\"a\",\"operation\":\"A\"}"
                .as_ptr(),
        );
        cbm_gbuf_insert_edge(
            gb,
            1,
            2,
            c"GRAPHQL_CALLS".as_ptr(),
            c"{\"confidence\":0.8,\"callee\":\"z\",\"operation\":\"B\"}"
                .as_ptr(),
        );
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_type(
            gb,
            c"GRAPHQL_CALLS".as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, 1);
        assert_eq!(str_value( (**edges).properties_json),str_value(c"{\"confidence\":0.8,\"callee\":\"z\",\"operation\":\"A\",\"operations\":[\"A\",\"B\"]}".as_ptr()));
        cbm_gbuf_free(gb);
    }
}
struct Graph(*mut Buffer);
impl Drop for Graph {
    fn drop(&mut self) {
        // SAFETY: Graph is the only owner.
        unsafe { cbm_gbuf_free(self.0) }
    }
}
impl Graph {
    fn new() -> Self {
        Self(buffer())
    }
    fn add(
        &self,
        label: &CStr,
        name: &str,
        qn: &str,
        path: &str,
        lines: (i32, i32),
        props: &str,
    ) -> i64 {
        let [name, qn, path, props] =
            [name, qn, path, props].map(|s| CString::new(s).unwrap());
        // SAFETY: The buffer copies or interns these borrowed strings.
        let id = unsafe {
            cbm_gbuf_upsert_node(
                self.0,
                label.as_ptr(),
                name.as_ptr(),
                qn.as_ptr(),
                path.as_ptr(),
                lines.0,
                lines.1,
                props.as_ptr(),
            )
        };
        assert!(id > 0);
        id
    }
    fn node(&self, qn: &str) -> *const Node {
        let key = CString::new(qn).unwrap();
        // SAFETY: Buffer and key remain live through lookup.
        let n = unsafe { cbm_gbuf_find_by_qn(self.0, key.as_ptr()) };
        assert!(!n.is_null());
        n
    }
    fn props(&self, qn: &str) -> String {
        let n = self.node(qn);
        // SAFETY: Read a live buffer row without mutating its properties.
        unsafe { str_value((*n).properties_json).to_owned() }
    }
    fn settle(&self) {
        // SAFETY: The graph is exclusively used by this test.
        unsafe { cbm_gbuf_settle_variants(self.0) }
    }
    fn merge(&self, source: &Self) {
        // SAFETY: Both buffers remain live through the merge.
        assert_eq!(unsafe { cbm_gbuf_merge(self.0, source.0) }, 0);
    }
    fn link(&self, a: i64, b: i64, kind: &CStr, props: &str) -> i64 {
        let p = CString::new(props).unwrap();
        // SAFETY: Both strings remain live through insertion.
        unsafe { cbm_gbuf_insert_edge(self.0, a, b, kind.as_ptr(), p.as_ptr()) }
    }
}
#[test]
fn gbuf_swift_declaration_and_extension_keep_both_markers() {
    let declaration = r#"{"swift_type_path":"Service","swift_extension":null,"base_classes":["Base"],"docstring":"Nominal type"}"#;
    let extension = r#"{"swift_extension":"Service","swift_type_path":null,"base_classes":[]}"#;
    for merge in [false, true] {
        for reverse in [false, true] {
            for extension_first in [false, true] {
                let g = Graph::new();
                let worker = merge.then(Graph::new);
                for i in [false, true] {
                    let ext = i == reverse;
                    let start = if ext == extension_first { 1 } else { 10 };
                    let target =
                        if i { worker.as_ref().unwrap_or(&g) } else { &g };
                    target.add(
                        c"Class",
                        "Service",
                        "test.Types.Service",
                        "Types.swift",
                        (start, start + 2),
                        if ext { extension } else { declaration },
                    );
                }
                if let Some(w) = &worker {
                    g.merge(w);
                }
                let props = g.props("test.Types.Service");
                for field in [
                    r#""swift_type_path":"Service""#,
                    r#""swift_extension":"Service""#,
                    r#""base_classes":["Base"]"#,
                    r#""docstring":"Nominal type""#,
                ] {
                    assert!(props.contains(field));
                }
            }
        }
    }
}
#[test]
fn gbuf_imports_long_local_name_no_collision() {
    let g = Graph::new();
    let a = g.add(
        c"File",
        "consumer.ts",
        "pkg.consumer",
        "consumer.ts",
        (1, 1),
        "{}",
    );
    let b = g.add(c"File", "lib.ts", "pkg.lib", "lib.ts", (1, 1), "{}");
    let [x, y] = ["AAAA", "BBBB"].map(|end| {
        g.link(
            a,
            b,
            c"IMPORTS",
            &format!(r#"{{"local_name":"{}{end}"}}"#, "x".repeat(300)),
        )
    });
    assert!(x > 0 && y > 0);
    assert_ne!(x, y);
    // SAFETY: The graph remains live.
    assert_eq!(unsafe { cbm_gbuf_edge_count(g.0) }, 2);
}
#[test]
fn gbuf_many_nodes() {
    let g = Graph::new();
    for i in 0..1000 {
        g.add(
            c"Function",
            &format!("func_{i}"),
            &format!("pkg.func_{i}"),
            "f.go",
            (i, i + 5),
            "{}",
        );
    }
    // SAFETY: The graph and returned row remain live.
    unsafe {
        assert_eq!(cbm_gbuf_node_count(g.0), 1000);
        assert_eq!(str_value((*g.node("pkg.func_500")).name), "func_500");
    }
}
#[test]
fn gbuf_upsert_100_nodes_stress() {
    let g = Graph::new();
    for i in 0..100 {
        g.add(
            c"Function",
            &format!("f{i}"),
            &format!("pkg.f{i}"),
            "f.go",
            (i, i + 1),
            "{}",
        );
    }
    // SAFETY: The graph remains live.
    assert_eq!(unsafe { cbm_gbuf_node_count(g.0) }, 100);
    for i in 0..100 {
        g.node(&format!("pkg.f{i}"));
    }
}
#[test]
fn gbuf_upsert_long_qn() {
    let g = Graph::new();
    let key = "a".repeat(1200);
    g.add(c"Function", "long", &key, "f.go", (1, 5), "{}");
    // SAFETY: The returned name is borrowed from the live graph.
    assert_eq!(
        unsafe { str_value((*g.node(&key)).qualified_name) }.len(),
        1200
    );
}
#[test]
fn gbuf_merge_definition_beats_same_qn_macro_c1() {
    for reverse in [false, true] {
        let dst = Graph::new();
        let src = Graph::new();
        let (f, m) = if reverse { (&src, &dst) } else { (&dst, &src) };
        f.add(c"Function", "f", "p.a.f", "a.clsp", (10, 20), "{}");
        m.add(c"Macro", "f", "p.a.f", "a.clsp", (30, 31), "{}");
        dst.merge(&src);
        // SAFETY: Borrow the destination row after merging.
        unsafe {
            let n = &*dst.node("p.a.f");
            assert_eq!(str_value(n.label), "Function");
            assert_eq!(n.start_line, 10);
        }
    }
}
#[test]
fn gbuf_graphql_schema_route_beats_client_placeholder() {
    const PROPS: &str = r#"{"source":"graphql_schema","schema_type":"String","deprecated":true,"deprecation_reason":"gone"}"#;
    let key = "__graphql__Query.ping";
    let add = |g: &Graph, schema: bool| {
        let (file, line, props) = if schema {
            ("graph/schema.graphqls", 2, PROPS)
        } else {
            ("", 0, r#"{"source":"graphql"}"#)
        };
        g.add(c"Route", "Query.ping", key, file, (line, line), props)
    };
    for merge in [false, true] {
        for reverse in [false, true] {
            let g = Graph::new();
            let worker = merge.then(Graph::new);
            let first = add(&g, reverse);
            let second = add(worker.as_ref().unwrap_or(&g), !reverse);
            if let Some(w) = worker {
                g.merge(&w);
            } else {
                assert_eq!(first, second);
            }
            // SAFETY: The graph owns the winning row and its fields.
            unsafe {
                let node = &*g.node(key);
                assert_eq!(str_value(node.file_path), "graph/schema.graphqls");
                assert_eq!(node.start_line, 2);
            }
            assert_eq!(g.props(key), PROPS);
        }
    }
}
#[test]
fn gbuf_variants_cross_label_order_independent() {
    let defs = [
        (c"Method", "pkg/log/logger.go", 227, 232),
        (c"Function", "pkg/log/global.go", 83, 85),
        (c"Method", "pkg/log/fields_test.go", 76, 78),
        (c"Method", "pkg/log/fields_test.go", 85, 87),
    ];
    let mut first = None;
    for perm in [
        [0, 1, 2, 3],
        [1, 0, 2, 3],
        [0, 2, 1, 3],
        [3, 2, 1, 0],
        [1, 3, 0, 2],
        [2, 0, 3, 1],
        [3, 1, 2, 0],
        [0, 3, 1, 2],
    ] {
        let g = Graph::new();
        for i in perm {
            let (label, file, a, b) = defs[i];
            g.add(label, "Error", "p.pkg.log.Error", file, (a, b), "{}");
        }
        g.settle();
        let props = g.props("p.pkg.log.Error");
        assert!(props.contains(r#"{"file_path":"pkg/log/logger.go","start_line":227,"end_line":232}"#));
        assert!(props.contains(
            r#"{"file_path":"pkg/log/global.go","start_line":83,"end_line":85}"#
        ));
        assert_eq!(&props, first.get_or_insert_with(|| props.clone()));
    }
}
#[test]
fn gbuf_variants_keep_every_span() {
    let [a, b] = [false, true].map(|reverse| {
        let g = Graph::new();
        for i in 0..100 {
            let k = if reverse { 99 - i } else { i };
            g.add(
                c"Method",
                "String",
                "p.pb.String",
                &format!("pb/m{k:03}.pb.go"),
                (10, 12),
                "{}",
            );
        }
        g.settle();
        let props = g.props("p.pb.String");
        assert_eq!(props.matches("\"file_path\"").count(), 100);
        props
    });
    assert_eq!(a, b);
}
#[test]
fn gbuf_variants_travel_through_worker_merge() {
    for reverse in [false, true] {
        let g = Graph::new();
        let a = Graph::new();
        let b = Graph::new();
        for (w, label, file, start, end) in [
            (&a, c"Method", "a.go", 10, 12),
            (&a, c"Method", "b.go", 5, 6),
            (&b, c"Method", "c.go", 1, 2),
            (&b, c"Function", "d.go", 3, 4),
        ] {
            w.add(label, "X", "p.X", file, (start, end), "{}");
        }
        for w in if reverse { [&b, &a] } else { [&a, &b] } {
            g.merge(w);
        }
        drop((a, b));
        g.settle();
        assert_eq!(
            g.props("p.X"),
            r#"{"variants":[{"file_path":"a.go","start_line":10,"end_line":12},{"file_path":"b.go","start_line":5,"end_line":6},{"file_path":"c.go","start_line":1,"end_line":2},{"file_path":"d.go","start_line":3,"end_line":4}]}"#
        );
    }
}
/// A type shares its name with a folder, and the files in that folder give
/// their modules the same name. The type is kept wherever each file goes.
#[test]
fn gbuf_variants_of_a_folder_do_not_depend_on_the_workers() {
    let cases = [c"Folder", c"Project"].into_iter().flat_map(|container| {
        [(false, false), (false, true), (true, false), (true, true)]
            .map(|(reverse, shared)| (container, reverse, shared))
    });
    for (container, reverse, shared) in cases {
        let g = Graph::new();
        let name = "p.tx.config";
        g.add(container, "config", name, "tx/config", (0, 0), "{}");
        let workers = [Graph::new(), Graph::new()];
        let mut defs = [
            (c"Struct", "tx/tx.go", 3, 4),
            (c"Module", "tx/config/setup.go", 1, 9),
        ];
        if reverse {
            defs.reverse();
        }
        for (i, (label, file, start, end)) in defs.into_iter().enumerate() {
            workers[if shared { 0 } else { i }].add(
                label,
                "config",
                name,
                file,
                (start, end),
                "{}",
            );
        }
        for worker in &workers {
            g.merge(worker);
        }
        g.settle();
        assert_eq!(
            g.props(name),
            r#"{"variants":[{"file_path":"tx/tx.go","start_line":3,"end_line":4}]}"#,
            "{container:?}, reverse {reverse}, shared {shared}"
        );
    }
}
#[test]
fn gbuf_variants_written_once_at_export() {
    let [a, b] = [false, true].map(|worker| {
        let g = Graph::new();
        let own = worker.then(Graph::new);
        let w = own.as_ref().unwrap_or(&g);
        for (file, lines) in [("a.go", (10, 12)), ("b.go", (5, 6))] {
            w.add(c"Method", "X", "p.X", file, lines, r#"{"k":1}"#);
        }
        if let Some(w) = own {
            g.merge(&w);
        }
        let props = g.props("p.X");
        let updated = CString::new(format!(
            "{},\"importance\":0.000000}}",
            props.strip_suffix('}').unwrap()
        ))
        .unwrap();
        // SAFETY: This test holds exclusive access to the live graph row.
        assert_eq!(
            unsafe {
                cbm_gbuf_node_set_properties_json(
                    g.node("p.X").cast_mut(),
                    updated.as_ptr(),
                )
            },
            0
        );
        g.settle();
        g.props("p.X")
    });
    assert_eq!(a, b);
    assert!(a.contains(r#""importance":0.000000,"variants":["#));
}
fn payload_failure(worker: bool, replace: bool) {
    let counter = AtomicI64::new(1);
    let ids = ptr::from_ref(&counter).cast_mut();
    // SAFETY: The counter outlives both graphs and lookup rows are inspected before drop.
    unsafe {
        let dst = Graph(cbm_gbuf_new_shared_ids(
            c"test".as_ptr(),
            c"/tmp".as_ptr(),
            ids,
        ));
        let src =
            Graph(cbm_gbuf_new_worker(c"test".as_ptr(), c"/tmp".as_ptr(), ids));
        assert!(!dst.0.is_null() && !src.0.is_null());
        let a = dst.add(c"Function", "f", "pkg.f", "f.go", (1, 4), "{}");
        let b = dst.add(c"Function", "g", "pkg.g", "f.go", (6, 8), "{}");
        let payload = r#"{"edge_payload":42}"#;
        let kind = if worker { c"USAGE" } else { c"CALLS" };
        if replace {
            assert!(dst.link(a, b, kind, "{}") > 0);
        }
        if worker {
            fail_string(payload.len() + 1);
        }
        let edge = src.link(a, b, kind, payload);
        assert!(edge > 0);
        if worker {
            assert!(injected());
        } else {
            fail_string(payload.len() + 1);
        }
        let rc = cbm_gbuf_merge(dst.0, src.0);
        if !worker {
            assert!(injected());
        }
        assert_eq!(rc, if worker { 0 } else { -1 });
        let mut edges = ptr::null();
        let mut count = 0;
        cbm_gbuf_find_edges_by_source_type(
            dst.0,
            a,
            kind.as_ptr(),
            &mut edges,
            &mut count,
        );
        assert_eq!(count, i32::from(worker || replace));
        assert_eq!(cbm_gbuf_edge_count(dst.0), count);
        if count > 0 {
            assert_eq!(str_value((**edges).properties_json), "{}");
        }
    }
}
#[test]
fn gbuf_merge_reports_edge_payload_failure() {
    payload_failure(false, false);
    payload_failure(false, true);
}
#[test]
fn gbuf_merge_keeps_worker_edge_after_payload_failure() {
    payload_failure(true, false);
}
unsafe extern "C" {
    fn cbm_mem_class_live_bytes(class: i32) -> usize;
    fn cbm_gbuf_dump_to_sqlite_staged(
        graph: *mut c_void,
        path: *const c_char,
    ) -> i32;
    fn cbm_log_get_level() -> i32;
    fn cbm_log_get_format() -> i32;
    fn cbm_log_set_level(level: i32);
    fn cbm_log_set_format(format: i32);
    fn cbm_log_set_sink(sink: Option<unsafe extern "C" fn(*const c_char)>);
}
fn live(class: i32) -> usize {
    // SAFETY: Only graph index and string class indices are supplied.
    unsafe { cbm_mem_class_live_bytes(class) }
}
#[test]
fn gbuf_dump_failure_logs_reason() {
    crate::store_fixture::isolated_store_test(|| {
        use std::sync::Mutex;
        static LOG: Mutex<String> = Mutex::new(String::new());
        unsafe extern "C" fn capture(line: *const c_char) {
            // SAFETY: The logger lends a terminated line through this call.
            let line = unsafe { CStr::from_ptr(line) };
            LOG.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_str(&line.to_string_lossy());
        }
        let dir = crate::settings::test_dir::TestDir::new("dump-failure");
        let dest =
            CString::new(dir.path().as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: The graph copies static keys. The callback has static storage and is reset after the dump.
        unsafe {
            let g = Graph(cbm_gbuf_new(c"test".as_ptr(), c"/tmp/repo".as_ptr()));
            assert!(!g.0.is_null());
            g.add(c"Function", "main", "pkg.main", "main.go", (1, 10), "{}");
            let level = cbm_log_get_level();
            let format = cbm_log_get_format();
            cbm_log_set_level(0);
            cbm_log_set_format(0);
            cbm_log_set_sink(Some(capture));
            let rc = cbm_gbuf_dump_to_sqlite_staged(g.0.cast(), dest.as_ptr());
            cbm_log_set_sink(None);
            cbm_log_set_level(level);
            cbm_log_set_format(format);
            assert_ne!(rc, 0);
        }
        let logs = LOG.lock().unwrap();
        assert!(
            logs.contains("gbuf.dump_failed") && logs.contains("errno="),
            "{logs}"
        );
        assert!(!logs.contains("errno=0 ") && !logs.contains("msg=gbuf.dump "));
    });
}
#[test]
fn gbuf_worker_buffer_keeps_no_by_id_array() {
    crate::store_fixture::isolated_store_test(|| {
        let ids = AtomicI64::new(1 << 21);
        let before = live(INDEX);
        // SAFETY: The worker borrows ids until it drops. The main graph owns the merged row.
        unsafe {
            let w = Graph(cbm_gbuf_new_worker(
                c"p".as_ptr(),
                c"/r".as_ptr(),
                ptr::from_ref(&ids).cast_mut(),
            ));
            assert!(!w.0.is_null());
            let id = w.add(c"Function", "f", "p.f", "a.c", (1, 2), "{}");
            assert!(id >= 1 << 21);
            assert!(live(INDEX).saturating_sub(before) < 1 << 20);
            assert!(cbm_gbuf_find_by_id(w.0, id).is_null());
            w.node("p.f");
            let main = Graph(cbm_gbuf_new(c"p".as_ptr(), c"/r".as_ptr()));
            assert!(!main.0.is_null());
            main.merge(&w);
            assert!(!cbm_gbuf_find_by_id(main.0, id).is_null());
        }
    });
}
#[test]
fn gbuf_delete_all_edges_releases_index_charge() {
    crate::store_fixture::isolated_store_test(|| {
        let before = live(INDEX);
        let g = Graph::new();
        for i in 0..3584 {
            g.link(1, i + 2, c"CALLS", "{}");
        }
        let mut rows = ptr::null();
        let mut n = 0;
        // SAFETY: Copy the index before handing a mutable list of its edges to delete.
        unsafe {
            cbm_gbuf_find_edges_by_type(
                g.0,
                c"CALLS".as_ptr(),
                &mut rows,
                &mut n,
            );
            assert_eq!(n, 3584);
            let mut remove =
                std::slice::from_raw_parts(rows, n as usize).to_vec();
            assert_eq!(cbm_gbuf_delete_edges(g.0, remove.as_mut_ptr(), n), 0);
            assert_eq!(cbm_gbuf_edge_count(g.0), 0);
        }
        drop(g);
        assert_eq!(live(INDEX), before);
    });
}
#[test]
fn gbuf_variant_index_released_at_settlement() {
    crate::store_fixture::isolated_store_test(|| {
        let before = live(INDEX);
        let g = Graph::new();
        g.add(c"Function", "f", "p.f", "a.c", (1, 2), "{}");
        let single = live(INDEX);
        g.add(c"Function", "f", "p.f", "b.c", (3, 4), "{}");
        let pending = live(INDEX);
        g.settle();
        assert_eq!(live(INDEX), single);
        drop(g);
        assert_eq!(live(INDEX), before);
        assert!(
            pending - single
                > 4 * (size_of::<*const c_char>() + 2 * size_of::<i32>())
        );
    });
}
fn graphql(g: &Graph) -> String {
    let mut rows = ptr::null();
    let mut n = 0;
    // SAFETY: Copy the only edge payload before the graph changes.
    unsafe {
        cbm_gbuf_find_edges_by_type(
            g.0,
            c"GRAPHQL_CALLS".as_ptr(),
            &mut rows,
            &mut n,
        );
        assert_eq!(n, 1);
        str_value((**rows).properties_json).to_owned()
    }
}
#[test]
fn gbuf_graphql_operations_union_unbounded_and_order_free() {
    let [a,b]=[false,true].map(|reverse|{
let g=Graph::new();let src=g.add(c"Function","load","pkg.load","a.ts",(1,2),"{}");let tgt=g.add(c"Route","Query.perp.trades","__graphql__Query.perp.trades","",(0,0),"{}");
for k in 0..70{let i=if reverse{69-k}else{k};
g.link(src,tgt,c"GRAPHQL_CALLS",&format!(r#"{{"callee":"fetch","operation":"Op{i:02}","operation_type":"query","field_path":"perp.trades","confidence":0.80,"operations":["Op{i:02}"]}}"#));}
graphql(&g)
});
    assert_eq!(a, b);
    for pattern in [
        r#""operation":"Op00""#,
        r#""Op00","Op01""#,
        r#""Op68","Op69"]"#,
    ] {
        assert!(a.contains(pattern));
    }
}
#[test]
fn gbuf_graphql_operations_union_keeps_every_name() {
    crate::store_fixture::isolated_store_test(|| {
        let usage = || (live(INDEX), live(STRING));
        let before = usage();
        let mut first = (0, 0);
        let g = Graph::new();
        let src = g.add(c"Function", "gen", "pkg.gen", "a.ts", (1, 2), "{}");
        let tgt = g.add(
            c"Route",
            "Query.viewer",
            "__graphql__Query.viewer",
            "",
            (0, 0),
            "{}",
        );
        for i in 0..3000 {
            let props = format!(
                r#"{{"callee":"gql","operation":"Q{i:04}","operation_type":"query","field_path":"viewer","confidence":0.80,"operations":["Q{i:04}"]}}"#
            );
            g.link(src, tgt, c"GRAPHQL_CALLS", &props);
            if i == 0 {
                first = usage();
            }
            if i % 500 == 0 {
                g.link(src, tgt, c"GRAPHQL_CALLS", &props);
            }
        }
        let props = graphql(&g);
        let doc: serde_json::Value = serde_json::from_str(&props).unwrap();
        let ops = doc["operations"].as_array().unwrap();
        assert_eq!(ops.len(), 3000);
        for (i, op) in ops.iter().enumerate() {
            assert_eq!(op, &format!("Q{i:04}"));
        }
        let current = usage();
        drop(g);
        assert_eq!(usage(), before);
        assert_eq!(current.0, first.0);
        assert!(
            current.1
                > first.1
                    + props.len()
                    + 1
                    + 3000 * (size_of::<*const c_char>() + 5)
        );
    });
}
