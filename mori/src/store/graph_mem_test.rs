use super::*;
use crate::{
    settings::test_dir::TestDir,
    store_api as api,
    store_fixture::*,
    store_pattern_ffi::{Output, Params},
    store_rows::{Edge, Node},
};
use std::{
    path::PathBuf,
    ptr::null,
    sync::atomic::{AtomicU64, Ordering},
};
#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_store_insert_edge(s: *mut c_void, e: *const Edge) -> i64;
    fn cbm_store_generation_advance(s: *mut c_void) -> i32;
    fn cbm_store_prepare_for_publish(s: *mut c_void) -> i32;
    fn cbm_mem_set_budget_for_tests(n: usize);
    fn cbm_mem_class_live_bytes(class: i32) -> usize;
    fn cbm_mcp_server_new(path: Text) -> *mut c_void;
    fn cbm_mcp_handle_tool(
        s: *mut c_void,
        tool: Text,
        args: Text,
    ) -> *mut c_char;
    fn cbm_mcp_server_free(s: *mut c_void);
    fn cbm_alloc_init();
}

const TYPES: [&CStr; 4] = [c"CALLS", c"USAGE", c"DATA_FLOWS", c"IMPORTS"];
const IDLE: u64 = 600000;
static NOW: AtomicU64 = AtomicU64::new(0);
unsafe extern "C" fn clock() -> u64 {
    NOW.load(Ordering::Relaxed)
}
fn at(time: u64) {
    NOW.store(time, Ordering::Relaxed);
}

// The memory budget and cache clock are process-wide, including under cargo test.
fn isolated(test: impl FnOnce()) {
    const CHILD: &str = "MORI_GRAPH_CACHE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        // SAFETY: Only this test runs in the child. Initialize before using SQLite.
        unsafe {
            cbm_alloc_init();
        }
        test();
        return;
    }
    let dir = TestDir::new("graph-cache");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("CBM_CACHE_DIR", dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{output:?}"
    );
}

fn node(s: &TestStore, p: &str, i: i32, name: &str) -> i64 {
    let qn = CString::new(format!("{p}.mod{}.n{i:02}", i % 5)).unwrap();
    let path = CString::new(format!("src/m{}.c", i % 5)).unwrap();
    let p = CString::new(p).unwrap();
    let name = CString::new(name).unwrap();
    let row = Node {
        project: p.as_ptr(),
        label: if i % 7 == 3 { c"Method" } else { c"Function" }.as_ptr(),
        name: name.as_ptr(),
        qualified_name: qn.as_ptr(),
        file_path: path.as_ptr(),
        start_line: i,
        end_line: i + 3,
        ..Default::default()
    };
    // SAFETY: Row fields remain live for the call.
    let id = unsafe { cbm_store_upsert_node(s.0, &row) };
    assert!(id > 0);
    id
}
fn edge(
    s: &TestStore,
    source: i64,
    target: i64,
    kind: &CStr,
    props: Option<&CStr>,
) {
    let e = Edge {
        id: 0,
        project: c"p".as_ptr(),
        source,
        target,
        kind: kind.as_ptr(),
        props: props.map_or(null(), CStr::as_ptr),
    };
    // SAFETY: The input row borrows live strings.
    assert!(unsafe { cbm_store_insert_edge(s.0, &e) } > 0);
}
fn publish(s: &TestStore) {
    // SAFETY: The caller holds a writable store.
    unsafe {
        assert_eq!(cbm_store_generation_advance(s.0), 0);
        assert_eq!(cbm_store_prepare_for_publish(s.0), 0);
    }
}

