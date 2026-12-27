use super::*;
use crate::{store_fixture::*, store_rows::Node};
use std::ffi::{CStr, CString};
unsafe extern "C" {
    fn cbm_store_delete_nodes_by_project(s: Store, p: Text) -> i32;
}

fn nodes<const N: usize>(s: &TestStore, p: &CStr, start: u8) -> [i64; N] {
    let project = p.to_str().unwrap();
    let root = CString::new(format!("/tmp/{project}")).unwrap();
    // SAFETY: Both strings remain live for the call.
    assert_eq!(
        unsafe { cbm_store_upsert_project(s.0, p.as_ptr(), root.as_ptr()) },
        0
    );
    std::array::from_fn(|i| {
        let letter = char::from(start + i as u8);
        let name = CString::new(letter.to_string()).unwrap();
        let qn = CString::new(format!("{project}.{letter}")).unwrap();
        let node = Node {
            project: p.as_ptr(),
            label: c"Function".as_ptr(),
            name: name.as_ptr(),
            qualified_name: qn.as_ptr(),
            ..Default::default()
        };
        // SAFETY: The node borrows local strings through upsert.
        let id = unsafe { cbm_store_upsert_node(s.0, &node) };
        assert!(id > 0);
        id
    })
}

fn fixture<const N: usize>() -> (TestStore, [i64; N]) {
    let s = TestStore::memory();
    let ids = nodes(&s, c"test", b'A');
    (s, ids)
}

fn insert(
    s: &TestStore,
    p: &CStr,
    source: i64,
    target: i64,
    kind: &CStr,
    props: Option<&CStr>,
) -> i64 {
    let e = Edge {
        id: 0,
        project: p.as_ptr(),
        source,
        target,
        kind: kind.as_ptr(),
        props: props.map_or(ptr::null(), CStr::as_ptr),
    };
    // SAFETY: All row fields remain live during insertion.
    let id = unsafe { cbm_store_insert_edge(s.0, &e) };
    assert!(id > 0);
    id
}

fn add(s: &TestStore, from: i64, to: i64, kind: &CStr) {
    insert(s, c"test", from, to, kind, None);
}

fn count(s: &TestStore, p: &CStr) -> i32 {
    // SAFETY: Both inputs are borrowed through the count.
    unsafe { cbm_store_count_edges(s.0, p.as_ptr()) }
}
fn typed(s: &TestStore, kind: &CStr) -> i32 {
    // SAFETY: Both inputs are borrowed through the count.
    unsafe {
        cbm_store_count_edges_by_type(s.0, c"test".as_ptr(), kind.as_ptr())
    }
}

