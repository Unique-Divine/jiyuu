use super::*;
use crate::{
    store_api as api,
    store_fixture::*,
    store_rows::{Edge as Relation, Node},
};
use std::ptr::{null, null_mut};
unsafe extern "C" {
    fn cbm_store_insert_edge(s: Store, e: *const Relation) -> i64;
    fn cbm_store_begin(s: Store) -> i32;
    fn cbm_store_commit(s: Store) -> i32;
}
struct Project(TestStore, &'static CStr);
impl Project {
    fn new(p: &'static CStr) -> Self {
        let s = TestStore::memory();
        let root =
            CString::new(format!("/tmp/{}", p.to_str().unwrap())).unwrap();
        // SAFETY: The store copies the keys during this call.
        assert_eq!(
            unsafe { cbm_store_upsert_project(s.0, p.as_ptr(), root.as_ptr()) },
            0
        );
        Self(s, p)
    }
    fn raw(&self) -> Store {
        self.0.0
    }
    fn node(
        &self,
        label: &CStr,
        name: &str,
        qn: &str,
        path: Option<&CStr>,
        props: Option<&CStr>,
    ) -> i64 {
        let name = CString::new(name).unwrap();
        let qn = CString::new(qn).unwrap();
        let n = Node {
            project: self.1.as_ptr(),
            label: label.as_ptr(),
            name: name.as_ptr(),
            qualified_name: qn.as_ptr(),
            file_path: path.map_or(null(), CStr::as_ptr),
            properties: props.map_or(null(), CStr::as_ptr),
            ..Default::default()
        };
        // SAFETY: The node borrows its fields for the call.
        let id = unsafe { cbm_store_upsert_node(self.raw(), &n) };
        assert!(id > 0);
        id
    }
    fn calls(&self, source: i64, target: i64) {
        let e = Relation {
            id: 0,
            project: self.1.as_ptr(),
            source,
            target,
            kind: c"CALLS".as_ptr(),
            props: null(),
        };
        // SAFETY: All strings are static.
        assert!(unsafe { cbm_store_insert_edge(self.raw(), &e) } > 0);
    }
    fn read(&self, path: Option<&CStr>, aspects: &[&CStr]) -> View {
        let keys = aspects.iter().map(|a| a.as_ptr()).collect::<Vec<_>>();
        let mut out = View(Output::default());
        // SAFETY: Every key remains live and View takes ownership of the output.
        assert_eq!(
            unsafe {
                cbm_store_get_architecture(
                    self.raw(),
                    self.1.as_ptr(),
                    path.map_or(null(), CStr::as_ptr),
                    if keys.is_empty() {
                        null()
                    } else {
                        keys.as_ptr()
                    },
                    keys.len() as i32,
                    &mut out.0,
                )
            },
            0
        );
        out
    }
    fn aspect(&self, name: &CStr) -> View {
        self.read(None, &[name])
    }
}
struct View(Output);
impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: The view uniquely owns its arrays.
        unsafe { cbm_store_architecture_free(&mut self.0) }
    }
}
impl View {
    fn tables<const N: usize, const M: usize>(
        &self,
        idx: usize,
        items: *mut Counted<N, M>,
    ) -> Vec<([String; N], [i32; M])> {
        // SAFETY: Callers pair each table with its ABI count index. Its strings live until drop.
        unsafe {
            (0..self.0.counts[idx])
                .map(|i| {
                    let row = &*items.add(i as usize);
                    (
                        row.names.map(|s| {
                            if s.is_null() {
                                String::new()
                            } else {
                                CStr::from_ptr(s).to_str().unwrap().to_owned()
                            }
                        }),
                        row.counts,
                    )
                })
                .collect()
        }
    }
    fn language(&self, name: &str) -> i32 {
        self.tables(0, self.0.languages)
            .iter()
            .find(|r| r.0[0] == name)
            .unwrap()
            .1[0]
    }
    fn packages(&self) -> Vec<(String, i32)> {
        self.tables(1, self.0.packages)
            .into_iter()
            .map(|([name], counts)| (name, counts[0]))
            .collect()
    }
}
fn fixture() -> Project {
    let s = Project::new(c"test");
    for path in [
        c"main.go",
        c"handler.go",
        c"service.go",
        c"model.py",
        c"utils.js",
    ] {
        let file = path.to_str().unwrap();
        s.node(c"File", file, &format!("test.{file}"), Some(path), None);
    }
    for pkg in ["cmd", "handler", "service"] {
        s.node(c"Package", pkg, &format!("test.{pkg}"), None, None);
    }
    let entry = Some(cr#"{"is_entry_point":true}"#);
    let main = s.node(
        c"Function",
        "main",
        "test.cmd.server.main",
        Some(c"cmd/server/main.go"),
        entry,
    );
    let handler = s.node(
        c"Function",
        "HandleRequest",
        "test.internal.handler.HandleRequest",
        Some(c"internal/handler/handler.go"),
        entry,
    );
    let [process, validate, helper] =
        ["ProcessOrder", "ValidateOrder", "formatDate"].map(|n| {
            s.node(
                c"Function",
                n,
                &format!("test.internal.service.{n}"),
                Some(c"internal/service/service.go"),
                None,
            )
        });
    let test = s.node(
        c"Function",
        "TestHandleRequest",
        "test.internal.handler.handler_test.TestHandleRequest",
        Some(c"internal/handler/handler_test.go"),
        entry,
    );
    s.node(c"Route","/api/orders","test.internal.handler.route./api/orders",None,Some(cr#"{"method":"POST","path":"/api/orders","handler":"HandleRequest"}"#));
    for (a, b) in [
        (main, handler),
        (handler, process),
        (process, validate),
        (process, helper),
        (test, handler),
    ] {
        s.calls(a, b);
    }
    s
}
#[test]
fn arch_get_all() {
    assert!(
        fixture().read(None, &[]).0.counts[..6]
            .iter()
            .all(|n| *n > 0)
    );
}
#[test]
fn arch_entry_points_exclude_tests() {
    let v = fixture().aspect(c"entry_points");
    let entries = v.tables(2, v.0.entries);
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|r| !r.0[2].contains("test")));
}
#[test]
fn arch_hotspots_exclude_tests() {
    let v = fixture().aspect(c"hotspots");
    assert!(
        v.tables(4, v.0.hotspots)
            .iter()
            .all(|r| !r.0[0].contains("Test"))
    );
}
#[test]
fn arch_specific_aspects() {
    let v = fixture().read(None, &[c"languages", c"hotspots"]);
    assert!(v.0.counts[0] > 0 && v.0.counts[4] > 0);
    assert_eq!(v.0.counts[1..4], [0; 3]);
}
#[test]
fn arch_path_scoping() {
    let s = Project::new(c"pscope");
    for (label, name, qn, path) in [
        (c"File", "a.go", "pscope.apps.foo.a.go", c"apps/foo/a.go"),
        (c"File", "b.go", "pscope.other.b.go", c"other/b.go"),
        (c"Function", "Foo", "pscope.apps.foo.Foo", c"apps/foo/a.go"),
        (c"Function", "Bar", "pscope.other.Bar", c"other/b.go"),
    ] {
        s.node(label, name, qn, Some(path), None);
    }
    let read = |path| s.read(path, &[c"languages", c"packages"]);
    let whole = read(None);
    let scoped = read(Some(c"apps/foo"));
    assert!(whole.language("Go") > scoped.language("Go"));
    assert_eq!(scoped.language("Go"), 1);
    let sum = |v: &View| v.packages().iter().map(|r| r.1).sum::<i32>();
    assert!(sum(&whole) > sum(&scoped));
    assert_eq!(sum(&scoped), 1);
    // SAFETY: Both counts borrow static keys and a live store.
    unsafe {
        assert!(
            api::count_nodes(s.raw(), s.1.as_ptr())
                > api::count_nodes_scoped(
                    s.raw(),
                    s.1.as_ptr(),
                    c"apps/foo".as_ptr()
                )
        );
    }
    assert_eq!(
        read(Some(c"apps/foo/")).language("Go"),
        scoped.language("Go")
    );
}
#[test]
fn arch_packages_tied_counts_in_name_order() {
    let s = Project::new(c"test");
    for (i, name) in ["gamma", "alpha", "Zeta", "beta", "Alpha", "gamma", "beta"]
        .into_iter()
        .enumerate()
    {
        s.node(
            c"Package",
            name,
            &format!("test.pkg{i}.{name}"),
            Some(c"pkg/manifest.toml"),
            None,
        );
    }
    for path in [None, Some(c"pkg")] {
        assert_eq!(
            s.read(path, &[c"packages"]).packages(),
            [
                ("beta", 2),
                ("gamma", 2),
                ("Alpha", 1),
                ("Zeta", 1),
                ("alpha", 1)
            ]
            .map(|(name, n)| (name.to_owned(), n))
        );
    }
}
#[test]
fn arch_empty_project() {
    Project::new(c"empty").aspect(c"all");
}
#[test]
fn arch_languages() {
    let v = fixture().aspect(c"languages");
    assert_eq!(
        ["Go", "Python", "JavaScript"].map(|n| v.language(n)),
        [3, 1, 1]
    );
}
#[test]
fn arch_routes() {
    let v = fixture().aspect(c"routes");
    let rows = v.tables(3, v.0.routes);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, ["POST", "/api/orders", "HandleRequest"]);
}
#[test]
fn arch_hotspots() {
    let v = fixture().aspect(c"hotspots");
    assert!(v.0.counts[4] > 0);
    for (names, [n]) in v.tables(4, v.0.hotspots) {
        if names[0] == "ProcessOrder" {
            assert!(n >= 1);
        }
    }
}
#[test]
fn arch_boundaries() {
    let v = fixture().aspect(c"boundaries");
    let rows = v.tables(5, v.0.boundaries);
    for pair in [["server", "handler"], ["handler", "service"]] {
        assert!(rows.iter().any(|r| r.0 == pair));
    }
}
fn timed_boundaries(n: usize) -> f64 {
    let s = Project::new(c"perf");
    // SAFETY: The project owns the connection through commit.
    assert_eq!(unsafe { cbm_store_begin(s.raw()) }, 0);
    let ids = (0..n)
        .map(|i| {
            s.node(
                c"Function",
                &format!("fn{i}"),
                &format!("perf.pkg{}.fn{i}", i % 200),
                Some(c"f.c"),
                None,
            )
        })
        .collect::<Vec<_>>();
    let mut rng = 42u64;
    let mut pick = || {
        rng = rng
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ids[(rng >> 33) as usize % n]
    };
    for _ in 0..2 * n {
        s.calls(pick(), pick());
    }
    // SAFETY: Finish the transaction on the same store.
    assert_eq!(unsafe { cbm_store_commit(s.raw()) }, 0);
    let start = std::time::Instant::now();
    let v = s.aspect(c"boundaries");
    let seconds = start.elapsed().as_secs_f64();
    assert!(v.0.counts[5] > 0);
    seconds
}
#[test]
fn arch_boundaries_no_quadratic_scan() {
    let small = timed_boundaries(40000);
    if small >= 2.0 {
        assert!(timed_boundaries(80000) / small < 3.0);
    }
}
#[test]
fn arch_layers() {
    let v = fixture().aspect(c"layers");
    assert!(v.0.counts[7] > 0);
    for (names, _) in v.tables(7, v.0.layers) {
        if names[0] == "handler" {
            assert_eq!(names[1], "api");
        }
    }
}
#[test]
fn arch_file_tree() {
    let v = fixture().aspect(c"file_tree");
    assert!(v.0.counts[9] > 0);
    for (names, _) in v.tables(9, v.0.tree) {
        assert!(matches!(names[1].as_str(), "dir" | "file"));
    }
}
#[test]
fn arch_clusters() {
    let v = fixture().aspect(c"clusters");
    // SAFETY: Cluster rows and labels remain valid until the view is dropped.
    unsafe {
        for i in 0..v.0.counts[8] {
            let c = &*v.0.clusters.add(i as usize);
            assert!(c.members >= 2);
            assert!(!c.label.is_null() && !CStr::from_ptr(c.label).is_empty());
        }
    }
}
unsafe extern "C" {
    fn cbm_mem_class_live_blocks(class: i32) -> usize;
    fn cbm_mem_class_live_bytes(class: i32) -> usize;
}
fn usage(class: i32) -> (usize, usize) {
    // SAFETY: Only the STORE and OTHER class indices are used.
    unsafe {
        (
            cbm_mem_class_live_blocks(class),
            cbm_mem_class_live_bytes(class),
        )
    }
}
fn fetch(s: &Project, limit: i32, want: i32, truncated: bool, chain: &[i64]) {
    let (mut a, mut b, mut n, mut cut) = (null_mut(), null_mut(), 0, !truncated);
    let before = usage(10);
    // SAFETY: The result arrays each have n initialized ids until freed together.
    unsafe {
        assert_eq!(
            api::fetch_call_edges(
                s.raw(),
                s.1.as_ptr(),
                limit,
                &mut a,
                &mut b,
                &mut n,
                &mut cut
            ),
            0
        );
        assert_eq!((n, cut), (want, truncated));
        if n > 0 {
            assert!(!a.is_null() && !b.is_null());
        }
        if !chain.is_empty() {
            for i in [0, n as usize - 1] {
                assert_eq!((*a.add(i), *b.add(i)), (chain[i], chain[i + 1]));
            }
            let live = usage(10);
            assert_eq!(live.0, before.0 + 2);
            assert!(live.1 >= before.1 + 2 * n as usize * size_of::<i64>());
        }
        api::free_call_edges(a, b);
    }
    if !chain.is_empty() {
        assert_eq!(usage(10), before);
    }
}
#[test]
fn fetch_call_edges_basic() {
    fetch(&fixture(), 100, 5, false, &[]);
}
#[test]
fn fetch_call_edges_truncated() {
    fetch(&fixture(), 2, 2, true, &[]);
}
#[test]
fn fetch_call_edges_empty_project() {
    fetch(&Project::new(c"empty"), 100, 0, false, &[]);
}
#[test]
fn fetch_call_edges_memory_core_ownership() {
    crate::store_fixture::isolated_store_test(|| {
        let s = Project::new(c"grow");
        let ids = (0..37)
            .map(|i| {
                s.node(
                    c"Function",
                    &format!("f{i}"),
                    &format!("grow.pkg.f{i}"),
                    Some(c"pkg/f.go"),
                    None,
                )
            })
            .collect::<Vec<_>>();
        for pair in ids.windows(2) {
            s.calls(pair[0], pair[1]);
        }
        fetch(&s, 100, 36, false, &ids);
    });
}
fn groups(
    nodes: &[i64],
    pairs: &[(i64, i64)],
    resolution: Option<f64>,
    measure: bool,
) -> Vec<i32> {
    let edges = pairs
        .iter()
        .map(|&(source, target)| Edge { source, target })
        .collect::<Vec<_>>();
    let m = edges.len() as i32;
    let n = nodes.len() as i32;
    let e = if m == 0 { null() } else { edges.as_ptr() };
    let ids = if n == 0 { null() } else { nodes.as_ptr() };
    let mut out = null_mut();
    let mut count = -1;
    let before = usage(0);
    // SAFETY: All arrays match the supplied lengths. The result is freed after copying.
    unsafe {
        let rc = match resolution {
            None => cbm_louvain(ids, n, e, m, &mut out, &mut count),
            Some(r) => cbm_leiden(ids, n, e, m, r, &mut out, &mut count),
        };
        assert_eq!(rc, 0);
        assert_eq!(count, n);
        if n == 0 {
            assert!(out.is_null());
        } else {
            assert!(!out.is_null());
        }
        if measure && n > 0 {
            let live = usage(0);
            assert_eq!(live.0, before.0 + 1);
            assert!(live.1 >= before.1 + nodes.len() * size_of::<Community>());
        }
        let result = nodes
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let item = &*out.add(i);
                assert_eq!(item.node, *id);
                item.id
            })
            .collect();
        cbm_leiden_free(out);
        if measure {
            assert_eq!(usage(0), before);
        }
        result
    }
}
fn cliques(nodes: &[i64], size: usize) -> Vec<(i64, i64)> {
    let mut edges = vec![];
    for chunk in nodes.chunks(size) {
        for (i, &a) in chunk.iter().enumerate() {
            for &b in &chunk[i + 1..] {
                edges.push((a, b));
            }
        }
    }
    edges
}
fn distinct(ids: &[i32]) -> usize {
    ids.iter().collect::<std::collections::HashSet<_>>().len()
}
fn connected(ids: &[i32], edges: &[(i64, i64)]) {
    for (i, &group) in ids.iter().enumerate() {
        if ids[..i].contains(&group) {
            continue;
        }
        let mut seen = vec![false; ids.len()];
        seen[i] = true;
        let mut todo = vec![i as i64 + 1];
        while let Some(node) = todo.pop() {
            for &(a, b) in edges {
                let other = if a == node {
                    b
                } else if b == node {
                    a
                } else {
                    continue;
                };
                let j = other as usize - 1;
                if !seen[j] && ids[j] == group {
                    seen[j] = true;
                    todo.push(other);
                }
            }
        }
        assert!(ids.iter().enumerate().all(|(j, &g)| g != group || seen[j]));
    }
}
#[test]
fn louvain_basic() {
    let v = groups(
        &[1, 2, 3, 4, 5],
        &[(1, 2), (2, 3), (1, 3), (4, 5)],
        None,
        false,
    );
    assert_eq!(v[0], v[1]);
    assert_eq!(v[1], v[2]);
    assert_eq!(v[3], v[4]);
    assert_ne!(v[0], v[3]);
}
#[test]
fn louvain_empty() {
    groups(&[], &[], None, false);
}
#[test]
fn louvain_single_node() {
    groups(&[42], &[], None, false);
}
#[test]
fn louvain_converges() {
    let nodes = (1..=20).collect::<Vec<_>>();
    let mut edges = cliques(&nodes, 10);
    edges.push((5, 15));
    let ids = groups(&nodes, &edges, None, false);
    assert!(distinct(&ids) >= 2);
    assert!(ids[..10].iter().filter(|&&id| id == ids[0]).count() >= 8);
}
#[test]
fn leiden_result_memory_core_ownership() {
    crate::store_fixture::isolated_store_test(|| {
        for r in [Some(1.), None] {
            for edges in [&[][..], &[(1, 2), (2, 3)][..]] {
                groups(&[1, 2, 3], edges, r, true);
            }
        }
        groups(&[], &[], Some(1.), true);
    });
}
#[test]
fn leiden_multilevel_collapses_noise() {
    let nodes = (1..=32).collect::<Vec<_>>();
    let mut edges = cliques(&nodes, 8);
    edges.extend([(1, 9), (9, 17), (17, 25)]);
    let ids = groups(&nodes, &edges, None, false);
    assert!((2..=5).contains(&distinct(&ids)));
    connected(&ids, &edges);
    for group in ids.chunks(8) {
        assert!(group.iter().filter(|&&id| id == group[0]).count() >= 7);
    }
}
#[test]
fn leiden_resolution_controls_granularity() {
    let nodes = (1..=30).collect::<Vec<_>>();
    let edges = (1..30).map(|i| (i, i + 1)).collect::<Vec<_>>();
    let [lo, hi] = [0.1, 5.].map(|r| groups(&nodes, &edges, Some(r), false));
    assert!(distinct(&hi) > distinct(&lo));
    connected(&lo, &edges);
    connected(&hi, &edges);
}
fn partition(nodes: &[i64], edges: &[(i64, i64)], want: &[usize]) {
    let ids = groups(nodes, edges, Some(1.), false);
    for i in 0..ids.len() {
        for j in 0..i {
            assert_eq!(ids[i] == ids[j], want[i] == want[j]);
        }
    }
}
#[test]
fn leiden_disconnected_partition() {
    let nodes = [21, 8, 13, 34, 55, 89, 144];
    partition(&nodes, &cliques(&nodes, 3), &[0, 0, 0, 1, 1, 1, 2]);
}
#[test]
fn leiden_singleton_partition() {
    partition(&[42], &[(42, 42)], &[0]);
}
#[test]
fn leiden_tied_partition() {
    let nodes = [30, 10, 40, 20];
    let mut edges = [(30, 10), (10, 40), (40, 20), (20, 30)];
    partition(&nodes, &edges, &[0, 0, 1, 1]);
    edges.reverse();
    partition(&nodes, &edges, &[0, 1, 1, 0]);
}
#[test]
fn leiden_store_sized_partition() {
    let nodes = (0..320).map(|i| 1001 + i * 137 % 320).collect::<Vec<_>>();
    let mut edges = vec![];
    for (i, chunk) in nodes.chunks(4).enumerate() {
        edges.extend(cliques(chunk, 4));
        edges.push((chunk[1], chunk[0]));
        edges.push((chunk[0], nodes[(i + 1) * 4 % 320]));
    }
    let want = (0..320).map(|i| ((i / 4 + 2) / 4) % 20).collect::<Vec<_>>();
    partition(&nodes, &edges, &want);
}
#[test]
fn arch_cluster_interrupted_edges_keep_partial_result() {
    unsafe extern "C" fn interrupt(_: Store) -> i32 {
        1
    }
    let s = Project(TestStore::memory(), c"test");
    // SAFETY: The store copies both static keys.
    assert_eq!(
        unsafe {
            cbm_store_upsert_project(s.raw(), s.1.as_ptr(), c".".as_ptr())
        },
        0
    );
    s.0.sql(|db|db.execute_batch("CREATE TEMP TABLE nodes(id, name, qualified_name, file_path, project, label);INSERT INTO nodes VALUES(1,'a','test.pkg.a','f.go','test','Function'),(2,'b','test.pkg.b','f.go','test','Function');CREATE TEMP TABLE edges(source_id, target_id, project, type);WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<2000) INSERT INTO edges SELECT 1,2,'test','CALLS' FROM n;").unwrap());
    // SAFETY: The callback uses no context. Both the error and the cluster are read before their owners drop.
    unsafe {
        let db = cbm_store_get_db(s.raw());
        rusqlite::ffi::sqlite3_progress_handler(
            db,
            1000,
            Some(interrupt),
            null_mut(),
        );
        let v = s.aspect(c"clusters");
        rusqlite::ffi::sqlite3_progress_handler(db, 0, None, null_mut());
        assert!(
            CStr::from_ptr(api::error(s.raw()))
                .to_string_lossy()
                .contains("cluster edge scan aborted")
        );
        assert_eq!(v.0.counts[8], 1);
        assert_eq!((*v.0.clusters).members, 2);
    }
}
#[test]
fn arch_clusters_basic() {
    let s = Project::new(c"test");
    let ids = (0..8)
        .map(|i| {
            s.node(
                c"Function",
                &format!("fn{i}"),
                &format!("test.pkg{}.mod.fn{i}", i / 4),
                Some(c"f.go"),
                None,
            )
        })
        .collect::<Vec<_>>();
    for (a, b) in cliques(&ids, 4) {
        s.calls(a, b);
    }
    s.calls(ids[0], ids[4]);
    let v = s.aspect(c"clusters");
    assert_eq!(v.0.counts[8], 2);
    for (i, label) in [c"pkg0", c"pkg1"].into_iter().enumerate() {
        // SAFETY: Two clusters and their labels are owned by v.
        unsafe {
            let c = &*v.0.clusters.add(i);
            assert_eq!((c.members, c.id), (4, i as i32));
            assert!(!c.label.is_null());
            assert_eq!(CStr::from_ptr(c.label), label);
            assert!((0.0..=1.0).contains(&c.cohesion));
            assert_eq!(c.kinds.n, 1);
            assert!(c.top.n > 0);
        }
    }
}
#[test]
fn qn_to_package() {
    for (key, want) in [
        (c"project.internal.store.search.Search", c"store"),
        (c"project.src.utils.helper.foo", c"utils"),
        (c"project.src.components.Button.render", c"components"),
        (c"project.cmd.server.main", c"server"),
        (c"project.main.foo", c"main"),
        (c"project.cmd", c"cmd"),
        (c"standalone", c""),
        (c"", c""),
    ] {
        // SAFETY: Read the thread-local name before the next call.
        assert_eq!(
            unsafe { CStr::from_ptr(cbm_qn_to_package(key.as_ptr())) },
            want
        );
    }
}
#[test]
fn qn_to_top_package() {
    for (key, want) in [
        (c"project.internal.store.search.Search", c"internal"),
        (c"project.src.components.Button", c"src"),
        (c"project.cmd", c"cmd"),
        (c"standalone", c""),
    ] {
        // SAFETY: Read the thread-local name before the next call.
        assert_eq!(
            unsafe { CStr::from_ptr(cbm_qn_to_top_package(key.as_ptr())) },
            want
        );
    }
}
#[test]
fn is_test_file_path() {
    for (path, want) in [
        (c"internal/handler/handler.go", false),
        (c"src/__tests__/handler.test.ts", true),
        (c"src/test/java/com/example/Test.java", true),
        (c"tests/test_handler.py", true),
        (c"testdata/fixture.json", true),
        (c"", false),
    ] {
        // SAFETY: The path is static.
        assert_eq!(unsafe { cbm_is_test_file_path(path.as_ptr()) }, want);
    }
}
fn case(sensitive: bool, want: i32) {
    use crate::store_pattern_ffi::{
        Output, Params, cbm_store_search, cbm_store_search_free,
    };
    let s = Project::new(c"test");
    for name in ["FooBar", "foobar", "FOOBAR"] {
        s.node(c"Function", name, &format!("test.{name}"), None, None);
    }
    // SAFETY: All other filters are zero-valued integers, flags and null pointers.
    let p = Params {
        project: s.1.as_ptr(),
        name: c"foobar".as_ptr(),
        sensitive,
        min: -1,
        max: -1,
        ..unsafe { std::mem::zeroed() }
    };
    let mut out = Output::default();
    // SAFETY: The query borrows static fields. Free the owned rows after checking the first match.
    unsafe {
        assert_eq!(cbm_store_search(s.raw(), &p, &mut out), 0);
        assert_eq!(out.count, want);
        if sensitive {
            assert!(!out.rows.is_null());
            assert!(!(*out.rows).node.name.is_null());
            assert_eq!(CStr::from_ptr((*out.rows).node.name), c"foobar");
        }
        cbm_store_search_free(&mut out);
    }
}
#[test]
fn search_case_insensitive_default() {
    case(false, 3);
}
#[test]
fn search_case_sensitive_explicit() {
    case(true, 1);
}
use crate::store_doc_candidates_ffi::{
    Row, cbm_store_doc_candidates_for_path, cbm_store_doc_candidates_free,
    cbm_store_doc_candidates_get,
};
unsafe extern "C" {
    fn cbm_store_doc_candidates_replace(
        s: Store,
        p: Text,
        rows: *const Row,
        n: i32,
    ) -> i32;
}
fn candidate(
    section: &'static CStr,
    target: &'static CStr,
    rank: i32,
    score: f64,
    p: f64,
    evidence: Option<&'static CStr>,
) -> Row {
    Row {
        section: section.as_ptr(),
        target: target.as_ptr(),
        rank,
        score,
        p,
        evidence: evidence.map_or(null(), CStr::as_ptr),
    }
}
fn put(s: &TestStore, p: &CStr, rows: &[Row]) {
    // SAFETY: Candidate strings are static and the slice lives through replacement.
    assert_eq!(
        unsafe {
            cbm_store_doc_candidates_replace(
                s.0,
                p.as_ptr(),
                if rows.is_empty() {
                    null()
                } else {
                    rows.as_ptr()
                },
                rows.len() as i32,
            )
        },
        0
    );
}
struct Candidates(*mut Row, i32);
impl Drop for Candidates {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the result rows.
        unsafe { cbm_store_doc_candidates_free(self.0, self.1) }
    }
}
impl Candidates {
    fn rows(&self) -> &[Row] {
        if self.1 == 0 {
            return &[];
        }
        assert!(self.1 > 0 && !self.0.is_null());
        // SAFETY: The query published this number of rows until drop.
        unsafe { slice::from_raw_parts(self.0, self.1 as usize) }
    }
    fn sections(&self) -> Vec<&CStr> {
        self.rows()
            .iter()
            .map(|r| {
                // SAFETY: Each section belongs to its result row.
                unsafe { CStr::from_ptr(r.section) }
            })
            .collect()
    }
}
#[test]
fn doc_candidates_replace_and_get() {
    let s = TestStore::memory();
    let p = c"p";
    let q = c"q";
    let a = c"p.secA";
    let b = c"p.secB";
    let f = c"p.f1";
    let get = |project: &CStr,
               section: Option<&CStr>,
               target: Option<&CStr>,
               limit,
               expected| {
        let mut result = Candidates(null_mut(), -1);
        // SAFETY: The keys remain live during the call and the wrapper owns both outputs.
        assert_eq!(
            unsafe {
                cbm_store_doc_candidates_get(
                    s.0,
                    project.as_ptr(),
                    section.map_or(null(), CStr::as_ptr),
                    target.map_or(null(), CStr::as_ptr),
                    limit,
                    &mut result.0,
                    &mut result.1,
                )
            },
            expected
        );
        result
    };
    get(p, Some(a), None, 5, -2);
    let evidence = cr#"{"shared_terms":6,"name_tokens":1}"#;
    let rows = [
        candidate(
            a,
            c"p.f2",
            2,
            0.25,
            0.36,
            Some(cr#"{"shared_terms":3,"name_tokens":0}"#),
        ),
        candidate(a, f, 1, 0.45, 0.548, Some(evidence)),
        candidate(b, f, 1, 0.32, 0.42, Some(c"")),
    ];
    put(&s, p, &rows);
    put(
        &s,
        q,
        &[candidate(c"q.secA", c"q.f9", 1, 0.5, 0.548, Some(c""))],
    );
    {
        let result = get(p, Some(a), None, 5, 0);
        let got = result.rows();
        assert_eq!(got.len(), 2);
        // SAFETY: Result owns target and evidence strings until the end of this block.
        unsafe {
            assert_eq!(CStr::from_ptr(got[0].target), f);
            assert_eq!(got[0].rank, 1);
            assert_eq!(CStr::from_ptr(got[0].evidence), evidence);
            assert_eq!(CStr::from_ptr(got[1].target), c"p.f2");
        }
    }
    assert_eq!(get(p, None, Some(f), 5, 0).sections(), [a, b]);
    assert_eq!(get(p, None, Some(f), 1, 0).1, 1);
    put(&s, p, &rows[2..]);
    assert_eq!(get(p, Some(a), None, 5, 0).1, 0);
    assert_eq!(get(p, Some(b), None, 5, 0).1, 1);
    assert_eq!(get(q, Some(c"q.secA"), None, 5, 0).1, 1);
    put(&s, p, &[]);
    assert_eq!(get(p, None, Some(f), 5, 0).1, 0);
    get(p, None, None, 5, -1);
    get(p, Some(a), Some(f), 5, -1);
}
#[test]
fn doc_candidates_for_path_file_and_folders() {
    let raw = TestStore::memory();
    let path = c"pkg/mail/parse.py";
    let get = |s: &TestStore, path: &CStr, limit, expected| {
        let mut result = Candidates(null_mut(), -1);
        // SAFETY: The file path lives through lookup and results belong to the wrapper.
        assert_eq!(
            unsafe {
                cbm_store_doc_candidates_for_path(
                    s.0,
                    c"p".as_ptr(),
                    path.as_ptr(),
                    limit,
                    &mut result.0,
                    &mut result.1,
                )
            },
            expected
        );
        result
    };
    get(&raw, path, 5, -2);
    // SAFETY: Static project name and path.
    assert_eq!(
        unsafe {
            cbm_store_upsert_project(raw.0, c"p".as_ptr(), c"/tmp/p".as_ptr())
        },
        0
    );
    let s = Project(raw, c"p");
    let names = [
        c"p.pkg.mail.parse.__file__",
        c"p.pkg.mail.parse.parse_mail",
        c"p.pkg.mail",
        c"p.pkg",
        c"p.pkg.mailer",
        c"p.pk",
    ];
    for (i, file) in [path, path, c"pkg/mail", c"pkg", c"pkg/mailer", c"pk"]
        .into_iter()
        .enumerate()
    {
        let name = names[i].to_str().unwrap();
        s.node(
            match i {
                0 => c"File",
                1 => c"Function",
                _ => c"Folder",
            },
            name,
            name,
            Some(file),
            None,
        );
    }
    let rows = [
        (c"p.docs.a", 0, 0.5),
        (c"p.docs.b", 2, 0.7),
        (c"p.docs.c", 3, 0.3),
        (c"p.docs.d", 4, 0.9),
        (c"p.docs.e", 5, 0.9),
        (c"p.docs.f", 1, 0.95),
    ]
    .map(|(doc, i, p)| candidate(doc, names[i], 0, 0., p, None));
    put(&s.0, c"p", &rows);
    put(
        &s.0,
        c"q",
        &[candidate(c"q.docs.a", names[2], 0, 0., 0.99, None)],
    );
    assert_eq!(
        get(&s.0, path, 5, 0).sections(),
        [c"p.docs.b", c"p.docs.a", c"p.docs.c"]
    );
    assert_eq!(get(&s.0, path, 1, 0).1, 1);
    get(&s.0, c"", 5, -1);
}