struct Fixture {
    _dir: TestDir,
    path: PathBuf,
    ids: [i64; 40],
    other: i64,
}
impl Fixture {
    fn new() -> Self {
        let dir = TestDir::new("graph");
        let path = dir.path().join("graph.db");
        let s = TestStore::open(&path);
        // SAFETY: Both project names and roots are static.
        unsafe {
            assert_eq!(
                cbm_store_upsert_project(s.0, c"p".as_ptr(), c"/p".as_ptr()),
                0
            );
            assert_eq!(
                cbm_store_upsert_project(s.0, c"q".as_ptr(), c"/q".as_ptr()),
                0
            );
        }
        let ids = std::array::from_fn(|i| {
            node(
                &s,
                "p",
                i as i32,
                &if i % 5 == 4 {
                    "dup".into()
                } else {
                    format!("n{i:02}")
                },
            )
        });
        let other = node(&s, "q", 99, "other");
        for (a, b) in [
            (0, 1),
            (1, 2),
            (2, 0),
            (2, 3),
            (5, 5),
            (0, 6),
            (0, 7),
            (6, 8),
            (7, 8),
        ] {
            edge(&s, ids[a], ids[b], c"CALLS", None);
        }
        for json in [cr#"{"local_name":"a"}"#, cr#"{"local_name":"b"}"#] {
            edge(&s, ids[3], ids[4], c"IMPORTS", Some(json));
        }
        edge(&s, ids[8], other, c"CALLS", None);
        edge(&s, other, ids[9], c"CALLS", None);
        for i in 10..30 {
            edge(&s, ids[i], ids[1], TYPES[1 - i % 2], None);
        }
        let mut state = 20261014u32;
        let mut next = || {
            state = state.wrapping_mul(1103515245).wrapping_add(12345);
            (state >> 8) as usize
        };
        for _ in 0..140 {
            edge(
                &s,
                ids[next() % 34],
                ids[next() % 34],
                TYPES[next() % 4],
                Some(cr#"{"w":1}"#),
            );
        }
        publish(&s);
        Self {
            _dir: dir,
            path,
            ids,
            other,
        }
    }
    fn query(&self) -> TestStore {
        TestStore::query(&self.path)
    }
    fn request(&self, i: usize) -> usize {
        visited(&self.query(), self.ids[i]).len()
    }
    fn sql(&self) -> TestStore {
        // SAFETY: The isolated test changes the budget before starting any worker.
        unsafe {
            let saved = cbm_mem_budget();
            cbm_mem_set_budget_for_tests(64);
            let s = self.query();
            visited(&s, self.ids[0]);
            cbm_mem_set_budget_for_tests(saved);
            s
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        cbm_graph_mem_drop_idle();
    }
}
fn roomy() {
    // SAFETY: The child owns the process budget until exit.
    unsafe {
        cbm_mem_set_budget_for_tests(cbm_mem_charged() + (1 << 30));
    }
}
unsafe fn text(p: Text) -> Option<Vec<u8>> {
    // SAFETY: Caller retains the native result throughout this copy.
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p).to_bytes().to_vec() })
}
#[derive(Debug, PartialEq)]
struct Record(i64, i32, i32, [Option<Vec<u8>>; 6]);
unsafe fn record(n: &Node) -> Record {
    // SAFETY: The owning traversal or search result remains live.
    Record(
        n.id,
        n.start_line,
        n.end_line,
        [
            n.project,
            n.label,
            n.name,
            n.qualified_name,
            n.file_path,
            n.properties,
        ]
        .map(|p| unsafe { text(p) }),
    )
}
#[derive(Debug, PartialEq)]
struct Link(i64, i64, f64, [Option<Vec<u8>>; 4]);
#[derive(Debug, PartialEq)]
struct Traversal {
    rc: i32,
    root: Record,
    hops: Vec<(Record, i32)>,
    edges: Vec<Link>,
    truncated: bool,
    edges_truncated: bool,
}