enum Filter<'a> {
    Source(i64),
    Target(i64),
    SourceType(i64, &'a CStr),
    TargetType(i64, &'a CStr),
    Type(&'a CStr),
}
use Filter::*;

struct Found {
    source: i64,
    target: i64,
    kind: String,
    props: String,
}

fn find(s: &TestStore, filter: Filter<'_>) -> Vec<Found> {
    let mut rows = null_mut();
    let mut n = 0;
    // SAFETY: Each lookup writes the same pair of outputs. Copy strings before freeing the array.
    unsafe {
        let rc = match filter {
            Source(id) => {
                cbm_store_find_edges_by_source(s.0, id, &mut rows, &mut n)
            }
            Target(id) => {
                cbm_store_find_edges_by_target(s.0, id, &mut rows, &mut n)
            }
            SourceType(id, k) => cbm_store_find_edges_by_source_type(
                s.0,
                id,
                k.as_ptr(),
                &mut rows,
                &mut n,
            ),
            TargetType(id, k) => cbm_store_find_edges_by_target_type(
                s.0,
                id,
                k.as_ptr(),
                &mut rows,
                &mut n,
            ),
            Type(k) => cbm_store_find_edges_by_type(
                s.0,
                c"test".as_ptr(),
                k.as_ptr(),
                &mut rows,
                &mut n,
            ),
        };
        assert_eq!(rc, 0);
        assert!(n >= 0 && (n == 0 || !rows.is_null()));
        let result = (0..n as usize)
            .map(|i| {
                let e = &*rows.add(i);
                assert!(!e.kind.is_null() && !e.props.is_null());
                Found {
                    source: e.source,
                    target: e.target,
                    kind: CStr::from_ptr(e.kind).to_str().unwrap().into(),
                    props: CStr::from_ptr(e.props).to_str().unwrap().into(),
                }
            })
            .collect();
        cbm_store_free_edges(rows, n);
        result
    }
}

#[test]
fn store_edge_insert_find() {
    let (s, [a, b]) = fixture();
    add(&s, a, b, c"CALLS");
    let found = find(&s, Source(a));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, "CALLS");
    assert_eq!((found[0].source, found[0].target), (a, b));
    assert_eq!(find(&s, Target(b)).len(), 1);
    assert_eq!(count(&s, c"test"), 1);
}
#[test]
fn store_edge_dedup() {
    let (s, [a, b]) = fixture();
    add(&s, a, b, c"CALLS");
    add(&s, a, b, c"CALLS");
    assert_eq!(count(&s, c"test"), 1);
}
#[test]
fn store_imports_edge_local_name_coexist() {
    let (s, [a, b]) = fixture();
    let put = |kind, props| insert(&s, c"test", a, b, kind, Some(props));
    let first = put(c"IMPORTS", cr#"{"local_name":"A"}"#);
    let second = put(c"IMPORTS", cr#"{"local_name":"B"}"#);
    assert_ne!(first, second);
    assert_eq!(put(c"IMPORTS", cr#"{"local_name":"A"}"#), first);
    let rows = find(&s, Type(c"IMPORTS"));
    assert_eq!(rows.len(), 2);
    for field in [r#""local_name":"A""#, r#""local_name":"B""#] {
        assert!(rows.iter().any(|r| r.props.contains(field)));
    }
    assert_eq!(put(c"CALLS", c"{}"), put(c"CALLS", cr#"{"weight":5}"#));
}

#[test]
fn store_edge_find_by_source_type() {
    let (s, [a, b, c]) = fixture();
    add(&s, a, b, c"CALLS");
    add(&s, a, c, c"IMPORTS");
    let rows = find(&s, SourceType(a, c"CALLS"));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "CALLS");
}
#[test]
fn store_edge_find_by_target_type() {
    let (s, [a, b, c]) = fixture();
    add(&s, a, c, c"CALLS");
    add(&s, b, c, c"IMPORTS");
    assert_eq!(find(&s, TargetType(c, c"CALLS")).len(), 1);
}
fn mixed() -> TestStore {
    let (s, [a, b, c]) = fixture();
    add(&s, a, b, c"CALLS");
    add(&s, b, c, c"CALLS");
    add(&s, a, c, c"IMPORTS");
    s
}
#[test]
fn store_edge_find_by_type() {
    assert_eq!(find(&mixed(), Type(c"CALLS")).len(), 2);
}
#[test]
fn store_edge_count_by_type() {
    let s = mixed();
    assert_eq!(typed(&s, c"CALLS"), 2);
    assert_eq!(typed(&s, c"IMPORTS"), 1);
    assert_eq!(typed(&s, c"NONEXISTENT"), 0);
}
fn delete_calls(s: &TestStore) {
    // SAFETY: The store is open and both filters are static.
    assert_eq!(
        unsafe {
            cbm_store_delete_edges_by_type(
                s.0,
                c"test".as_ptr(),
                c"CALLS".as_ptr(),
            )
        },
        0
    );
}
#[test]
fn store_edge_delete_by_type() {
    let (s, [a, b, c]) = fixture();
    add(&s, a, b, c"CALLS");
    add(&s, a, c, c"IMPORTS");
    delete_calls(&s);
    assert_eq!(count(&s, c"test"), 1);
}

fn properties(kind: &CStr, json: Option<&CStr>) -> String {
    let (s, [a, b]) = fixture();
    insert(&s, c"test", a, b, kind, json);
    let mut rows = find(&s, Source(a));
    assert_eq!(rows.len(), 1);
    rows.remove(0).props
}
#[test]
fn store_edge_properties_json() {
    let props = properties(
        c"HTTP_CALLS",
        Some(cr#"{"url_path":"/api/orders/create","confidence":0.8}"#),
    );
    assert!(props.contains("url_path") && props.contains("/api/orders/create"));
}
#[test]
fn store_edge_null_properties() {
    assert_eq!(properties(c"CALLS", None), "{}");
}
#[test]
fn store_edge_cascade_on_node_delete() {
    let (s, [a, b, c]) = fixture();
    add(&s, a, b, c"CALLS");
    add(&s, a, c, c"CALLS");
    // SAFETY: The store is open and the project key is static.
    assert_eq!(
        unsafe { cbm_store_delete_nodes_by_project(s.0, c"test".as_ptr()) },
        0
    );
    assert_eq!(count(&s, c"test"), 0);
}
#[test]
fn store_edge_find_source_nonexistent() {
    assert!(find(&fixture::<0>().0, Source(999999)).is_empty());
}
#[test]
fn store_edge_find_target_nonexistent() {
    assert!(find(&fixture::<0>().0, Target(999999)).is_empty());
}
#[test]
fn store_edge_find_type_nonexistent() {
    let (s, [a, b]) = fixture();
    add(&s, a, b, c"CALLS");
    assert!(find(&s, Type(c"DOES_NOT_EXIST")).is_empty());
}
#[test]
fn store_edge_count_empty_project() {
    let s = TestStore::memory();
    nodes::<0>(&s, c"empty", b'A');
    assert_eq!(count(&s, c"empty"), 0);
}
#[test]
fn store_edge_count_by_type_missing() {
    let (s, [a, b]) = fixture();
    add(&s, a, b, c"CALLS");
    assert_eq!(typed(&s, c"NEVER_EXISTS"), 0);
}
#[test]
fn store_edge_delete_by_type_preserves_others() {
    let (s, [a, b, c]) = fixture();
    add(&s, a, b, c"CALLS");
    add(&s, a, c, c"IMPORTS");
    add(&s, b, c, c"HTTP_CALLS");
    assert_eq!(count(&s, c"test"), 3);
    delete_calls(&s);
    assert_eq!(count(&s, c"test"), 2);
    assert_eq!(typed(&s, c"IMPORTS"), 1);
    assert_eq!(typed(&s, c"HTTP_CALLS"), 1);
    assert_eq!(typed(&s, c"CALLS"), 0);
}
#[test]
fn store_edge_delete_by_project_preserves_others() {
    let s = TestStore::memory();
    let [a, b] = nodes(&s, c"alpha", b'A');
    let [c, d] = nodes(&s, c"beta", b'C');
    insert(&s, c"alpha", a, b, c"CALLS", None);
    insert(&s, c"beta", c, d, c"CALLS", None);
    assert_eq!(count(&s, c"alpha"), 1);
    assert_eq!(count(&s, c"beta"), 1);
    // SAFETY: The store is open and the project key is static.
    assert_eq!(
        unsafe { cbm_store_delete_edges_by_project(s.0, c"alpha".as_ptr()) },
        0
    );
    assert_eq!(count(&s, c"alpha"), 0);
    assert_eq!(count(&s, c"beta"), 1);
}
#[test]
fn store_edge_properties_special_chars() {
    let props=properties(c"HTTP_CALLS",Some(cr#"{"desc":"line1\nline2","path":"/api/v1/users?q=foo&bar=baz","emoji":"\u2603"}"#));
    assert!(props.contains(r"line1\nline2") && props.contains("/api/v1/users"));
}
#[test]
fn store_edge_long_type_string() {
    let (s, [a, b]) = fixture();
    let kind = CString::new("X".repeat(200)).unwrap();
    add(&s, a, b, &kind);
    let rows = find(&s, Source(a));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, kind.to_str().unwrap());
}
#[test]
fn store_edge_find_source_type_nonexistent() {
    let (s, [a, b]) = fixture();
    add(&s, a, b, c"CALLS");
    assert!(find(&s, SourceType(a, c"NOPE")).is_empty());
}
