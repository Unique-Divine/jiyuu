use super::*;
use crate::{
    settings::test_dir::TestDir,
    store_adr_ffi::Adr,
    store_api as api,
    store_fixture::*,
    store_node_reads_ffi::cbm_node_free_fields,
    store_rows::{Edge, Node},
};
use serde_json::json;
use std::{
    ffi::c_void,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_alloc_init();
    fn cbm_project_name_from_path(path: Text) -> *mut c_char;
    fn cbm_mcp_server_new(db: Text) -> Store;
    fn cbm_mcp_server_free(s: Store);
    fn cbm_mcp_handle_tool(s: Store, tool: Text, args: Text) -> *mut c_char;
    fn cbm_log_set_sink_ex(sink: Option<unsafe extern "C" fn(Text)>, mode: i32);
    fn cbm_log_set_sink(sink: Option<unsafe extern "C" fn(Text)>);
    fn cbm_store_delete_nodes_by_label(s: Store, p: Text, label: Text) -> i32;
    fn cbm_store_find_nodes_by_label(
        s: Store,
        p: Text,
        label: Text,
        out: *mut *mut Node,
        count: *mut i32,
    ) -> i32;
    fn cbm_store_insert_edge(s: Store, e: *const Edge) -> i64;
    fn cbm_store_find_edges_by_source_type(
        s: Store,
        id: i64,
        kind: Text,
        out: *mut *mut Edge,
        count: *mut i32,
    ) -> i32;
}
const FILES: [(&str, &str); 4] = [
    ("badge/badge.component.ts", BADGE_TS),
    ("badge/badge.component.html", BADGE_HTML),
    ("badge/badge.component.scss", BADGE_SCSS),
    ("standalone/help.html", HELP_HTML),
];
const CHILD: &str = "MORI_INDEX_FORMAT_CHILD";
fn isolated(test: impl FnOnce()) {
    if std::env::var_os(CHILD).is_some() {
        // SAFETY: Initialize once before creating the server or any stores.
        unsafe { cbm_alloc_init() };
        test();
        return;
    }
    let dir = TestDir::new("format-cache");
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("CBM_CACHE_DIR", dir.path())
        .env("CBM_WORKERS", "2")
        .output()
        .unwrap();
    assert!(
        result.status.success()
            && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{result:?}"
    );
}
static REINDEX: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn capture(line: Text) {
    // SAFETY: The logger lends the terminated message for this callback.
    if !line.is_null()
        && unsafe { CStr::from_ptr(line) }
            .to_string_lossy()
            .contains("format_change_reindex")
    {
        REINDEX.store(true, Ordering::Relaxed);
    }
}
fn take(p: *mut c_char) -> String {
    assert!(!p.is_null());
    // SAFETY: Each caller transfers a terminated libc allocation.
    unsafe {
        let text = CStr::from_ptr(p).to_str().unwrap().to_owned();
        libc::free(p.cast::<c_void>());
        text
    }
}
struct Fixture {
    _dir: TestDir,
    repo: String,
    name: CString,
    db: PathBuf,
    server: Store,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: The fixture owns its server until all calls have returned.
        unsafe { cbm_mcp_server_free(self.server) }
    }
}
impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = TestDir::new("format-repo");
        for (name, body) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        let repo = dir.path().to_str().unwrap().replace('\\', "/");
        let path = CString::new(repo.as_str()).unwrap();
        // SAFETY: The path is live through name derivation. Null requests the default server.
        let (project, server) = unsafe {
            (
                take(cbm_project_name_from_path(path.as_ptr())),
                cbm_mcp_server_new(null()),
            )
        };
        assert!(!server.is_null());
        let db = PathBuf::from(std::env::var_os("CBM_CACHE_DIR").unwrap())
            .join(format!("{project}.db"));
        let fixture = Self {
            _dir: dir,
            repo,
            name: CString::new(project).unwrap(),
            db,
            server,
        };
        fixture.index();
        fixture
    }
    fn p(&self) -> Text {
        self.name.as_ptr()
    }
    fn qn(&self, suffix: &str) -> CString {
        CString::new(format!("{}.{}", self.name.to_str().unwrap(), suffix))
            .unwrap()
    }
    fn tool(&self, tool: &CStr, args: serde_json::Value) -> String {
        let args = CString::new(args.to_string()).unwrap();
        // SAFETY: The server and arguments live through this synchronous call.
        take(unsafe {
            cbm_mcp_handle_tool(self.server, tool.as_ptr(), args.as_ptr())
        })
    }
    fn index(&self) -> String {
        self.tool(c"index_repository", json!({"repo_path":self.repo}))
    }
    fn refresh(&self, expected: bool, check_response: bool) {
        REINDEX.store(false, Ordering::Relaxed);
        // SAFETY: The static callback is installed only in this isolated child.
        unsafe { cbm_log_set_sink_ex(Some(capture), 1) };
        let reply = self.index();
        // SAFETY: The call returned and no other test runs in this child.
        unsafe { cbm_log_set_sink(None) };
        assert_eq!(REINDEX.load(Ordering::Relaxed), expected, "{reply}");
        if check_response {
            if expected {
                assert!(reply.contains("\"format_migration\":true"), "{reply}");
            } else {
                assert!(!reply.contains("format_migration"));
            }
        }
    }
    fn files(&self, s: &TestStore) {
        let mut rows = null_mut();
        let mut n = 0;
        // SAFETY: The store fills both output slots. Release the returned array once.
        unsafe {
            assert_eq!(
                cbm_store_find_nodes_by_label(
                    s.0,
                    self.p(),
                    c"File".as_ptr(),
                    &mut rows,
                    &mut n
                ),
                0
            );
            api::free_nodes(rows, n);
        }
        assert_eq!(n, 4);
    }
    fn lookup(&self, s: &TestStore, qn: &CStr, expected: i32) -> (i64, String) {
        let mut node = Node::default();
        // SAFETY: Copy the fields before freeing the result, including on a miss.
        unsafe {
            assert_eq!(
                api::find_node_by_qn(s.0, self.p(), qn.as_ptr(), &mut node),
                expected,
                "{qn:?}"
            );
            let result = (
                node.id,
                if node.properties.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(node.properties)
                        .to_string_lossy()
                        .into_owned()
                },
            );
            cbm_node_free_fields(&mut node);
            result
        }
    }
}
fn set_version(s: &TestStore, v: i32) {
    // SAFETY: Open write connection.
    assert_eq!(unsafe { cbm_store_set_format_version(s.0, v) }, 0);
}
fn current(s: &TestStore) {
    let mut v = -1;
    // SAFETY: The writable version slot lives through the call.
    assert_eq!(unsafe { cbm_store_get_format_version(s.0, &mut v) }, 0);
    assert_eq!(v, 6); // CBM_INDEX_FORMAT_VERSION in store.h
}
#[test]
fn index_format_siblings_distinct_and_searchable() {
    isolated(|| {
        let f = Fixture::new(&FILES);
        let s = TestStore::query(&f.db);
        f.files(&s);
        let mut paths = null_mut();
        let mut n = 0;
        let mut names = Vec::new();
        // SAFETY: Copy each path before freeing the array and its strings.
        unsafe {
            assert_eq!(api::list_files(s.0, f.p(), &mut paths, &mut n), 0);
            assert!(n >= 0);
            assert!(n == 0 || !paths.is_null());
            for i in 0..n as usize {
                let p = *paths.add(i);
                if !p.is_null() {
                    names.push(take(p));
                }
            }
            libc::free(paths.cast());
        }
        let reply=f.tool(c"search_code",json!({"project":f.name.to_str().unwrap(),"pattern":"repro-marker","mode":"files"}));
        for (name, _) in FILES {
            assert!(names.iter().any(|v| v == name));
            assert!(reply.contains(name), "{reply}");
        }
    })
}
#[test]
fn index_format_legacy_index_rebuilds_and_repairs() {
    isolated(|| {
        let f = Fixture::new(&FILES);
        drop(TestStore::query(&f.db));
        let w = TestStore::open(&f.db);
        let legacy = f.qn("badge.badge.component.__file__");
        let node = Node {
            project: f.p(),
            label: c"File".as_ptr(),
            name: c"badge.component.html".as_ptr(),
            qualified_name: legacy.as_ptr(),
            file_path: c"badge/badge.component.html".as_ptr(),
            properties: c"{\"extension\":\".html\"}".as_ptr(),
            ..Default::default()
        };
        // SAFETY: All fields live through their synchronous writes.
        unsafe {
            assert_eq!(
                api::adr_store(w.0, f.p(), c"index-format-adr".as_ptr()),
                0
            );
            assert_eq!(
                cbm_store_delete_nodes_by_label(w.0, f.p(), node.label),
                0
            );
            assert!(cbm_store_upsert_node(w.0, &node) > 0);
        }
        set_version(&w, 0);
        drop(w);
        let path = CString::new(f.db.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: The optional probe owns any non-null handle until close.
        unsafe {
            let probe = cbm_store_open_path_query(path.as_ptr());
            if !probe.is_null() {
                cbm_store_close(probe);
            }
        }
        f.refresh(true, true);
        let r = TestStore::open(&f.db);
        f.lookup(&r, &legacy, -2);
        for ext in ["ts", "html", "scss"] {
            f.lookup(
                &r,
                &f.qn(&format!("badge.badge.component.{ext}.__file__")),
                0,
            );
        }
        f.files(&r);
        let mut adr = Adr::default();
        // SAFETY: The ADR owns its content until adr_free.
        unsafe {
            assert_eq!(api::adr_get(r.0, f.p(), &mut adr), 0);
            assert!(!adr.fields[1].is_null());
            assert!(
                CStr::from_ptr(adr.fields[1])
                    .to_string_lossy()
                    .contains("index-format-adr")
            );
            api::adr_free(&mut adr);
        }
        current(&r);
        drop(r);
        f.refresh(false, true);
        f.files(&TestStore::open(&f.db));
    })
}
#[test]
fn index_format_version_one_rebuilds() {
    isolated(|| {
        let f = Fixture::new(&FILES);
        drop(TestStore::query(&f.db));
        set_version(&TestStore::open(&f.db), 1);
        f.refresh(true, true);
        let r = TestStore::open(&f.db);
        current(&r);
        f.files(&r);
        drop(r);
        f.refresh(false, true);
        f.files(&TestStore::open(&f.db));
    })
}
fn calls(s: &TestStore, id: i64, n: i32, check: impl FnOnce(&[Edge])) {
    let mut edges = null_mut();
    let mut count = 0;
    // SAFETY: The result has count rows, borrowed until free_edges.
    unsafe {
        assert_eq!(
            cbm_store_find_edges_by_source_type(
                s.0,
                id,
                c"CALLS".as_ptr(),
                &mut edges,
                &mut count
            ),
            0
        );
        assert_eq!(count, n);
        if count == 0 {
            check(&[]);
        } else {
            assert!(count > 0 && !edges.is_null());
            check(std::slice::from_raw_parts(edges, count as usize));
        }
        api::free_edges(edges, count);
    }
}
#[test]
fn index_format_swift_collisions_and_stale_calls_rebuild() {
    isolated(|| {
        for (i, source) in [SWIFT0, SWIFT1, SWIFT2].into_iter().enumerate() {
            let f = Fixture::new(&[("Service.swift", source)]);
            drop(TestStore::query(&f.db));
            let s = TestStore::open(&f.db);
            let legacy = f.qn("Service.pick");
            let wrong = f.qn("Service.wrong()");
            // SAFETY: Both names and all input fields outlive the writes.
            unsafe {
                assert_eq!(
                    cbm_store_delete_nodes_by_label(
                        s.0,
                        f.p(),
                        c"Function".as_ptr()
                    ),
                    0
                );
                let put = |name: &CStr, qn: &CStr, line| {
                    let node = Node {
                        project: f.p(),
                        label: c"Function".as_ptr(),
                        name: name.as_ptr(),
                        qualified_name: qn.as_ptr(),
                        file_path: c"Service.swift".as_ptr(),
                        start_line: line,
                        end_line: line,
                        ..Default::default()
                    };
                    let id = cbm_store_upsert_node(s.0, &node);
                    assert!(id > 0);
                    id
                };
                let target = put(c"pick", &legacy, 2);
                let source = put(c"wrong", &wrong, 6);
                let edge = Edge {
                    id: 0,
                    project: f.p(),
                    source,
                    target,
                    kind: c"CALLS".as_ptr(),
                    props: c"{\"candidates\":1}".as_ptr(),
                };
                assert!(cbm_store_insert_edge(s.0, &edge) > 0);
            }
            set_version(&s, i as i32 + 2);
            drop(s);
            for expected in [true, false] {
                f.refresh(expected, true);
                let r = TestStore::open(&f.db);
                f.lookup(&r, &legacy, -2);
                let mut rows = null_mut();
                let mut count = 0;
                // SAFETY: Borrow the two owned rows until free_nodes and edge fields during calls.
                unsafe {
                    assert_eq!(
                        api::find_nodes_by_name(
                            r.0,
                            f.p(),
                            c"pick".as_ptr(),
                            &mut rows,
                            &mut count
                        ),
                        0
                    );
                    assert_eq!(count, 2);
                    assert!(!rows.is_null());
                    let picks = std::slice::from_raw_parts(rows, 2);
                    let caller = f.lookup(&r, &f.qn("Service.caller()"), 0).0;
                    let bad = f.lookup(&r, &wrong, 0).0;
                    calls(&r, bad, 0, |edges| assert!(edges.is_empty()));
                    assert_ne!(picks[0].id, picks[1].id);
                    assert_ne!(picks[0].start_line, picks[1].start_line);
                    for pick in picks {
                        let marker = if pick.start_line == 1 {
                            "first"
                        } else {
                            "second"
                        };
                        let target = f
                            .lookup(&r, &f.qn(&format!("Service.{marker}()")), 0)
                            .0;
                        calls(&r, pick.id, 1, |edges| {
                            assert_eq!(edges[0].target, target)
                        });
                    }
                    calls(&r, caller, 2, |edges| {
                        for (edge, pick) in edges.iter().zip(picks) {
                            assert!(picks.iter().any(|p| p.id == edge.target));
                            assert!(!edge.props.is_null());
                            assert!(
                                CStr::from_ptr(edge.props)
                                    .to_string_lossy()
                                    .contains("\"candidates\":2")
                            );
                            assert_eq!(pick.start_line, pick.end_line);
                            assert!(matches!(pick.start_line, 1 | 2));
                        }
                    });
                    api::free_nodes(rows, count);
                }
                current(&r);
            }
        }
    })
}
#[test]
fn index_format_v2_images_rebuild_without_invented_host() {
    isolated(|| {
        let f = Fixture::new(&[
            ("a/Dockerfile", "FROM nginx:1.27\n"),
            ("k8s.yaml", YAML),
        ]);
        drop(TestStore::query(&f.db));
        let w = TestStore::open(&f.db);
        w.sql(|db|assert_eq!(db.execute(r#"UPDATE nodes SET name='docker.io/library/nginx', qualified_name='__image__docker.io/library/nginx', properties='{"repository":"docker.io/library/nginx"}' WHERE label='Image' AND name='nginx'"#,[]).unwrap(),1));
        set_version(&w, 2);
        drop(w);
        f.refresh(true, false);
        let r = TestStore::open(&f.db);
        f.lookup(&r, c"__image__docker.io/library/nginx", -2);
        assert!(
            f.lookup(&r, c"__image__nginx", 0)
                .1
                .contains("\"registry\":\"unknown\"")
        );
    })
}
const BADGE_TS: &str = r#"export class BadgeComponent {
  isHighlighted() { return true; } /* repro-marker */
}
"#;
const BADGE_HTML: &str = r#"<div class="badge">repro-marker</div>
"#;
const BADGE_SCSS: &str = r#".badge { color: red; /* repro-marker */ }
"#;
const HELP_HTML: &str = r#"<p>repro-marker</p>
"#;
const SWIFT0: &str = r#"func pick<T>(_ x: T) { first() }
func pick<T: Equatable>(_ x: T) { second() }
func first() {}
func second() {}
func caller() { pick(value) }
func wrong() { pick(key: 1) }
"#;
const SWIFT1: &str = r#"func pick(_ x: A.Item) { first() }
func pick(_ x: B.Other) { second() }
func first() {}
func second() {}
func caller() { pick(value) }
func wrong() { pick(key: 1) }
enum A { struct Item {} }
enum B { struct Other {} }
"#;
const SWIFT2: &str = r#"func pick() -> Int { first(); return 1 }
func pick() -> String { second(); return "x" }
func first() {}
func second() {}
func caller() { let _: Int = pick() }
func wrong() { pick(key: 1) }
"#;
const YAML: &str = r#"apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
spec:
  template:
    spec:
      containers:
        - name: web
          image: nginx:1.27
"#;