fn bfs(
    s: &TestStore,
    id: i64,
    dir: &CStr,
    types: &[&CStr],
    depth: i32,
    limit: i32,
    edges: Option<i32>,
) -> Traversal {
    let types: Vec<_> = types.iter().map(|t| t.as_ptr()).collect();
    // SAFETY: Copy every row before free.
    unsafe {
        let mut out = crate::store_bfs_ffi::Traversal::default();
        let rc = if let Some(n) = edges {
            api::bfs_with_edge_limit(
                s.0,
                id,
                dir.as_ptr(),
                types.as_ptr(),
                types.len() as i32,
                depth,
                limit,
                n,
                &mut out,
            )
        } else {
            api::bfs(s.0, id, dir.as_ptr(), null(), 0, depth, limit, &mut out)
        };
        assert!(out.n >= 0 && out.m >= 0);
        assert!(out.n == 0 || !out.visited.is_null());
        assert!(out.m == 0 || !out.edges.is_null());
        let hops = (0..out.n as usize)
            .map(|i| {
                let h = &*out.visited.add(i);
                (record(&h.node), h.hop)
            })
            .collect();
        let edges = (0..out.m as usize)
            .map(|i| {
                let e = &*out.edges.add(i);
                Link(
                    e.source_id,
                    e.target_id,
                    e.confidence,
                    [e.from_name, e.to_name, e.kind, e.properties]
                        .map(|p| text(p)),
                )
            })
            .collect();
        let result = Traversal {
            rc,
            root: record(&out.root),
            hops,
            edges,
            truncated: out.truncated,
            edges_truncated: out.edges_truncated,
        };
        api::traverse_free(&mut out);
        result
    }
}
fn visited(s: &TestStore, id: i64) -> Vec<(Record, i32)> {
    let tr = bfs(s, id, c"outbound", &[], 3, 100, None);
    assert_eq!(tr.rc, 0);
    tr.hops
}

#[test]
fn graph_mem_bfs_matches_sql_on_every_shape() {
    isolated(|| {
        let f = Fixture::new();
        roomy();
        let builds = cbm_graph_mem_build_count();
        let sql = f.sql();
        let mem = f.query();
        for id in f.ids.into_iter().chain([f.other]) {
            for dir in [c"outbound", c"inbound"] {
                for types in [
                    &[][..],
                    &TYPES[..2],
                    &TYPES[2..3],
                    &TYPES[3..],
                    &[c"NO_SUCH_TYPE", c"CALLS"],
                ] {
                    for depth in [0, 1, 2, 3, 6] {
                        for (limit, n) in [(100, 0), (100, 1000), (3, 4)] {
                            let run = |s| {
                                bfs(s, id, dir, types, depth, limit, Some(n))
                            };
                            assert_eq!(
                                run(&sql),
                                run(&mem),
                                "{id} {dir:?} {types:?} {depth} {limit} {n}"
                            );
                        }
                    }
                }
            }
        }
        assert!(
            visited(&mem, f.ids[0])
                .iter()
                .any(|(node, hop)| node.0 == f.ids[0] && *hop == 3)
        );
        assert_eq!(cbm_graph_mem_build_count() - builds, 1);
    });
}

fn params(min: i32, max: i32, limit: i32) -> Params {
    // SAFETY: The other fields are nullable pointers, numbers and flags.
    Params {
        project: c"p".as_ptr(),
        min,
        max,
        limit,
        ..unsafe { std::mem::zeroed() }
    }
}
fn search(s: &TestStore, p: &Params) -> (i32, i32, Vec<(Record, i32, i32)>) {
    let mut out = Output::default();
    // SAFETY: Inputs are static and all result rows are copied before free.
    unsafe {
        let rc = api::search(s.0, p, &mut out);
        let total = out.total;
        assert!(out.count >= 0 && (out.count == 0 || !out.rows.is_null()));
        let rows = (0..out.count as usize)
            .map(|i| {
                let row = &*out.rows.add(i);
                (record(&row.node), row.inbound, row.outbound)
            })
            .collect();
        api::search_free(&mut out);
        (rc, total, rows)
    }
}

