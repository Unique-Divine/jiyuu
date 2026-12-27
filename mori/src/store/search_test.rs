use super::*;
use crate::{
    settings::test_dir::TestDir,
    store_api as api,
    store_fixture::*,
    store_impact::{cbm_hop_to_risk, risk_label},
    store_rows::Edge,
};
use std::ptr::{null, null_mut};

unsafe extern "C" {
    fn cbm_qn_to_package(qn: Text) -> Text;
    fn cbm_qn_to_top_package(qn: Text) -> Text;
    fn cbm_is_test_file_path(path: Text) -> bool;
    fn cbm_store_insert_edge(s: Handle, e: *const Edge) -> i64;
}
#[test]
fn store_regex_anchored_prefix() {
    let check = |p: Option<&CStr>, n: i32, want: &str| {
        let mut out = [0; 64];
        // SAFETY: All sizes fit out, and the function accepts an absent pattern.
        let len = unsafe {
            cbm_regex_anchored_prefix(
                p.map_or(null(), CStr::as_ptr),
                out.as_mut_ptr(),
                n,
            )
        };
        assert_eq!(len as usize, want.len(), "{p:?}");
        assert_eq!(&out[..want.len()], want.as_bytes());
    };
    for (p, want) in [
        (c"^schedule$", "schedule"),
        (c"^kmalloc", "kmalloc"),
        (c"^get_", "get_"),
        (c"^o'neil", "o'neil"),
        (c"^foo.bar", "foo"),
        (c"^foo[0-9]", "foo"),
        (c"^foo(bar)?", "foo"),
        (c"^foo$", "foo"),
        (c"^abc*", "ab"),
        (c"^abc?", "ab"),
        (c"^abc+?", "ab"),
        (c"^abc{0,1}", "ab"),
        (cr"^abc\.d", "ab"),
        (c"^abü", "ab"),
    ] {
        check(Some(p), 64, want);
    }
    for p in [
        c"^a*",
        c"schedule",
        c".*schedule",
        c"^foo|bar",
        c"^(foo|bar)x",
        c"^(foo)",
        c"^[Ff]oo",
        c"^.foo",
        cr"^\x",
        c"^über",
        c"(?i)^foo",
    ] {
        check(Some(p), 64, "");
    }
    check(None, 64, "");
    check(Some(c"^abcdef"), 4, "abc");
    check(Some(c"^abc*"), 4, "ab");
}
#[test]
fn store_hop_to_risk() {
    for (hop, label) in [
        (1, c"CRITICAL"),
        (2, c"HIGH"),
        (3, c"MEDIUM"),
        (4, c"LOW"),
        (5, c"LOW"),
        (10, c"LOW"),
    ] {
        assert_eq!(risk_label(cbm_hop_to_risk(hop)), label);
    }
}
#[test]
fn store_hop_to_risk_all_levels() {
    for (hop, expected) in
        [(0, 3), (1, 0), (2, 1), (3, 2), (4, 3), (100, 3), (-1, 3)]
    {
        assert_eq!(cbm_hop_to_risk(hop), expected, "hop {hop}");
    }
}
#[test]
fn store_risk_label_all_levels() {
    assert_eq!(
        [0, 1, 2, 3, 99].map(risk_label),
        [c"CRITICAL", c"HIGH", c"MEDIUM", c"LOW", c"LOW"]
    );
}
fn like(pattern: &CStr, expected: &CStr) {
    // SAFETY: The pattern stays live and the returned allocation is freed after comparison.
    unsafe {
        let out = cbm_glob_to_like(pattern.as_ptr());
        assert!(!out.is_null());
        assert_eq!(CStr::from_ptr(out), expected);
        libc::free(out.cast());
    }
}
#[test]
fn store_glob_to_like() {
    for (p, want) in [
        (c"**/*.py", c"%%.py"),
        (c"**/dir/**", c"%dir%"),
        (c"*.go", c"%.go"),
        (c"src/**", c"src%"),
        (c"**/test_*.py", c"%test_%.py"),
        (c"file?.txt", c"file_.txt"),
        (c"exact.go", c"exact.go"),
        (c"**/custom-pip-package/**", c"%custom-pip-package%"),
    ] {
        like(p, want);
    }
    // SAFETY: Null is an accepted missing input.
    assert!(unsafe { cbm_glob_to_like(null()) }.is_null());
}
fn check_hints(p: Option<&CStr>, max: i32, want: &[&CStr]) {
    let mut out = [null(); 16];
    assert!((0..=16).contains(&max));
    // SAFETY: The output has max slots. Each returned hint belongs to the caller.
    unsafe {
        let n = cbm_extract_like_hints(
            p.map_or(null(), CStr::as_ptr),
            out.as_mut_ptr(),
            max,
        );
        assert_eq!(n as usize, want.len());
        for (p, expected) in out.into_iter().zip(want) {
            assert!(!p.is_null());
            assert_eq!(CStr::from_ptr(p), *expected);
            libc::free(p.cast_mut().cast());
        }
    }
}
#[test]
fn store_extract_like_hints() {
    check_hints(Some(c".*handler.*"), 16, &[c"handler"]);
    check_hints(Some(c".*Order.*Handler.*"), 16, &[c"Order", c"Handler"]);
    check_hints(Some(c"handler"), 16, &[c"handler"]);
    check_hints(Some(c"^handleRequest$"), 16, &[c"handleRequest"]);
    for p in [
        c".*",
        c".*ab.*",
        c".*foo|.*bar",
        c".*Order.*|.*Handler.*",
        cr"\.",
    ] {
        check_hints(Some(p), 16, &[]);
    }
    check_hints(Some(c".*abc.*"), 16, &[c"abc"]);
    check_hints(Some(c".*test_.*helper.*"), 16, &[c"test_", c"helper"]);
    check_hints(None, 16, &[]);
}
#[test]
fn store_extract_like_hints_null_out() {
    // SAFETY: A null output is rejected before any writes.
    assert_eq!(
        unsafe {
            cbm_extract_like_hints(c".*handler.*".as_ptr(), null_mut(), 16)
        },
        0
    );
}
#[test]
fn store_is_test_file_various() {
    // SAFETY: Paths are static or absent.
    unsafe {
        for p in [
            c"test_handler.py",
            c"handler_test.go",
            c"handler.test.ts",
            c"src/__tests__/handler.js",
            c"tests/unit/handler.py",
        ] {
            assert!(cbm_is_test_file_path(p.as_ptr()));
        }
        for p in [
            c"handler.spec.ts",
            c"handler.go",
            c"main.py",
            c"service.ts",
            c"",
        ] {
            assert!(!cbm_is_test_file_path(p.as_ptr()));
        }
        assert!(!cbm_is_test_file_path(null()));
    }
}
#[test]
fn store_glob_to_like_empty() {
    like(c"", c"");
}
#[test]
fn store_glob_to_like_only_star() {
    like(c"*", c"%");
}
#[test]
fn store_glob_to_like_consecutive_doublestar() {
    like(c"**/**", c"%%");
}
#[test]
fn store_glob_to_like_dot_and_brackets() {
    like(c"src/[abc]/*.ts", c"src/[abc]/%.ts");
}
#[test]
fn store_glob_to_like_question_marks() {
    like(c"f???.txt", c"f___.txt");
}
#[test]
fn store_extract_like_hints_zero_max() {
    check_hints(Some(c".*handler.*"), 0, &[]);
}
#[test]
fn store_extract_like_hints_alternation_complex() {
    check_hints(Some(c"(foo|bar)baz"), 16, &[]);
}
#[test]
fn store_extract_like_hints_short_segments() {
    check_hints(Some(c".*ab.*cd.*"), 16, &[]);
}
#[test]
fn store_extract_like_hints_complex_multi_segment() {
    check_hints(Some(c".*Foo.*Bar.*"), 16, &[c"Foo", c"Bar"]);
}
#[test]
fn store_extract_like_hints_max_out_limit() {
    check_hints(Some(c".*aaa.*bbb.*ccc.*ddd.*"), 2, &[c"aaa", c"bbb"]);
}
#[test]
fn store_extract_like_hints_escaped_chars() {
    check_hints(Some(c"\\.handler"), 16, &[c".handler"]);
}
#[test]
fn store_qn_to_package_single_segment() {
    // SAFETY: The static key or null produces a borrowed package name.
    let name = unsafe { cbm_qn_to_package(c"nodots".as_ptr()) };
    assert!(!name.is_null());
    // SAFETY: No further lookup has replaced the returned name.
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"");
}
#[test]
fn store_qn_to_package_two_segments() {
    // SAFETY: The static key or null produces a borrowed package name.
    let name = unsafe { cbm_qn_to_package(c"proj.name".as_ptr()) };
    assert!(!name.is_null());
    // SAFETY: No further lookup has replaced the returned name.
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"name");
}
#[test]
fn store_qn_to_package_many_segments() {
    // SAFETY: The static key or null produces a borrowed package name.
    let name = unsafe { cbm_qn_to_package(c"myproj.dir.pkg.Func".as_ptr()) };
    assert!(!name.is_null());
    // SAFETY: No further lookup has replaced the returned name.
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"pkg");
}
#[test]
fn store_qn_to_package_null() {
    // SAFETY: The static key or null produces a borrowed package name.
    let name = unsafe { cbm_qn_to_package(null()) };
    assert!(!name.is_null());
    // SAFETY: No further lookup has replaced the returned name.
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"");
}
#[test]
fn store_qn_to_package_empty() {
    // SAFETY: The static key or null produces a borrowed package name.
    let name = unsafe { cbm_qn_to_package(c"".as_ptr()) };
    assert!(!name.is_null());
    // SAFETY: No further lookup has replaced the returned name.
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"");
}
#[test]
fn store_qn_to_top_package_single_segment() {
    // SAFETY: The static key or null produces a borrowed package name.
    let name = unsafe { cbm_qn_to_top_package(c"nodots".as_ptr()) };
    assert!(!name.is_null());
    // SAFETY: No further lookup has replaced the returned name.
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"");
}
#[test]
fn store_qn_to_top_package_two_segments() {
    // SAFETY: The static key or null produces a borrowed package name.
    let name = unsafe { cbm_qn_to_top_package(c"proj.dir".as_ptr()) };
    assert!(!name.is_null());
    // SAFETY: No further lookup has replaced the returned name.
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"dir");
}
#[test]
fn store_qn_to_top_package_many_segments() {
    // SAFETY: The static key or null produces a borrowed package name.
    let name = unsafe { cbm_qn_to_top_package(c"proj.dir.sub.Func".as_ptr()) };
    assert!(!name.is_null());
    // SAFETY: No further lookup has replaced the returned name.
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"dir");
}
#[test]
fn store_qn_to_top_package_null() {
    // SAFETY: The static key or null produces a borrowed package name.
    let name = unsafe { cbm_qn_to_top_package(null()) };
    assert!(!name.is_null());
    // SAFETY: No further lookup has replaced the returned name.
    assert_eq!(unsafe { CStr::from_ptr(name) }, c"");
}
const PROJECT: Text = c"test".as_ptr();
fn project() -> TestStore {
    let s = TestStore::memory();
    // SAFETY: Static strings and a live handle.
    assert_eq!(
        unsafe { cbm_store_upsert_project(s.0, PROJECT, c"/tmp/test".as_ptr()) },
        0
    );
    s
}
fn node(
    s: &TestStore,
    label: &CStr,
    name: &str,
    qn: &str,
    path: Option<&CStr>,
) -> i64 {
    let name = CString::new(name).unwrap();
    let qn = CString::new(qn).unwrap();
    let n = Node {
        project: PROJECT,
        label: label.as_ptr(),
        name: name.as_ptr(),
        qualified_name: qn.as_ptr(),
        file_path: path.map_or(null(), CStr::as_ptr),
        ..Default::default()
    };
    // SAFETY: All fields remain live through insertion.
    let id = unsafe { cbm_store_upsert_node(s.0, &n) };
    assert!(id > 0);
    id
}
fn simple(s: &TestStore, label: &CStr, name: &str) -> i64 {
    node(s, label, name, &format!("test.{name}"), None)
}
fn edge(s: &TestStore, source: i64, target: i64, kind: &CStr) {
    let e = Edge {
        id: 0,
        project: PROJECT,
        source,
        target,
        kind: kind.as_ptr(),
        props: null(),
    };
    // SAFETY: All fields live through insertion.
    assert!(unsafe { cbm_store_insert_edge(s.0, &e) } > 0);
}
fn orders() -> TestStore {
    let s = project();
    let a = node(
        &s,
        c"Function",
        "SubmitOrder",
        "test.main.SubmitOrder",
        Some(c"main.go"),
    );
    let b = node(
        &s,
        c"Function",
        "ProcessOrder",
        "test.service.ProcessOrder",
        Some(c"service.go"),
    );
    node(
        &s,
        c"Class",
        "OrderService",
        "test.service.OrderService",
        Some(c"service.go"),
    );
    edge(&s, a, b, c"CALLS");
    s
}
fn params() -> Params {
    // SAFETY: All fields are pointers, booleans or integers. Zero means no filter except degrees.
    Params {
        project: PROJECT,
        min: -1,
        max: -1,
        ..unsafe { std::mem::zeroed() }
    }
}
#[derive(Debug, PartialEq)]
struct Results {
    total: i32,
    rows: Vec<(String, String, i64, i32, i32)>,
}
impl Results {
    fn degree(&self, name: &str) -> (i32, i32) {
        let r = self.rows.iter().find(|r| r.0 == name).unwrap();
        (r.3, r.4)
    }
    fn single(&self, name: &str) {
        assert_eq!(self.rows.len(), 1);
        assert_eq!(self.rows[0].0, name);
    }
}
fn search_rows(s: &TestStore, p: Params) -> Results {
    let mut out = Output::default();
    // SAFETY: Callers keep the filters live. Copy the result strings before freeing the output.
    unsafe {
        assert_eq!(cbm_store_search(s.0, &p, &mut out), 0);
        assert!(out.count >= 0);
        assert!(out.count == 0 || !out.rows.is_null());
        let rows = (0..out.count)
            .map(|i| {
                let r = &*out.rows.add(i as usize);
                let text = |p: Text| {
                    assert!(!p.is_null());
                    CStr::from_ptr(p).to_str().unwrap().to_owned()
                };
                (
                    text(r.node.name),
                    text(r.node.label),
                    r.node.id,
                    r.inbound,
                    r.outbound,
                )
            })
            .collect();
        let total = out.total;
        cbm_store_search_free(&mut out);
        Results { total, rows }
    }
}
#[test]
fn store_search_by_label() {
    let r = search_rows(
        &orders(),
        Params {
            label: c"Function".as_ptr(),
            ..params()
        },
    );
    assert_eq!((r.rows.len(), r.total), (2, 2));
}
#[test]
fn store_search_by_name_pattern() {
    search_rows(
        &orders(),
        Params {
            name: c".*Submit.*".as_ptr(),
            ..params()
        },
    )
    .single("SubmitOrder");
}
#[test]
fn store_search_empty_label_ignored() {
    let s = orders();
    search_rows(
        &s,
        Params {
            label: c"".as_ptr(),
            name: c".*Submit.*".as_ptr(),
            ..params()
        },
    )
    .single("SubmitOrder");
    search_rows(
        &s,
        Params {
            label: c"Class".as_ptr(),
            name: c".*Order.*".as_ptr(),
            ..params()
        },
    )
    .single("OrderService");
    search_rows(
        &s,
        Params {
            label: c"".as_ptr(),
            qn: c".*SubmitOrder".as_ptr(),
            ..params()
        },
    )
    .single("SubmitOrder");
}
#[test]
fn store_search_by_file_pattern() {
    assert_eq!(
        search_rows(
            &orders(),
            Params {
                file: c"service*".as_ptr(),
                ..params()
            }
        )
        .rows
        .len(),
        2
    );
}
#[test]
fn store_search_file_pattern_substring_issue200() {
    let s = project();
    node(
        &s,
        c"Function",
        "evaluate",
        "test.offer.evaluate",
        Some(c"src/offer-server/decision.js"),
    );
    search_rows(
        &s,
        Params {
            file: c"offer-server".as_ptr(),
            ..params()
        },
    )
    .single("evaluate");
}
#[test]
fn store_search_pagination() {
    let s = orders();
    for (offset, count) in [(0, 1), (1, 1), (100, 0)] {
        let r = search_rows(
            &s,
            Params {
                limit: 1,
                offset,
                ..params()
            },
        );
        assert_eq!((r.rows.len(), r.total), (count, 3));
    }
}
#[test]
fn store_search_degree_filter() {
    let s = orders();
    for (min, max, count) in [(1, -1, 2), (-1, 0, 0)] {
        assert_eq!(
            search_rows(
                &s,
                Params {
                    label: c"Function".as_ptr(),
                    min,
                    max,
                    ..params()
                }
            )
            .rows
            .len(),
            count
        );
    }
}
fn calls_degree(s: &TestStore, id: i64) -> (i32, i32) {
    let (mut a, mut b) = (-1, -1);
    // SAFETY: The store is live and both counts are writable.
    unsafe {
        crate::store_edges_ffi::cbm_store_node_degree(s.0, id, &mut a, &mut b)
    };
    (a, b)
}
fn classes(s: &TestStore, min: i32) -> Results {
    search_rows(
        s,
        Params {
            label: c"Class".as_ptr(),
            min,
            ..params()
        },
    )
}
#[test]
fn store_search_degree_counts_inherits() {
    let s = project();
    let p = simple(&s, c"Class", "AbstractAttachmentDto");
    for name in ["AttachmentDtoA", "AttachmentDtoB", "AttachmentDtoC"] {
        edge(&s, simple(&s, c"Class", name), p, c"INHERITS");
    }
    assert_eq!(calls_degree(&s, p), (0, 0));
    assert_eq!(classes(&s, -1).degree("AbstractAttachmentDto"), (3, 0));
}
#[test]
fn store_search_degree_calls_plus_inherits_no_double_count() {
    let s = project();
    let c = simple(&s, c"Class", "AttachmentDto");
    let p = simple(&s, c"Class", "BaseAttachmentDto");
    let f = simple(&s, c"Function", "normalizeAttachment");
    edge(&s, c, f, c"CALLS");
    edge(&s, c, p, c"INHERITS");
    assert_eq!(calls_degree(&s, c), (0, 1));
    assert_eq!(classes(&s, -1).degree("AttachmentDto"), (0, 2));
}
#[test]
fn store_search_min_degree_includes_inherits_only() {
    let s = project();
    let c = simple(&s, c"Class", "InheritanceOnlyChild");
    let p = simple(&s, c"Class", "InheritanceOnlyParent");
    edge(&s, c, p, c"INHERITS");
    classes(&s, 1).degree("InheritanceOnlyParent");
}
#[test]
fn store_search_isolated_node_zero_degree() {
    let s = project();
    let id = simple(&s, c"Class", "LonelyClass");
    assert_eq!(calls_degree(&s, id), (0, 0));
    assert_eq!(classes(&s, -1).degree("LonelyClass"), (0, 0));
}
#[test]
fn store_search_all() {
    let r = search_rows(&orders(), params());
    assert_eq!((r.rows.len(), r.total), (3, 3));
}
#[test]
fn store_search_exclude_labels() {
    let s = project();
    for (i, (label, name)) in [
        (c"Function", "node_Function"),
        (c"Route", "node_Route"),
        (c"Method", "node_Method"),
        (c"Route", "node_Route2"),
    ]
    .into_iter()
    .enumerate()
    {
        node(
            &s,
            label,
            name,
            &format!("test.{}.node_{i}", label.to_str().unwrap()),
            Some(c"test.go"),
        );
    }
    let total = search_rows(
        &s,
        Params {
            limit: 100,
            ..params()
        },
    )
    .total;
    assert_eq!(total, 4);
    let excluded = [c"Route".as_ptr(), null()];
    let r = search_rows(
        &s,
        Params {
            limit: 100,
            excluded: excluded.as_ptr(),
            ..params()
        },
    );
    assert!(r.total < total && r.rows.iter().all(|r| r.1 != "Route"));
}
#[test]
fn store_search_case_insensitive() {
    let s = project();
    simple(&s, c"Function", "HandleRequest");
    for (sensitive, count) in [(false, 1), (true, 0)] {
        assert_eq!(
            search_rows(
                &s,
                Params {
                    name: c".*handlerequest.*".as_ptr(),
                    sensitive,
                    ..params()
                }
            )
            .rows
            .len(),
            count
        );
    }
}
unsafe extern "C" {
    fn cbm_store_begin(s: Handle) -> i32;
    fn cbm_store_commit(s: Handle) -> i32;
    fn cbm_store_rollback(s: Handle) -> i32;
    fn cbm_store_begin_bulk(s: Handle) -> i32;
    fn cbm_store_end_bulk(s: Handle) -> i32;
    fn cbm_store_drop_indexes(s: Handle) -> i32;
    fn cbm_store_create_indexes(s: Handle) -> i32;
    fn cbm_store_dump_to_file(s: Handle, dest: Text) -> i32;
}
fn transaction(end: unsafe extern "C" fn(Handle) -> i32, want: i32) {
    let s = project();
    // SAFETY: All calls use the same live store.
    unsafe {
        assert_eq!(cbm_store_begin(s.0), 0);
        simple(&s, c"Function", "TxTest");
        assert_eq!(end(s.0), 0);
        assert_eq!(api::count_nodes(s.0, PROJECT), want);
    }
}
#[test]
fn store_transaction_commit() {
    transaction(cbm_store_commit, 1)
}
#[test]
fn store_transaction_rollback() {
    transaction(cbm_store_rollback, 0)
}
#[test]
fn store_bulk_write_mode() {
    let s = project();
    // SAFETY: Store remains open throughout the bulk transaction.
    unsafe {
        assert_eq!(cbm_store_begin_bulk(s.0), 0);
        assert_eq!(cbm_store_drop_indexes(s.0), 0);
        for i in 0..50 {
            simple(&s, c"Function", &format!("f{i}"));
        }
        assert_eq!(cbm_store_create_indexes(s.0), 0);
        assert_eq!(cbm_store_end_bulk(s.0), 0);
        assert_eq!(api::count_nodes(s.0, PROJECT), 50);
    }
}
#[test]
fn store_schema_info() {
    let s = orders();
    let mut schema = crate::store_schema_ffi::Schema::default();
    // SAFETY: Output is initialized, inspected and freed once.
    unsafe {
        assert_eq!(api::get_schema(s.0, PROJECT, &mut schema), 0);
        assert!(schema.labels.len >= 2 && schema.types.len >= 1);
        api::schema_free(&mut schema);
    }
}
#[test]
fn store_schema_counts_ties_in_name_order() {
    let s = project();
    // SAFETY: Static project strings.
    assert_eq!(
        unsafe {
            cbm_store_upsert_project(
                s.0,
                c"other".as_ptr(),
                c"/tmp/other".as_ptr(),
            )
        },
        0
    );
    let mut ids = vec![];
    for (i, label) in [
        c"gamma", c"Delta", c"alpha", c"Zeta", c"Beta", c"Delta", c"Zeta",
        c"Alpha", c"gamma", c"Delta",
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("test.n{i}");
        ids.push(node(&s, label, &name, &name, None));
        let other = CString::new(format!("other.n{i}")).unwrap();
        let n = Node {
            project: c"other".as_ptr(),
            label: c"Alpha".as_ptr(),
            name: other.as_ptr(),
            qualified_name: other.as_ptr(),
            ..Default::default()
        };
        // SAFETY: All strings live through insertion.
        assert!(unsafe { cbm_store_upsert_node(s.0, &n) } > 0);
    }
    for (i, kind) in [
        c"USAGE", c"DEFINES", c"CALLS", c"IMPORTS", c"CALLS", c"DEFINES",
        c"USAGE", c"DEFINES",
    ]
    .into_iter()
    .enumerate()
    {
        edge(&s, ids[i], ids[i + 1], kind);
    }
    let mut schema = crate::store_schema_ffi::Schema::default();
    // SAFETY: Lists of the returned lengths and their names remain live until schema_free.
    unsafe {
        assert_eq!(
            api::get_schema_counts_scoped(s.0, PROJECT, null(), &mut schema),
            0
        );
        let check = |list: &crate::store_schema_ffi::List<
            crate::store_schema_ffi::Entry,
        >,
                     want: &[(&CStr, i32)]| {
            assert_eq!(list.len as usize, want.len());
            for (i, expected) in want.iter().enumerate() {
                let entry = &*list.items.add(i);
                assert!(!entry.name.is_null());
                assert_eq!((CStr::from_ptr(entry.name), entry.count), *expected);
            }
        };
        check(
            &schema.labels,
            &[
                (c"Delta", 3),
                (c"Zeta", 2),
                (c"gamma", 2),
                (c"Alpha", 1),
                (c"Beta", 1),
                (c"alpha", 1),
            ],
        );
        check(
            &schema.types,
            &[
                (c"DEFINES", 3),
                (c"CALLS", 2),
                (c"USAGE", 2),
                (c"IMPORTS", 1),
            ],
        );
        api::schema_free(&mut schema);
    }
}
#[test]
fn store_dump_to_file() {
    let dir = TestDir::new("dump");
    let path = dir.path().join("test.db");
    let dest = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    let s = project();
    let n = Node {
        project: PROJECT,
        label: c"Function".as_ptr(),
        name: c"Hello".as_ptr(),
        qualified_name: c"test.main.Hello".as_ptr(),
        file_path: c"main.go".as_ptr(),
        start_line: 1,
        end_line: 5,
        properties: cr#"{"sig":"func Hello()"}"#.as_ptr(),
        ..Default::default()
    };
    // SAFETY: Static node fields and a live path. The returned node owns its fields.
    unsafe {
        assert!(cbm_store_upsert_node(s.0, &n) > 0);
        assert_eq!(cbm_store_dump_to_file(s.0, dest.as_ptr()), 0);
        drop(s);
        let disk = TestStore::open(&path);
        let mut found = Node::default();
        assert_eq!(
            api::find_node_by_qn(disk.0, PROJECT, n.qualified_name, &mut found),
            0
        );
        assert!(!found.name.is_null());
        assert_eq!(CStr::from_ptr(found.name), c"Hello");
        cbm_node_free_fields(&mut found);
    }
}
use crate::{
    store_bfs_ffi::Traversal,
    store_rows::{EdgeInfo, Hop},
};
#[repr(C)]
struct Summary {
    counts: [i32; 4],
    total: i32,
    cross_service: bool,
}
unsafe extern "C" {
    fn cbm_build_impact_summary(
        h: *const Hop,
        n: i32,
        e: *const EdgeInfo,
        m: i32,
    ) -> Summary;
    fn cbm_deduplicate_hops(
        h: *const Hop,
        n: i32,
        out: *mut *mut Hop,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_bfs_trail(
        s: Handle,
        root: i64,
        direction: Text,
        types: *const Text,
        n: i32,
        depth: i32,
        limit: i32,
        out: *mut Traversal,
    ) -> i32;
    fn cbm_log_set_sink(sink: Option<unsafe extern "C" fn(Text)>);
}
fn summary(hops: &[Hop], kind: &CStr) -> Summary {
    let e = EdgeInfo {
        from_name: c"A".as_ptr(),
        to_name: c"B".as_ptr(),
        kind: kind.as_ptr(),
        ..Default::default()
    };
    // SAFETY: Both inputs have the supplied lengths.
    unsafe { cbm_build_impact_summary(hops.as_ptr(), hops.len() as i32, &e, 1) }
}
fn hop(id: i64, name: Text, hop: i32) -> Hop {
    Hop {
        node: Node {
            id,
            name,
            ..Default::default()
        },
        hop,
    }
}
#[test]
fn store_build_impact_summary() {
    let h = [1, 1, 2, 3, 4]
        .into_iter()
        .enumerate()
        .map(|(i, n)| hop(i as i64 + 1, null(), n))
        .collect::<Vec<_>>();
    let s = summary(&h, c"CALLS");
    assert_eq!(
        (s.counts, s.total, s.cross_service),
        ([2, 1, 1, 1], 5, false)
    );
}
#[test]
fn store_cross_service_detection() {
    for kind in [c"HTTP_CALLS", c"ASYNC_CALLS"] {
        assert!(summary(&[hop(1, null(), 1)], kind).cross_service);
    }
}
#[test]
fn store_impact_summary_empty() {
    // SAFETY: No elements are read for zero lengths.
    let s = unsafe { cbm_build_impact_summary(null(), 0, null(), 0) };
    assert_eq!((s.counts, s.total, s.cross_service), ([0; 4], 0, false));
}
fn unique(hops: &[Hop]) -> Vec<Hop> {
    let mut out = null_mut();
    let mut count = 0;
    // SAFETY: Copy the shallow rows then release only the result array.
    unsafe {
        assert_eq!(
            cbm_deduplicate_hops(
                hops.as_ptr(),
                hops.len() as i32,
                &mut out,
                &mut count
            ),
            0
        );
        assert!(count > 0 && !out.is_null());
        let rows = std::slice::from_raw_parts(out, count as usize).to_vec();
        libc::free(out.cast());
        rows
    }
}
#[test]
fn store_deduplicate_hops() {
    let a = c"A".as_ptr();
    let rows = unique(&[
        hop(1, a, 2),
        hop(1, a, 3),
        hop(2, c"B".as_ptr(), 1),
        hop(3, c"C".as_ptr(), 3),
    ]);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows.iter().find(|h| h.node.id == 1).unwrap().hop, 2);
}
struct Walk(Traversal);
impl Drop for Walk {
    fn drop(&mut self) {
        // SAFETY: This wrapper alone owns the traversal.
        unsafe { api::traverse_free(&mut self.0) }
    }
}
impl Walk {
    fn hops(&self) -> &[Hop] {
        assert!(self.0.n > 0 && !self.0.visited.is_null());
        // SAFETY: Successful traversal publishes n rows until drop.
        unsafe { std::slice::from_raw_parts(self.0.visited, self.0.n as usize) }
    }
    fn summary(&self, rows: &[Hop]) -> Summary {
        // SAFETY: The traversal owns the edge array and the caller lends the hop slice.
        unsafe {
            cbm_build_impact_summary(
                rows.as_ptr(),
                rows.len() as i32,
                self.0.edges,
                self.0.m,
            )
        }
    }
}
fn bfs(
    s: &TestStore,
    root: i64,
    direction: &CStr,
    kinds: &[&CStr],
    depth: i32,
    limit: i32,
    trail: bool,
) -> Walk {
    let types = kinds.iter().map(|t| t.as_ptr()).collect::<Vec<_>>();
    let mut out = Walk(Traversal::default());
    let run = if trail { cbm_store_bfs_trail } else { api::bfs };
    // SAFETY: All inputs remain live and out owns the resulting arrays.
    assert_eq!(
        unsafe {
            run(
                s.0,
                root,
                direction.as_ptr(),
                types.as_ptr(),
                types.len() as i32,
                depth,
                limit,
                &mut out.0,
            )
        },
        0
    );
    out
}
fn chain() -> (TestStore, i64) {
    let s = project();
    let ids = ["A", "B", "C", "D"].map(|n| simple(&s, c"Function", n));
    for pair in ids.windows(2) {
        edge(&s, pair[0], pair[1], c"CALLS");
    }
    (s, ids[0])
}
#[test]
fn store_bfs_outbound() {
    let (s, a) = chain();
    let w = bfs(&s, a, c"outbound", &[c"CALLS"], 3, 100, false);
    assert!(!w.0.root.name.is_null());
    // SAFETY: The traversal owns the root name.
    assert_eq!(unsafe { CStr::from_ptr(w.0.root.name) }, c"A");
    assert!(w.0.n >= 3);
    assert_eq!(bfs(&s, a, c"outbound", &[c"CALLS"], 1, 100, false).0.n, 1);
}
#[test]
fn store_bfs_inbound() {
    let s = project();
    let [a, b, c] = ["A", "B", "C"].map(|n| simple(&s, c"Function", n));
    for from in [a, b] {
        edge(&s, from, c, c"CALLS");
    }
    assert_eq!(bfs(&s, c, c"inbound", &[c"CALLS"], 3, 100, false).0.n, 2);
}
fn http() -> Walk {
    let s = project();
    let [a, b] = ["A", "B"].map(|n| simple(&s, c"Function", n));
    edge(&s, a, b, c"HTTP_CALLS");
    bfs(
        &s,
        a,
        c"outbound",
        &[c"CALLS", c"HTTP_CALLS"],
        1,
        200,
        false,
    )
}
#[test]
fn store_bfs_cross_service() {
    let w = http();
    // SAFETY: The traversal owns names and edge types until drop.
    unsafe {
        assert!(w.hops().iter().any(|h| CStr::from_ptr(h.node.name) == c"B"));
        assert!(
            (0..w.0.m)
                .any(|i| CStr::from_ptr((*w.0.edges.add(i as usize)).kind)
                    == c"HTTP_CALLS")
        );
    }
}
#[test]
fn store_bfs_cross_service_summary() {
    let w = http();
    assert!(w.summary(w.hops()).cross_service);
}
#[test]
fn store_bfs_depth_chain() {
    let (s, a) = chain();
    let w = bfs(&s, a, c"outbound", &[c"CALLS"], 3, 100, false);
    assert_eq!(w.0.n, 3);
    for (name, depth) in [(c"B", 1), (c"C", 2), (c"D", 3)] {
        // SAFETY: Traversal owns the node names.
        assert!(
            w.hops()
                .iter()
                .any(|h| unsafe { CStr::from_ptr(h.node.name) } == name
                    && h.hop == depth)
        );
    }
}
#[test]
fn store_bfs_with_risk_labels() {
    let (s, a) = chain();
    let w = bfs(&s, a, c"outbound", &[c"CALLS"], 3, 200, false);
    let rows = unique(w.hops());
    assert_eq!(rows.len(), 3);
    for (name, label) in
        [(c"B", c"CRITICAL"), (c"C", c"HIGH"), (c"D", c"MEDIUM")]
    {
        // SAFETY: The copied rows borrow names from the live traversal.
        let h = rows
            .iter()
            .find(|h| unsafe { CStr::from_ptr(h.node.name) } == name)
            .unwrap();
        assert_eq!(risk_label(cbm_hop_to_risk(h.hop)), label);
    }
    let summary = w.summary(&rows);
    assert_eq!((summary.counts, summary.total), ([1, 1, 1, 0], 3));
}
fn leaves(s: &TestStore, root: i64, prefix: &str, n: i32) {
    for i in 0..n {
        let name = format!("{prefix}{i}");
        edge(s, root, node(s, c"Function", &name, &name, None), c"CALLS");
    }
}
#[test]
fn store_bfs_reachability_is_not_trail_capped() {
    let s = project();
    let root = simple(&s, c"Function", "Root");
    leaves(&s, root, "Leaf", 4200);
    assert_eq!(
        bfs(&s, root, c"outbound", &[c"CALLS"], 1, 5000, false).0.n,
        4200
    );
}
#[test]
fn store_bfs_trail_preserves_deeper_match_under_hub_budget() {
    let s = project();
    let [root, branch, target] =
        ["root", "branch", "target"].map(|n| simple(&s, c"Function", n));
    edge(&s, root, branch, c"CALLS");
    edge(&s, branch, target, c"CALLS");
    leaves(&s, root, "leaf-", 4100);
    let w = bfs(&s, root, c"outbound", &[c"CALLS"], 2, 5000, true);
    assert!(w.0.truncated);
    assert!(w.hops().iter().any(|h| h.node.id == target));
}
#[test]
fn store_bfs_trail_warns_when_path_rows_are_truncated() {
    crate::store_fixture::isolated_store_test(|| {
        static LOG: Mutex<String> = Mutex::new(String::new());
        unsafe extern "C" fn capture(line: Text) {
            // SAFETY: The logger lends a terminated line during the callback.
            let line = unsafe { CStr::from_ptr(line) };
            LOG.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_str(&line.to_string_lossy());
        }
        let s = project();
        let ids: [i64; 18] = std::array::from_fn(|i| {
            let name = format!("node-{i}");
            node(&s, c"Function", &name, &name, Some(c"graph.c"))
        });
        for (i, &a) in ids.iter().enumerate() {
            for &b in &ids[i + 1..] {
                edge(&s, a, b, c"CALLS");
            }
        }
        // SAFETY: Callback uses static state throughout the traversal.
        unsafe {
            cbm_log_set_sink(Some(capture));
        }
        let w = bfs(&s, ids[0], c"outbound", &[c"CALLS"], 10, 5000, true);
        // SAFETY: Clear the process-wide callback.
        unsafe {
            cbm_log_set_sink(None);
        }
        assert!(w.0.truncated);
        let log = LOG.lock().unwrap();
        assert!(
            log.contains("cypher.trail_truncated")
                && log.contains("result=partial"),
            "{log}"
        );
    });
}
#[test]
fn store_find_nodes_rejects_null_store_without_ub() {
    use crate::store_nodes_ffi::cbm_store_find_nodes_by_label;
    type Find = unsafe extern "C" fn(
        Handle,
        Text,
        Text,
        *mut *mut Node,
        *mut i32,
    ) -> i32;
    for (find, key) in [
        (api::find_nodes_by_name as Find, c"name"),
        (cbm_store_find_nodes_by_label, c"Function"),
        (api::find_nodes_by_file, c"file.c"),
    ] {
        let mut nodes = ptr::without_provenance_mut(1);
        let mut count = -1;
        // SAFETY: A missing handle is an error. Both writable outputs must be reset without reading the sentinel.
        assert_eq!(
            unsafe {
                find(
                    null_mut(),
                    c"project".as_ptr(),
                    key.as_ptr(),
                    &mut nodes,
                    &mut count,
                )
            },
            -1
        );
        assert!(nodes.is_null());
        assert_eq!(count, 0);
    }
}
unsafe extern "C" {
    fn cbm_store_fts_rebuild(s: Handle, p: Text, after: i64) -> i32;
}
fn init_p(s: &TestStore) {
    // SAFETY: Both names are static.
    assert_eq!(
        unsafe {
            cbm_store_upsert_project(s.0, c"p".as_ptr(), c"/tmp/p".as_ptr())
        },
        0
    );
}
fn add_p(
    s: &TestStore,
    label: &CStr,
    name: &CStr,
    qn: &CStr,
    file: Option<&CStr>,
    props: Option<&CStr>,
) {
    let n = Node {
        project: c"p".as_ptr(),
        label: label.as_ptr(),
        name: name.as_ptr(),
        qualified_name: qn.as_ptr(),
        file_path: file.map_or(null(), CStr::as_ptr),
        properties: props.map_or(null(), CStr::as_ptr),
        ..Default::default()
    };
    // SAFETY: Every field is borrowed through insertion.
    assert!(unsafe { cbm_store_upsert_node(s.0, &n) } > 0);
}
fn prose(s: &TestStore) {
    init_p(s);
    add_p(s,c"Section",c"Installation",c"p.README.Installation",Some(c"README.md"),Some(cr#"{"docstring":"provisions an ephemeral workstation runner via getUserById"}"#));
    add_p(
        s,
        c"Function",
        c"plainFunction",
        c"p.main.plainFunction",
        Some(c"main.c"),
        None,
    );
}
fn watermark(s: &TestStore) -> i64 {
    s.sql(|db| {
        db.query_row("SELECT COALESCE(MAX(id),0) FROM nodes", [], |row| {
            row.get(0)
        })
        .unwrap()
    })
}
fn rebuild(s: &TestStore, after: i64, cases: &[(&str, i32)]) {
    let p = if after == 0 { null() } else { c"p".as_ptr() };
    // SAFETY: The project is static or null for a full rebuild.
    assert_eq!(unsafe { cbm_store_fts_rebuild(s.0, p, after) }, 0);
    s.sql(|db| {
        for &(query, expected) in cases {
            let count: i32 = db
                .query_row(
                    "SELECT COUNT(*) FROM nodes_fts WHERE nodes_fts MATCH ?1",
                    [query],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(count, expected, "{query}");
        }
    });
}
#[test]
fn store_fts_rebuild_indexes_docstring_as_body_issue518() {
    let s = TestStore::memory();
    prose(&s);
    rebuild(
        &s,
        0,
        &[
            ("body:ephemeral", 1),
            ("body:workstation", 1),
            ("name:ephemeral", 0),
            ("body:plainFunction", 0),
            ("name:plainFunction", 1),
            ("body:getUserById", 1),
            ("body:User", 0),
            ("name:plain", 1),
        ],
    );
}
#[test]
fn store_fts_rebuild_survives_malformed_properties_json() {
    let s = TestStore::memory();
    prose(&s);
    add_p(
        &s,
        c"Function",
        c"brokenProps",
        c"p.main.brokenProps",
        Some(c"main.c"),
        Some(cr#"{"docstring":"unterminated"#),
    );
    rebuild(&s, 0, &[("name:brokenProps", 1), ("body:ephemeral", 1)]);
}
#[test]
fn store_fts_rebuild_tolerates_legacy_four_column_table() {
    let dir = TestDir::new("fts");
    let path = dir.path().join("legacy.db");
    rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE VIRTUAL TABLE nodes_fts USING fts5(  name, qualified_name, label, file_path,  content='', tokenize='unicode61 remove_diacritics 2');").unwrap();
    let s = TestStore::open(&path);
    prose(&s);
    rebuild(
        &s,
        0,
        &[
            ("name:plainFunction", 1),
            ("qualified_name:Installation", 1),
            ("ephemeral", 0),
        ],
    );
    s.sql(|db|{
let mut stmt=db.prepare("SELECT rowid, bm25(nodes_fts, 1.0, 1.0, 1.0, 1.0, 0.3) AS r FROM nodes_fts WHERE nodes_fts MATCH ?1 ORDER BY r LIMIT 10").unwrap();
let mut rows=stmt.query(["plainFunction"]).unwrap();assert!(rows.next().unwrap().is_some());assert!(rows.next().unwrap().is_none());
});
}
#[test]
fn store_fts_rebuild_incremental_adds_only_nodes_above_watermark() {
    let s = TestStore::memory();
    prose(&s);
    rebuild(&s, 0, &[]);
    let mark = watermark(&s);
    add_p(
        &s,
        c"Section",
        c"Upgrading",
        c"p.README.Upgrading",
        Some(c"README.md"),
        Some(cr#"{"docstring":"migrates the retention ledger"}"#),
    );
    rebuild(
        &s,
        mark,
        &[
            ("body:retention", 1),
            ("body:ephemeral", 1),
            ("name:plainFunction", 1),
        ],
    );
}
#[test]
fn store_fts_macro_qn_fence_adds_no_token_c1() {
    let s = TestStore::memory();
    init_p(&s);
    add_p(
        &s,
        c"Macro",
        c"LIMIT",
        c"p.cfg.LIMIT#macro",
        Some(c"cfg.h"),
        None,
    );
    add_p(
        &s,
        c"Function",
        c"expandMacro",
        c"p.cfg.expandMacro",
        Some(c"cfg.c"),
        None,
    );
    add_p(
        &s,
        c"Function",
        c"odd",
        c"p.cfg.odd#macro",
        Some(c"cfg.c"),
        None,
    );
    rebuild(
        &s,
        0,
        &[
            ("qualified_name:LIMIT", 1),
            ("label:Macro", 1),
            ("qualified_name:macro", 1),
            ("name:Macro", 1),
        ],
    );
    let mark = watermark(&s);
    add_p(
        &s,
        c"Macro",
        c"DEPTH",
        c"p.cfg.DEPTH#macro",
        Some(c"cfg.h"),
        None,
    );
    rebuild(
        &s,
        mark,
        &[
            ("qualified_name:DEPTH", 1),
            ("label:Macro", 2),
            ("qualified_name:macro", 1),
        ],
    );
}
#[test]
fn store_search_anchored_invalid_regex_keeps_error() {
    let s = TestStore::memory();
    init_p(&s);
    add_p(&s, c"Function", c"zabc", c"p.zabc", None, None);
    let p = Params {
        project: c"p".as_ptr(),
        name: c"^abc(".as_ptr(),
        ..params()
    };
    let mut out = Output::default();
    // SAFETY: Filters are static and out is writable even for a rejected regex.
    unsafe {
        assert_eq!(cbm_store_search(s.0, &p, &mut out), -1);
        cbm_store_search_free(&mut out);
    }
}
#[test]
fn store_search_anchored_name_matches_plain_scan() {
    use std::cell::Cell;
    unsafe extern "C" fn trace(
        kind: u32,
        ctx: Handle,
        _stmt: Handle,
        sql: Handle,
    ) -> i32 {
        // SAFETY: For a statement event SQLite supplies SQL text. The counter lives longer than the store.
        unsafe {
            if kind == ffi::SQLITE_TRACE_STMT
                && !sql.is_null()
                && CStr::from_ptr(sql.cast())
                    .to_string_lossy()
                    .contains("n.name >= ?")
            {
                let n = &*ctx.cast::<Cell<i32>>();
                n.set(n.get() + 1);
            }
        }
        0
    }
    let ranged = Cell::new(0i32);
    let s = TestStore::memory();
    init_p(&s);
    for (i, name) in [
        "schedule",
        "Schedule",
        "SCHEDULE",
        "sCHEDULE",
        "scheduler",
        "schedule_work",
        "reschedule",
        "sched",
        "Sched_x",
        "get_name",
        "Get_Name",
        "getname",
        "o'neil",
        "ScHeDuLe",
        "schedule",
        "zabc",
    ]
    .iter()
    .enumerate()
    {
        let qn = CString::new(format!("p.m{i}.{name}")).unwrap();
        let name = CString::new(*name).unwrap();
        add_p(
            &s,
            if i % 3 == 1 { c"Class" } else { c"Function" },
            &name,
            &qn,
            Some(c"m.c"),
            None,
        );
    }
    // SAFETY: The callback borrows ranged for the lifetime of this single-threaded store.
    let db = unsafe { cbm_store_get_db(s.0) };
    // SAFETY: The counter is retained until the hook is removed or the store closes.
    assert_eq!(
        unsafe {
            ffi::sqlite3_trace_v2(
                db,
                ffi::SQLITE_TRACE_STMT,
                Some(trace),
                ptr::from_ref(&ranged).cast_mut().cast(),
            )
        },
        0
    );
    for (pattern, label, sensitive, limit, offset, total) in [
        ("^schedule$", None, false, 0, 0, 6),
        ("^sched", None, false, 0, 0, 10),
        ("^sched", Some(c"Function"), false, 0, 0, 6),
        ("^SCHED", None, true, 0, 0, 1),
        ("^Sched", None, true, 0, 0, 2),
        ("^sche+dule$", None, false, 0, 0, 6),
        ("^s.hedule$", None, false, 0, 0, 6),
        ("^get_", None, false, 0, 0, 2),
        ("^o'n", None, false, 0, 0, 1),
        ("^zzz", None, false, 0, 0, 0),
        ("^sched", None, false, 3, 2, 10),
        ("^sched", None, false, 4, 8, 10),
    ] {
        let run = |name: &CStr| {
            search_rows(
                &s,
                Params {
                    project: c"p".as_ptr(),
                    name: name.as_ptr(),
                    label: label.map_or(null(), CStr::as_ptr),
                    sensitive,
                    limit,
                    offset,
                    ..params()
                },
            )
        };
        ranged.set(0);
        let fast = run(&CString::new(pattern).unwrap());
        assert_eq!(ranged.replace(0), 2);
        let plain = run(&CString::new(format!("({pattern})")).unwrap());
        assert_eq!(ranged.get(), 0);
        assert_eq!(fast, plain);
        assert_eq!(fast.total, total);
    }
    // SAFETY: Remove the trace hook on the same live connection.
    unsafe {
        ffi::sqlite3_trace_v2(db, 0, None, null_mut());
    }
}