#[test]
fn graph_mem_degree_search_matches_sql() {
    isolated(|| {
        let f = Fixture::new();
        let builds = cbm_graph_mem_build_count();
        let sql = f.sql();
        roomy();
        assert_eq!(search(&f.query(), &params(-1, -1, 0)).0, 0);
        assert_eq!(cbm_graph_mem_build_count(), builds);
        let mem = f.query();
        for (min, max) in [
            (1, -1),
            (3, -1),
            (10, -1),
            (0, 0),
            (-1, 0),
            (-1, 2),
            (2, 5),
            (0, -1),
            (50, -1),
        ] {
            for label in [null(), c"Function".as_ptr()] {
                for (limit, offset) in [(4, 0), (4, 3), (100, 0)] {
                    let p = Params {
                        label,
                        offset,
                        ..params(min, max, limit)
                    };
                    assert_eq!(search(&sql, &p), search(&mem, &p));
                }
            }
        }
        let p = Params {
            name: c"dup".as_ptr(),
            ..params(1, -1, 10)
        };
        assert_eq!(search(&sql, &p), search(&mem, &p));
        assert_eq!(cbm_graph_mem_build_count() - builds, 1);
    });
}

#[test]
fn graph_mem_generation_change_invalidates() {
    isolated(|| {
        let f = Fixture::new();
        let builds = cbm_graph_mem_build_count();
        roomy();
        for _ in 0..2 {
            assert_eq!(f.request(36), 0);
            assert_eq!(cbm_graph_mem_build_count() - builds, 1);
        }
        let writer = TestStore::open(&f.path);
        edge(&writer, f.ids[36], f.ids[37], c"CALLS", None);
        publish(&writer);
        drop(writer);
        let mem = f.query();
        assert_eq!(visited(&mem, f.ids[36]).len(), 1);
        let sql = f.sql();
        assert_eq!(visited(&sql, f.ids[36]).len(), 1);
        let run =
            |s| bfs(s, f.ids[0], c"outbound", &TYPES[..2], 6, 100, Some(1000));
        assert_eq!(run(&sql), run(&mem));
        assert_eq!(cbm_graph_mem_build_count() - builds, 2);
        drop(sql);
        drop(mem);
        assert_eq!(cbm_graph_mem_cached_count(), 1);
        drop(f);
        assert_eq!(cbm_graph_mem_cached_count(), 0);
    });
}

#[test]
fn graph_mem_in_place_write_never_serves_stale() {
    isolated(|| {
        let f = Fixture::new();
        roomy();
        let builds = cbm_graph_mem_build_count();
        assert_eq!(f.request(36), 0);
        assert_eq!(cbm_graph_mem_build_count() - builds, 1);
        let writer = TestStore::open(&f.path);
        for i in [37, 38] {
            edge(&writer, f.ids[36], f.ids[i], c"CALLS", None);
            assert_eq!(f.request(36), i - 36);
        }
        assert_eq!(cbm_graph_mem_build_count() - builds, 1);
        drop(writer);
        let writer = TestStore::open(&f.path);
        // SAFETY: Reseal without changing the generation.
        assert_eq!(unsafe { cbm_store_prepare_for_publish(writer.0) }, 0);
        drop(writer);
        assert_eq!(f.request(36), 2);
        assert_eq!(cbm_graph_mem_build_count() - builds, 2);
        assert_eq!(cbm_graph_mem_cached_count(), 1);
    });
}
#[test]
fn graph_mem_over_budget_keeps_sql_path() {
    isolated(|| {
        let f = Fixture::new();
        let builds = cbm_graph_mem_build_count();
        // SAFETY: The budget is private to the child.
        unsafe {
            cbm_mem_set_budget_for_tests(64);
        }
        let sql = f.sql();
        let mem = f.query();
        let run =
            |s| bfs(s, f.ids[0], c"outbound", &TYPES[..2], 3, 100, Some(1000));
        assert_eq!(run(&sql), run(&mem));
        let p = params(3, -1, 50);
        assert_eq!(search(&sql, &p), search(&mem, &p));
        assert_eq!(cbm_graph_mem_build_count(), builds);
        assert_eq!(cbm_graph_mem_cached_count(), 0);
    });
}
#[test]
fn graph_mem_legacy_generation_keeps_sql_path() {
    isolated(|| {
        let f = Fixture::new();
        Connection::open(&f.path)
            .unwrap()
            .execute_batch("DROP TABLE store_meta")
            .unwrap();
        let builds = cbm_graph_mem_build_count();
        roomy();
        assert!(f.request(0) > 0);
        assert_eq!(cbm_graph_mem_build_count(), builds);
    });
}
#[test]
fn graph_mem_concurrent_requests_build_once() {
    isolated(|| {
        let f = Fixture::new();
        let builds = cbm_graph_mem_build_count();
        let run =
            |s: &TestStore| bfs(s, f.ids[1], c"inbound", &[], 6, 100, None);
        let expected = run(&f.sql());
        assert_eq!(expected.rc, 0);
        roomy();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| assert_eq!(run(&f.query()), expected));
            }
        });
        assert_eq!(cbm_graph_mem_build_count() - builds, 1);
    });
}

fn pin(t: u64) {
    at(t);
    *seams::CLOCK.lock().unwrap() = Some(clock);
}
fn charged() -> usize {
    // SAFETY: The class id is the graph cache allocator's own id.
    unsafe {
        cbm_mem_class_flush_thread();
        cbm_mem_class_live_bytes(GRAPH_CACHE)
    }
}

#[test]
fn graph_mem_idle_layer_evicted_after_idle_time() {
    isolated(|| {
        let f = Fixture::new();
        let builds = cbm_graph_mem_build_count();
        roomy();
        let start = 1000000;
        pin(start);
        let before = charged();
        let first = f.request(0);
        assert!(first > 0);
        assert!(charged() > before);
        at(start + IDLE - 1);
        cbm_graph_mem_evict_expired();
        assert_eq!(cbm_graph_mem_cached_count(), 1);
        at(start + IDLE);
        cbm_graph_mem_evict_expired();
        assert_eq!(cbm_graph_mem_cached_count(), 0);
        assert_eq!(cbm_graph_mem_cached_bytes(), 0);
        assert_eq!(charged(), before);
        assert_eq!(f.request(0), first);
        assert_eq!(cbm_graph_mem_build_count() - builds, 2);
    });
}

#[test]
fn graph_mem_held_layer_is_not_idle() {
    isolated(|| {
        let f = Fixture::new();
        roomy();
        let start = 5000000;
        pin(start);
        let held = f.query();
        assert!(!visited(&held, f.ids[0]).is_empty());
        at(start + 3 * IDLE);
        cbm_graph_mem_evict_expired();
        assert_eq!(cbm_graph_mem_cached_count(), 1);
        drop(held);
        cbm_graph_mem_evict_expired();
        assert_eq!(cbm_graph_mem_cached_count(), 1);
        at(start + 4 * IDLE);
        cbm_graph_mem_evict_expired();
        assert_eq!(cbm_graph_mem_cached_count(), 0);
    });
}

#[test]
fn graph_mem_next_request_evicts_expired_layers() {
    isolated(|| {
        let f = Fixture::new();
        let g = Fixture::new();
        roomy();
        let start = 9000000;
        pin(start);
        f.request(0);
        at(start + IDLE);
        // SAFETY: The server accepts no initial store and returns a caller-owned reply.
        unsafe {
            let server = cbm_mcp_server_new(null());
            assert!(!server.is_null());
            let reply = cbm_mcp_handle_tool(
                server,
                c"no_such_tool".as_ptr(),
                c"{}".as_ptr(),
            );
            assert!(!reply.is_null());
            assert_eq!(cbm_graph_mem_cached_count(), 0);
            libc::free(reply.cast());
            cbm_mcp_server_free(server);
        }
        f.request(0);
        at(start + 2 * IDLE);
        g.request(0);
        assert_eq!(cbm_graph_mem_cached_count(), 1);
    });
}
