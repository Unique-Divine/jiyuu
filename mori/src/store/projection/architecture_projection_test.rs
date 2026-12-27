use super::{Options, cbm_now_ms, cbm_store_architecture_projection};
use crate::{
    store_api as api,
    store_fixture::*,
    store_rows::{Edge, Node, Text},
};
use serde_json::Value;
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::{null, null_mut},
};
const P: Text = c"projection".as_ptr();
type Store = *mut c_void;
unsafe extern "C" {
    fn cbm_store_insert_edge(s: Store, e: *const Edge) -> i64;
    fn cbm_free(class: i32, p: Store);
}
struct Graph(TestStore);
impl Graph {
    fn new() -> Self {
        let s = TestStore::memory();
        // SAFETY: Static project and root.
        assert_eq!(
            unsafe {
                cbm_store_upsert_project(s.0, P, c"/tmp/projection".as_ptr())
            },
            0
        );
        Self(s)
    }
    fn raw(&self) -> Store {
        self.0.0
    }
    fn node(&self, label: &CStr, qn: &str, file: &str, entry: bool) -> i64 {
        self.properties(
            label,
            qn,
            file,
            if entry {
                r#"{"is_entry_point":true}"#
            } else {
                "{}"
            },
        )
    }
    fn properties(
        &self,
        label: &CStr,
        qn: &str,
        file: &str,
        props: &str,
    ) -> i64 {
        let qn = CString::new(qn).unwrap();
        let path = CString::new(file).unwrap();
        let p = CString::new(props).unwrap();
        let row = Node {
            project: P,
            label: label.as_ptr(),
            name: qn.as_ptr(),
            qualified_name: qn.as_ptr(),
            file_path: path.as_ptr(),
            start_line: 10,
            end_line: 20,
            properties: p.as_ptr(),
            ..Default::default()
        };
        self.insert(&row)
    }
    fn insert(&self, row: &Node) -> i64 {
        // SAFETY: All fixture strings remain live through insertion.
        let id = unsafe { cbm_store_upsert_node(self.raw(), row) };
        assert!(id > 0);
        id
    }
    fn function(&self, qn: &str, file: &str, entry: bool) -> i64 {
        self.node(c"Function", qn, file, entry)
    }
    fn edge(&self, a: i64, b: i64, kind: &CStr) -> i64 {
        self.link(a, b, kind, None)
    }
    fn link(
        &self,
        source: i64,
        target: i64,
        kind: &CStr,
        value: Option<&str>,
    ) -> i64 {
        let props = value.map(|p| CString::new(p).unwrap());
        let e = Edge {
            project: P,
            id: 0,
            source,
            target,
            kind: kind.as_ptr(),
            props: props.as_ref().map_or(null(), |p| p.as_ptr()),
        };
        // SAFETY: The project and properties remain live until insertion finishes.
        let id = unsafe { cbm_store_insert_edge(self.raw(), &e) };
        assert!(id > 0);
        id
    }
    fn calls(&self, a: i64, b: i64) -> i64 {
        self.edge(a, b, c"CALLS")
    }
    fn run(
        &self,
        p: Text,
        opts: Option<&Options>,
        expected: i32,
    ) -> *mut c_char {
        let mut out = null_mut();
        // SAFETY: The test keeps all keys, options and optional callback state alive through projection.
        let rc = unsafe {
            cbm_store_architecture_projection(
                self.raw(),
                p,
                opts.map_or(null(), std::ptr::from_ref),
                &mut out,
            )
        };
        assert_eq!(rc, expected);
        assert_eq!(out.is_null(), rc != 0);
        out
    }
    fn read(&self, opts: Option<&Options>) -> Value {
        decode(self.run(P, opts, 0))
    }
    fn all(&self) -> Value {
        self.read(None)
    }
    fn with(&self, opts: Options) -> Value {
        self.read(Some(&opts))
    }
    fn packages(&self) {
        for qn in ["projection.a", "projection.b", "projection.c"] {
            self.node(c"Package", qn, "", false);
        }
    }
}
fn array(v: &Value) -> &[Value] {
    v.as_array().unwrap()
}
#[test]
fn projection_accounts_for_isolated_nodes_and_files() {
    let g = Graph::new();
    for (label, qn, path) in [
        (c"Project", "projection", ""),
        (c"Folder", "projection.folder", "folder"),
        (c"File", "projection.alone.c", "alone.c"),
        (c"Module", "projection.alone", "alone.c"),
        (c"Function", "projection.alone.work", "alone.c"),
        (c"File", "projection.notes.md", "notes.md"),
    ] {
        g.node(label, qn, path, false);
    }
    let d = g.all();
    for (key, n) in [
        ("nodes", 6),
        ("accounted_nodes", 4),
        ("structural_nodes", 2),
        ("files", 2),
    ] {
        assert_eq!(d["totals"][key], n);
    }
    assert_eq!(d["complete"], true);
    assert_eq!(array(&d["components"]).len(), 2);
    assert!(array(&d["dependencies"]).is_empty());
}
#[test]
fn projection_preserves_typed_edges_and_contiguous_paths() {
    let g = Graph::new();
    g.packages();
    let a = g.function("projection.a.start", "a.c", true);
    let b1 = g.function("projection.b.one", "b.c", false);
    let b2 = g.function("projection.b.two", "b.c", false);
    let c = g.function("projection.c.end", "c.c", false);
    let first = g.calls(a, b1);
    g.calls(b2, c);
    g.edge(b1, b2, c"CALL_REFERENCE");
    let opts = Options {
        entry: a,
        ..Default::default()
    };
    let d = g.with(opts);
    let paths = array(&d["paths"]);
    assert_eq!(paths.len(), 1);
    let p = &paths[0];
    assert_eq!(array(&p["nodes"]).len(), 2);
    assert_eq!(array(&p["edges"]).len(), 1);
    assert_eq!(p["nodes"][1]["id"], b1);
    assert_eq!(p["edges"][0]["id"], first);
    assert_eq!(array(&d["dependencies"]).len(), 2);
    g.calls(b1, b2);
    let d = g.with(opts);
    let nodes = array(&d["paths"][0]["nodes"]);
    assert_eq!(nodes.len(), 4);
    assert_eq!(nodes[3]["id"], c);
}
#[test]
fn projection_reports_dependency_cycles_without_fabricated_execution() {
    let g = Graph::new();
    g.packages();
    let a = g.function("projection.a.run", "a.c", true);
    let b = g.function("projection.b.run", "b.c", false);
    let c = g.function("projection.c.run", "c.c", false);
    g.edge(a, b, c"IMPORTS");
    g.edge(b, c, c"IMPLEMENTS");
    g.edge(c, a, c"USAGE");
    let d = g.all();
    assert_eq!(array(&d["cycles"]).len(), 1);
    assert_eq!(array(&d["cycles"][0]["component_ids"]).len(), 3);
    assert!(array(&d["paths"]).is_empty());
    let d = g.with(Options {
        components: 2,
        ..Default::default()
    });
    assert!(array(&d["cycles"]).is_empty());
    assert_eq!(d["totals"]["cycles"], 1);
    assert_eq!(d["limits"]["omitted_cycles"], 1);
}
#[test]
fn projection_graph_limits_abstain_instead_of_sampling() {
    let g = Graph::new();
    let a = g.function("projection.a", "a.c", true);
    let b = g.function("projection.b", "b.c", false);
    g.calls(a, b);
    g.calls(b, a);
    for (nodes, edges) in [(1, 0), (0, 1)] {
        let d = g.with(Options {
            nodes,
            edges,
            ..Default::default()
        });
        assert_eq!(d["status"], "limited");
        assert!(array(&d["components"]).is_empty());
        if nodes == 1 {
            assert_eq!(d["complete"], false);
            assert_eq!(d["totals"]["nodes"], 2);
        }
    }
}
#[test]
fn projection_cancellation_deadline_and_store_reuse() {
    unsafe extern "C" fn stop(_: Store) -> bool {
        true
    }
    let g = Graph::new();
    g.function("projection.a", "a.c", true);
    g.run(
        P,
        Some(&Options {
            cancel: Some(stop),
            ..Default::default()
        }),
        -3,
    );
    // SAFETY: The clock takes no arguments.
    let deadline = unsafe { cbm_now_ms() } - 1;
    g.run(
        P,
        Some(&Options {
            deadline,
            ..Default::default()
        }),
        -4,
    );
    g.all();
    assert!(g.0.sql(|db| db.is_autocommit()));
}
#[test]
fn projection_borrows_caller_transaction() {
    unsafe extern "C" fn cancel(ctx: Store) -> bool {
        // SAFETY: The caller lends the counter for this synchronous projection.
        let n = unsafe { &mut *ctx.cast::<i32>() };
        *n += 1;
        *n > 1
    }
    let g = Graph::new();
    g.0.sql(|db| db.execute_batch("BEGIN").unwrap());
    g.function("projection.a", "a.c", true);
    let mut n = 0i32;
    g.run(
        P,
        Some(&Options {
            cancel: Some(cancel),
            context: std::ptr::from_mut(&mut n).cast(),
            ..Default::default()
        }),
        -3,
    );
    assert!(!g.0.sql(|db| db.is_autocommit()));
    assert_eq!(g.all()["totals"]["nodes"], 1);
    g.0.sql(|db| {
        assert!(!db.is_autocommit());
        db.execute_batch("ROLLBACK").unwrap();
    });
    // SAFETY: The store and project are live.
    assert_eq!(unsafe { api::count_nodes(g.raw(), P) }, 0);
}
#[test]
fn projection_display_caps_preserve_total_accounting() {
    let g = Graph::new();
    for f in ["a.c", "b.c", "c.c"] {
        g.node(c"File", &format!("projection.{f}"), f, false);
    }
    let d = g.with(Options {
        components: 1,
        ..Default::default()
    });
    assert_eq!(array(&d["components"]).len(), 1);
    assert_eq!(d["totals"]["components"], 3);
    assert_eq!(d["totals"]["accounted_nodes"], 3);
    assert_eq!(d["limits"]["omitted_components"], 2);
    assert_eq!(d["complete"], false);
}
#[test]
fn projection_unknown_project_and_empty_project() {
    let g = Graph::new();
    g.run(c"absent".as_ptr(), None, -2);
    let empty = || {
        let d = g.all();
        assert_eq!(d["complete"], true);
        assert!(array(&d["components"]).is_empty());
        d
    };
    empty();
    g.node(c"Project", "projection", "", false);
    g.node(c"Folder", "projection.folder", "folder", false);
    assert_eq!(empty()["totals"]["structural_nodes"], 2);
}
#[test]
fn projection_paths_depth_cap_is_explicit() {
    let g = Graph::new();
    let mut prev = 0;
    for i in 0..5 {
        let id = g.function(&format!("projection.n{i}"), "chain.c", i == 0);
        if i != 0 {
            g.calls(prev, id);
        }
        prev = id;
    }
    let d = g.with(Options {
        depth: 2,
        ..Default::default()
    });
    assert_eq!(d["limits"]["paths_truncated"], true);
    assert_eq!(array(&d["paths"][0]["edges"]).len(), 2);
}
#[test]
fn projection_channel_relationships_are_typed_not_fake_calls() {
    let g = Graph::new();
    let a = g.function("projection.producer", "send.c", true);
    let b = g.function("projection.consumer", "receive.c", false);
    let channel = g.node(c"Channel", "projection.orders", "", false);
    g.edge(a, channel, c"EMITS");
    g.edge(b, channel, c"LISTENS_ON");
    g.edge(a, b, c"DATA_FLOWS");
    g.edge(a, b, c"SIMILAR_TO");
    let d = g.all();
    assert_eq!(array(&d["dependencies"]).len(), 3);
    assert!(array(&d["paths"]).is_empty());
    assert_eq!(d["totals"]["unmodeled_edges"], 1);
}
#[test]
fn projection_test_callers_cannot_absorb_source_components() {
    let g = Graph::new();
    g.node(c"Module", "projection.store", "src/store.c", false);
    let prod = g.function("projection.store.read", "src/store.c", false);
    for i in 0..2 {
        let module = format!("projection.test{i}");
        let path = format!("tests/check{i}.c");
        g.node(c"Module", &module, &path, false);
        for j in 0..3 {
            g.calls(
                g.function(&format!("{module}.check{j}"), &path, false),
                prod,
            );
        }
    }
    let d = g.all();
    let parts = array(&d["components"]);
    assert_eq!(parts.len(), 3);
    let mut count = 0;
    for p in parts {
        if p["role"] == "non_test" {
            count += 1;
            assert_eq!(p["member_count"], 2);
        } else {
            assert_eq!(p["member_count"], 4);
        }
    }
    assert_eq!(count, 1);
    assert_eq!(d["totals"]["accounted_nodes"], 10);
}
#[test]
fn projection_indexed_embedded_test_has_separate_membership() {
    let g = Graph::new();
    let ty = g.node(c"Class", "projection.Store", "src/store.rs", false);
    let method =
        g.node(c"Method", "projection.Store.read", "src/store.rs", false);
    let id = g.insert(&Node {
        project: P,
        label: c"Method".as_ptr(),
        name: c"embedded_check".as_ptr(),
        qualified_name: c"projection.Store.embedded_check".as_ptr(),
        file_path: c"src/store.rs".as_ptr(),
        properties: cr#"{"is_test":true}"#.as_ptr(),
        ..Default::default()
    });
    g.edge(ty, method, c"DEFINES_METHOD");
    g.edge(ty, id, c"DEFINES_METHOD");
    g.calls(id, method);
    let d = g.all();
    let parts = array(&d["components"]);
    assert_eq!(parts.len(), 2);
    let test = parts.iter().find(|p| p["role"] == "test").unwrap();
    assert_eq!(test["member_count"], 1);
    assert_eq!(test["role_basis"], "indexed_is_test");
}
#[test]
fn projection_shallow_leaves_do_not_hide_deeper_behavior() {
    let g = Graph::new();
    let entry = g.function("projection.main", "main.c", true);
    for i in 0..13 {
        g.calls(
            entry,
            g.function(&format!("projection.utility{i}"), "utility.c", false),
        );
    }
    let a = g.function("projection.dispatch", "dispatch.c", false);
    let b = g.function("projection.query", "query.c", false);
    let end = g.function("projection.persist", "store.c", false);
    g.calls(entry, a);
    g.calls(a, b);
    g.calls(b, end);
    let d = g.with(Options {
        entry,
        ..Default::default()
    });
    let paths = array(&d["paths"]);
    assert_eq!(paths.len(), 12);
    assert_eq!(array(&paths[0]["edges"]).len(), 3);
    assert_eq!(paths[0]["nodes"][3]["id"], end);
    assert_eq!(d["limits"]["paths_truncated"], true);
}
#[test]
fn projection_behavior_preserves_first_hop_diversity() {
    let g = Graph::new();
    let entry = g.function("projection.main", "main.c", true);
    let [a, a1, a2, b, b1] = ["a", "a1", "a2", "b", "b1"].map(|n| {
        g.function(
            &format!("projection.{n}"),
            if n.starts_with('a') { "a.c" } else { "b.c" },
            false,
        )
    });
    for (x, y) in [(entry, a), (a, a1), (a, a2), (entry, b), (b, b1)] {
        g.calls(x, y);
    }
    let d = g.with(Options {
        entry,
        paths: 2,
        ..Default::default()
    });
    let paths = array(&d["paths"]);
    assert_eq!(paths.len(), 2);
    let mut hops =
        [0, 1].map(|i: usize| paths[i]["nodes"][1]["id"].as_i64().unwrap());
    hops.sort();
    assert_eq!(hops, [a, b]);
}
#[test]
fn projection_corridor_preserves_joins_cycles_and_callsite_evidence() {
    let g = Graph::new();
    let entry = g.function("projection.a", "src/api/main.c", true);
    let b = g.function("projection.b", "src/engine/b.c", false);
    let c = g.function("projection.c", "src/engine/c.c", false);
    let target = g.function("projection.d", "src/store/d.c", false);
    let ignored = g.function("projection.callback", "src/events/e.c", false);
    let ab=g.link(entry,b,c"CALLS",Some(r#"{"line":42,"strategy":"lsp_direct","confidence":0.95,"candidates":1}"#));
    for (x, y) in [(entry, c), (b, target), (c, target), (b, c), (c, b)] {
        g.calls(x, y);
    }
    g.edge(entry, ignored, c"CALL_REFERENCE");
    g.edge(ignored, target, c"EMITS");
    let opts = Options {
        entry,
        target,
        depth: 4,
        ..Default::default()
    };
    let d = g.with(opts);
    let v = &d["behavior"];
    assert_eq!(v["complete"], true);
    assert_eq!(v["reachable"], true);
    assert_eq!(array(&v["nodes"]).len(), 4);
    let edges = array(&v["edges"]);
    assert_eq!(edges.len(), 6);
    assert_eq!(edges.iter().filter(|e| e["target_id"] == target).count(), 2);
    let e = edges.iter().find(|e| e["id"] == ab).unwrap();
    assert_eq!(e["callsite"]["line"], 42);
    assert_eq!(e["callsite"]["file_path"], "src/api/main.c");
    assert_eq!(e["resolution"]["strategy"], "lsp_direct");
    assert_eq!(e["resolution"]["candidates"], 1);
    assert_eq!(array(&v["cycles"]).len(), 1);
    assert_eq!(array(&v["cycles"][0]["node_ids"]).len(), 2);
    let paths = array(&d["paths"]);
    assert!(paths.len() >= 2);
    for path in paths {
        let nodes = array(&path["nodes"]);
        let edges = array(&path["edges"]);
        assert_eq!(nodes.len(), edges.len() + 1);
        assert_eq!(nodes[0]["id"], entry);
        assert_eq!(nodes.last().unwrap()["id"], target);
        assert!(edges.len() <= 4);
        for (pair, e) in nodes.windows(2).zip(edges) {
            assert_eq!(e["source_id"], pair[0]["id"]);
            assert_eq!(e["target_id"], pair[1]["id"]);
        }
    }
    let d = g.with(Options {
        target: ignored,
        ..opts
    });
    let v = &d["behavior"];
    assert_eq!(v["reachable"], false);
    assert_eq!(v["corridor_complete"], true);
    assert!(array(&v["nodes"]).is_empty());
    assert!(array(&d["paths"]).is_empty());
}
fn three() -> (Graph, i64, i64, i64) {
    let g = Graph::new();
    let a = g.function("projection.a", "a.c", true);
    let b = g.function("projection.b", "b.c", false);
    let d = g.function("projection.d", "d.c", false);
    (g, a, b, d)
}
#[test]
fn projection_corridor_caps_abstain_without_hiding_joins() {
    let (g, entry, b, target) = three();
    g.calls(entry, b);
    g.calls(b, target);
    let opts = Options {
        entry,
        target,
        corridor_nodes: 2,
        ..Default::default()
    };
    let d = g.with(opts);
    let v = &d["behavior"];
    assert_eq!(v["complete"], false);
    assert_eq!(v["corridor_complete"], false);
    assert_eq!(v["totals"]["corridor_nodes"], 3);
    for table in [&v["nodes"], &v["edges"], &d["paths"]] {
        assert!(array(table).is_empty());
    }
    let d = g.with(Options {
        target: 0,
        targets: 1,
        ..opts
    });
    let v = &d["behavior"];
    assert_eq!(array(&v["reachable_targets"]).len(), 1);
    assert_eq!(v["totals"]["omitted_targets"], 1);
    assert_eq!(v["complete"], false);
}
#[test]
fn projection_overview_accounts_for_components_beyond_legacy_cap() {
    let g = Graph::new();
    for i in 0..300 {
        g.node(
            c"File",
            &format!("projection.part{i}"),
            &format!("packages/part{i}/file.c"),
            false,
        );
    }
    let entry = g.function("projection.entry", "src/main.c", true);
    let target = g.function("projection.target", "src/service.c", false);
    g.calls(entry, target);
    let opts = Options {
        entry,
        components: 1,
        ..Default::default()
    };
    let d = g.with(opts);
    let o = &d["overview"];
    assert_eq!(o["complete"], true);
    assert_eq!(array(&d["components"]).len(), 1);
    assert_eq!(array(&o["components"]).len(), 302);
    let groups = array(&o["groups"]);
    assert!(groups.len() <= 64);
    assert_eq!(o["grouping_depth"], 1);
    assert_eq!(
        groups
            .iter()
            .map(|x| array(&x["component_ids"]).len())
            .sum::<usize>(),
        302
    );
    assert_eq!(
        groups
            .iter()
            .map(|x| x["member_count"].as_i64().unwrap())
            .sum::<i64>(),
        302
    );
    let stable = d["behavior"]["reachable_targets"][0]["group_id"]
        .as_str()
        .unwrap();
    let d = g.with(Options { target, ..opts });
    assert_eq!(d["behavior"]["reachable_targets"][0]["group_id"], stable);
    assert_eq!(array(&d["overview"]["components"]).len(), 302);
}
#[test]
fn projection_aggregate_cycle_does_not_invent_symbol_cycle() {
    let g = Graph::new();
    let entry = g.function("projection.a", "src/api/a.c", true);
    let b = g.function("projection.b", "src/store/b.c", false);
    let target = g.function("projection.c", "src/api/c.c", false);
    g.calls(entry, b);
    g.calls(b, target);
    let d = g.with(Options {
        entry,
        target,
        ..Default::default()
    });
    for name in ["groups", "connections"] {
        assert_eq!(array(&d["overview"][name]).len(), 2);
    }
    assert!(array(&d["behavior"]["cycles"]).is_empty());
}
#[test]
fn projection_provenance_budget_counts_utf8_bytes() {
    let (g, entry, b, target) = three();
    let props = format!(
        r#"{{"line":42,"strategy":"unique_name","ignored":"{}"}}"#,
        "é".repeat(9000)
    );
    assert!(props.len() > 16384);
    let big = g.link(entry, b, c"CALLS", Some(&props));
    let small = g.link(b, target, c"CALLS", Some(r#"{"line":24}"#));
    let d = g.with(Options {
        entry,
        target,
        ..Default::default()
    });
    let edges = array(&d["behavior"]["edges"]);
    assert_eq!(edges.len(), 2);
    for e in edges {
        if e["id"] == big {
            assert!(
                e.get("callsite").is_none() && e.get("resolution").is_none()
            );
        } else {
            assert_eq!(e["id"], small);
            assert_eq!(e["callsite"]["line"], 24);
        }
    }
}
#[test]
fn projection_example_budgets_preserve_full_aggregate_counts() {
    let g = Graph::new();
    g.node(c"Package", "projection.a", "a.c", false);
    g.node(c"Package", "projection.b", "b.c", false);
    for i in 0..5 {
        let a = g.function(&format!("projection.a.caller{i}"), "a.c", i == 0);
        let b = g.function(&format!("projection.b.callee{i}"), "b.c", false);
        g.calls(a, b);
    }
    let d = g.all();
    assert_eq!(array(&d["components"]).len(), 2);
    assert_eq!(array(&d["dependencies"]).len(), 1);
    let o = &d["overview"];
    assert_eq!(o["complete"], true);
    assert_eq!(array(&o["components"]).len(), 2);
    assert_eq!(array(&o["groups"]).len(), 1);
    for part in array(&o["components"]) {
        assert_eq!(part["member_count"], 6);
        assert_eq!(array(&part["representatives"]).len(), 1);
        assert_eq!(part["omitted_members"], 5);
    }
    let group = &o["groups"][0];
    assert_eq!(array(&group["component_ids"]).len(), 2);
    assert_eq!(group["member_count"], 12);
    assert_eq!(array(&group["representatives"]).len(), 1);
    assert_eq!(group["omitted_representatives"], 1);
    for e in [&d["dependencies"][0], &o["connections"][0]] {
        assert_eq!(e["count"], 5);
        assert_eq!(array(&e["witnesses"]).len(), 1);
        assert_eq!(e["omitted_witnesses"], 4);
    }
}
fn contracts(v: &Value, symbol: i64, call: i64, counts: &mut [usize; 2]) {
    match v {
        Value::Object(map) => {
            if map.contains_key("qualified_name") && v["id"] == symbol {
                counts[0] += 1;
                assert_eq!(v["signature"], "save(value: Value) -> Result");
                assert_eq!(v["return_type"], "Result");
                let p = &v["parameters"];
                assert_eq!(p["count"], 1);
                assert_eq!(p["names"][0], "value");
                assert_eq!(p["types"][0], "Value");
            }
            if (map.contains_key("source_id") && v["id"] == call)
                || v["edge_id"] == call
            {
                counts[1] += 1;
                let args = array(&v["arguments"]);
                assert_eq!(args.len(), 1);
                let arg = &args[0];
                assert_eq!(arg["i"], 7);
                assert_eq!(arg["e"], r#"input["key"]"#);
                assert_eq!(arg["v"], "line\nvalue");
                assert!(arg.get("keyword").is_none());
                assert_eq!(v["argument_limit"], 8);
                assert_eq!(v["arguments_complete"], false);
                assert_eq!(v["callsite"]["line"], 42);
            }
            for child in map.values() {
                contracts(child, symbol, call, counts);
            }
        }
        Value::Array(items) => {
            for child in items {
                contracts(child, symbol, call, counts);
            }
        }
        _ => {}
    }
}
fn evidence(entry: i64, target: i64) -> Options {
    Options {
        entry,
        target,
        evidence: true,
        ..Default::default()
    }
}
#[test]
fn projection_behavior_evidence_is_opt_in_and_shared_across_surfaces() {
    use rusqlite::ffi;
    use std::cell::Cell;
    unsafe extern "C" fn trace(
        kind: u32,
        ctx: Store,
        stmt: Store,
        _detail: Store,
    ) -> i32 {
        // SAFETY: SQLite supplies a live statement and the caller lends a counter until the hook is cleared.
        unsafe {
            if kind == ffi::SQLITE_TRACE_STMT {
                let sql = ffi::sqlite3_sql(stmt.cast());
                if !sql.is_null()
                    && CStr::from_ptr(sql)
                        .to_string_lossy()
                        .contains("FROM nodes WHERE id=?1")
                {
                    let count = &*ctx.cast::<Cell<i32>>();
                    count.set(count.get() + 1);
                }
            }
        }
        0
    }
    let queries = Cell::new(0i32);
    let g = Graph::new();
    for name in ["projection.a", "projection.b"] {
        g.node(c"Package", name, "", false);
    }
    let entry = g.function("projection.a.start", "src/api/start.c", true);
    let target=g.properties(c"Function","projection.b.save","src/store/save.c",r#"{"signature":"save(value: Value) -> Result","return_type":"Result","param_names":["value"],"param_types":["Value"],"param_count":1}"#);
    let id=g.link(entry,target,c"CALLS",Some(r#"{"line":42,"args":[{"i":7,"e":"input[\"key\"]","v":"line\nvalue","keyword":"value"}]}"#));
    // SAFETY: The graph closes before the counter is dropped on all paths.
    let db = unsafe { api::get_db(g.raw()) };
    // SAFETY: The callback borrows the counter on this connection only.
    unsafe {
        ffi::sqlite3_trace_v2(
            db,
            ffi::SQLITE_TRACE_STMT,
            Some(trace),
            std::ptr::from_ref(&queries).cast_mut().cast(),
        );
    }
    let plain = || {
        g.with(Options {
            entry,
            target,
            ..Default::default()
        })
        .to_string()
    };
    let text = plain();
    for field in [
        "signature",
        "return_type",
        "parameters",
        "arguments",
        "argument_limit",
    ] {
        assert!(!text.contains(&format!("\"{field}\"")));
    }
    assert_eq!(queries.get(), 0);
    let d = g.with(evidence(entry, target));
    let mut counts = [0; 2];
    contracts(&d, target, id, &mut counts);
    assert!(counts[0] >= 3 && counts[1] >= 4);
    assert!((1..=4).contains(&queries.replace(0)));
    let text = plain();
    assert!(
        !text.contains("\"return_type\"") && !text.contains("\"arguments\"")
    );
    assert_eq!(queries.get(), 0);
    // SAFETY: Clear the hook on the same connection.
    unsafe {
        ffi::sqlite3_trace_v2(db, 0, None, null_mut());
    }
}
#[test]
fn projection_argument_validation_keeps_exact_edge_and_callsite_identity() {
    let g = Graph::new();
    let a = g.function("projection.a", "a.c", true);
    let b = g.function("projection.b", "b.c", false);
    let target = g.function("projection.target", "target.c", false);
    g.calls(a, b);
    let first=g.link(a,target,c"CALLS",Some(r#"{"line":42,"args":[{"i":0,"e":"first","v":"exact"},{"i":-1,"e":"negative"},{"i":2},{"i":3,"e":42},{"i":4,"e":"keep","v":false},{"i":5,"e":"actual"},{"i":6.5,"e":"float"},{"i":7,"e":"last"},{"i":8,"e":"ninth"}]}"#));
    let second = g.link(
        b,
        target,
        c"CALLS",
        Some(r#"{"line":84,"args":[{"i":0,"e":"different"}]}"#),
    );
    let d = g.with(evidence(a, target));
    let mut seen = 0;
    for e in array(&d["behavior"]["edges"]) {
        if e["id"] == first {
            seen += 1;
            let args = array(&e["arguments"]);
            assert_eq!(args.len(), 4);
            for (arg, i) in args.iter().zip([0, 4, 5, 7]) {
                assert_eq!(arg["i"], i);
            }
            assert!(args[1].get("v").is_none());
            assert_eq!(args[3]["e"], "last");
            assert_eq!(e["callsite"]["line"], 42);
        } else if e["id"] == second {
            seen += 1;
            let args = array(&e["arguments"]);
            assert_eq!(args.len(), 1);
            assert_eq!(args[0]["e"], "different");
            assert_eq!(e["callsite"]["line"], 84);
            assert_eq!(e["callsite"]["file_path"], "b.c");
        }
    }
    assert_eq!(seen, 2);
    assert!(!d.to_string().contains("ninth"));
}
#[test]
fn projection_missing_corrupt_and_noncall_arguments_remain_unknown() {
    for (i, props) in [
        "{}",
        r#"{"args":"corrupt"}"#,
        r#"{"args":null}"#,
        r#"{"args":{}}"#,
        r#"{"args":[]}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let g = Graph::new();
        let a = g.function("projection.a", "a.c", true);
        let b=g.properties(c"Function","projection.b","b.c",r#"{"signature":42,"return_type":"Known","param_count":1,"param_names":["x"],"param_types":[false]}"#);
        g.link(a, b, c"CALLS", Some(props));
        let d = g.with(evidence(a, b));
        let e = &d["behavior"]["edges"][0];
        if i == 4 {
            assert!(array(&e["arguments"]).is_empty());
            assert_eq!(e["arguments_complete"], false);
        } else {
            assert!(e.get("arguments").is_none());
        }
        let text = d.to_string();
        assert!(
            !text.contains("\"signature\"") && !text.contains("\"parameters\"")
        );
    }
    let g = Graph::new();
    let a = g.function("projection.a", "a.c", true);
    let b = g.function("projection.b", "b.c", false);
    g.link(
        a,
        b,
        c"HTTP_CALLS",
        Some(r#"{"args":[{"i":0,"e":"not_a_CALLS_property"}]}"#),
    );
    assert!(!g.with(evidence(a, b)).to_string().contains("\"arguments\""));
}
#[test]
fn projection_oversized_evidence_is_omitted_without_truncating_values() {
    let g = Graph::new();
    let a = g.function("projection.a", "a.c", true);
    let b = g.properties(
        c"Function",
        "projection.b",
        "b.c",
        &format!(
            r#"{{"signature":"{}","return_type":"Preserved"}}"#,
            "s".repeat(4097)
        ),
    );
    let expr = "e".repeat(1025);
    g.link(a,b,c"CALLS",Some(&format!(r#"{{"args":[{{"i":0,"e":"{expr}"}},{{"i":1,"e":"kept","v":"{expr}"}}]}}"#)));
    let d = g.with(evidence(a, b));
    assert!(!d.to_string().contains("\"signature\""));
    let e = &d["behavior"]["edges"][0];
    let args = array(&e["arguments"]);
    assert_eq!(args.len(), 1);
    assert_eq!(args[0]["i"], 1);
    assert_eq!(args[0]["e"], "kept");
    assert!(args[0].get("v").is_none());
    assert_eq!(e["arguments_complete"], false);
}
#[test]
fn projection_repeated_behavior_evidence_preserves_base_graph_under_budget() {
    let g = Graph::new();
    let signature = "s".repeat(4096);
    let expression = "e".repeat(1024);
    let props = format!(
        r#"{{"signature":"{signature}","return_type":"Result","is_entry_point":true}}"#
    );
    let args = format!(r#"{{"line":42,"args":[{{"i":0,"e":"{expression}"}}]}}"#);
    let nodes = (0..80)
        .map(|i| {
            let pkg = format!("projection.package{i:02}");
            g.node(c"Package", &pkg, "", false);
            g.properties(
                c"Function",
                &format!("{pkg}.function"),
                &format!("src/package{i:02}/function.c"),
                &props,
            )
        })
        .collect::<Vec<_>>();
    for &from in &nodes {
        for &to in &nodes {
            if from != to {
                g.link(from, to, c"CALLS", Some(&args));
            }
        }
    }
    let opts = Options {
        entry: nodes[0],
        target: nodes[1],
        depth: 1,
        paths: 1,
        ..Default::default()
    };
    let base = g.with(opts);
    assert_eq!(array(&base["components"]).len(), 80);
    let d = g.with(Options {
        evidence: true,
        ..opts
    });
    for key in ["components", "dependencies", "entrypoints", "paths"] {
        assert_eq!(array(&d[key]).len(), array(&base[key]).len());
    }
    assert_eq!(
        d["totals"]["accounted_nodes"],
        base["totals"]["accounted_nodes"]
    );
    assert!(!d.to_string().contains(BUDGET));
    let path = &d["paths"][0];
    assert_eq!(path["nodes"][0]["signature"], signature);
    assert_eq!(path["edges"][0]["arguments"][0]["e"], expression);
}
const BUDGET: &str = "The architecture response exceeded its memory budget";
#[test]
fn projection_singleton_scc_response_budget() {
    let g = Graph(TestStore::memory());
    let p = c"srv-workstation-realu-jiyuu-store-port-ctxcat";
    // SAFETY: Store owns the inserted project and the inputs are static.
    assert_eq!(
        unsafe {
            cbm_store_upsert_project(
                g.raw(),
                p.as_ptr(),
                c"/tmp/ctxcat".as_ptr(),
            )
        },
        0
    );
    let project = p.to_str().unwrap();
    let mut loaded = 0;
    for (nodes, edges, ready) in [
        (90000, 950, true),
        (99000, 0, true),
        (99000, 950, false),
        (99000, 1150, false),
        (99013, 847, true),
        (99014, 847, true),
        (99015, 847, false),
        (99016, 847, false),
    ] {
        g.0.sql(|db|db.execute_batch(&format!("DELETE FROM edges;
WITH RECURSIVE seq(i) AS (SELECT {loaded} WHERE {loaded} < {nodes} UNION ALL SELECT i+1 FROM seq WHERE i+1 < {nodes})
INSERT INTO nodes(id,project,label,name,qualified_name,file_path)
SELECT i+145,'{project}','Class','Part',printf('{project}.area%d.x%d.Part',i%8,i),printf('src/area%d/x%d.py',i%8,i) FROM seq;
WITH RECURSIVE seq(j) AS (SELECT 0 UNION ALL SELECT j+1 FROM seq WHERE j+1 < {edges})
INSERT INTO edges(project,source_id,target_id,type) SELECT '{project}',145+j%100,245+j/100,'INHERITS' FROM seq WHERE j < {edges};")).unwrap());
        loaded = nodes;
        // SAFETY: The monotonic clock has no arguments.
        let deadline = unsafe { cbm_now_ms() } + 60000;
        let out = g.run(
            p.as_ptr(),
            Some(&Options {
                deadline,
                ..Default::default()
            }),
            0,
        );
        let d = decode(out);
        assert_eq!(
            d["status"],
            if ready { "ready" } else { "limited" },
            "{nodes} / {edges}"
        );
        assert_eq!(d["totals"]["components"], if ready { nodes } else { 0 });
        assert_eq!(d["totals"]["dependencies"], if ready { edges } else { 0 });
        if !ready {
            assert!(d.to_string().contains(BUDGET));
            assert!(array(&d["components"]).is_empty());
            assert!(array(&d["dependencies"]).is_empty());
        }
    }
}
fn decode(out: *mut c_char) -> Value {
    // SAFETY: Successful calls return a terminated OTHER allocation. Parse before freeing it.
    unsafe {
        let result = serde_json::from_slice(CStr::from_ptr(out).to_bytes());
        cbm_free(0, out.cast());
        result.unwrap()
    }
}
unsafe extern "C" {
    fn cbm_store_begin(s: Store) -> i32;
    fn cbm_store_commit(s: Store) -> i32;
}
#[test]
fn projection_many_small_components_stay_within_response_budget() {
    let g = Graph::new();
    let pad = "x".repeat(160);
    // SAFETY: The store lives throughout the transaction.
    assert_eq!(unsafe { cbm_store_begin(g.raw()) }, 0);
    for i in 0..14000 {
        let area = i % 8;
        g.node(
            c"Class",
            &format!("projection.area{area}.{pad}{i:05}.Part"),
            &format!("src/area{area}/{}{i:05}.py", &pad[..120]),
            false,
        );
    }
    for i in 0..20 {
        g.node(
            c"Class",
            &format!("projection.late.Part{i:02}"),
            &format!("late/part{i:02}.py"),
            false,
        );
    }
    // SAFETY: Commit on the same connection.
    assert_eq!(unsafe { cbm_store_commit(g.raw()) }, 0);
    let out = g.run(P, None, 0);
    // SAFETY: The output is live until decode.
    let text = unsafe { CStr::from_ptr(out) }.to_str().unwrap();
    assert!(!text.contains("exceeded its memory budget"));
    assert!(text.len() < 8 * 1024 * 1024);
    let d = decode(out);
    assert_eq!(d["status"], "ready");
    assert_eq!(d["totals"]["components"], 14020);
    let displayed = array(&d["components"]);
    assert_eq!(displayed.len(), 256);
    let o = &d["overview"];
    let listed = array(&o["components"]);
    assert_eq!(listed.len(), 4096);
    assert_eq!(o["complete"], false);
    assert_eq!(o["limits"]["omitted_component_entries"], 14020 - 4096);
    assert_eq!(o["totals"]["components"], 14020);
    for part in displayed {
        assert!(listed.iter().any(|item| item["id"] == part["id"]));
    }
    let mut membership = 0;
    let mut members = 0;
    for group in array(&o["groups"]) {
        let ids = array(&group["component_ids"]);
        membership += ids.len();
        members += group["member_count"].as_i64().unwrap();
        let mut shown = 0;
        for item in listed.iter().filter(|item| item["group_id"] == group["id"])
        {
            assert_eq!(item["id"], ids[shown]);
            shown += 1;
        }
        assert!(shown >= ids.len().min(16));
        if group["label"] == "late" {
            assert_eq!(shown, 16);
        }
    }
    assert_eq!(membership, 14020);
    assert_eq!(members, 14020);
}
#[test]
fn projection_python_test_files_follow_name_conventions() {
    let g = Graph::new();
    let tests = [
        (c"Class", "projection.app.tests.ViewTests", "app/tests.py"),
        (
            c"Function",
            "projection.app.models_test.check",
            "app/models_test.py",
        ),
        (
            c"Function",
            "projection.app.conftest.fixture",
            "app/conftest.py",
        ),
        (c"Function", "projection.check", "test/check.c"),
        (
            c"Function",
            "projection.test.helpers.build",
            "test/helpers.py",
        ),
    ];
    for (label, qn, path) in tests {
        g.node(label, qn, path, false);
    }
    g.function("projection.app.views.index", "app/views.py", false);
    let client = g.node(
        c"Class",
        "projection.django.test.client.Client",
        "django/test/client.py",
        false,
    );
    let get = g.insert(&Node {
        project: P,
        label: c"Method".as_ptr(),
        name: c"get".as_ptr(),
        qualified_name: c"projection.django.test.client.Client.get".as_ptr(),
        file_path: c"django/test/client.py".as_ptr(),
        properties: cr#"{"is_test":true}"#.as_ptr(),
        ..Default::default()
    });
    g.edge(client, get, c"DEFINES_METHOD");
    let d = g.all();
    let parts = array(&d["components"]);
    assert_eq!(parts.len(), 7);
    let part = |name: &str| {
        parts
            .iter()
            .find(|p| p["representatives"][0]["qualified_name"] == name)
            .unwrap()
    };
    for (_, qn, _) in tests {
        assert_eq!(part(qn)["role"], "test");
        assert_eq!(part(qn)["role_basis"], "test_path_convention");
    }
    assert_eq!(part("projection.app.views.index")["role"], "non_test");
    let api = part("projection.django.test.client.Client");
    assert_eq!(api["role"], "non_test");
    assert_eq!(api["member_count"], 2);
}
#[test]
fn projection_route_handlers_are_entry_points() {
    let g = Graph::new();
    let route = g.node(c"Route", "projection.__route__GET__/orders", "", false);
    let view = g.node(
        c"Function",
        "projection.shop.views.orders",
        "shop/views.py",
        false,
    );
    let method = g.node(
        c"Method",
        "projection.shop.api.Orders.get",
        "shop/api.py",
        false,
    );
    let fixture = g.node(
        c"Function",
        "projection.tests.urls.orders",
        "tests/urls.py",
        false,
    );
    let query = g.node(
        c"Function",
        "projection.shop.query.orders",
        "shop/query.py",
        false,
    );
    g.node(
        c"Function",
        "projection.shop.views.unrouted",
        "shop/views.py",
        false,
    );
    let cart_route =
        g.node(c"Route", "projection.__route__GET__/cart", "", false);
    let urls = g.node(
        c"Function",
        "projection.shop.urls.register",
        "shop/urls.py",
        false,
    );
    let cart = g.node(
        c"Function",
        "projection.shop.views.cart",
        "shop/views.py",
        false,
    );
    let probe_route =
        g.node(c"Route", "projection.__route__GET__/probe", "", false);
    let probe = g.node(
        c"Method",
        "projection.tests.test_views.Tests.test_probe",
        "tests/test_views.py",
        false,
    );
    let text = g.node(
        c"Method",
        "projection.shop.models.Order.text",
        "shop/models.py",
        false,
    );
    /* Created last, so only the ranking can put the indexed entry first. */
    let launcher =
        g.node(c"Function", "projection.manage.main", "manage.py", true);
    let setup =
        g.node(c"Function", "projection.manage.setup", "manage.py", false);
    g.edge(view, route, c"HANDLES");
    g.edge(method, route, c"HANDLES");
    g.edge(fixture, route, c"HANDLES");
    g.edge(view, query, c"CALLS");
    g.edge(urls, cart_route, c"CALLS");
    g.edge(cart, cart_route, c"HANDLES");
    g.edge(probe, probe_route, c"CALLS");
    g.edge(text, probe_route, c"HANDLES");
    g.edge(launcher, setup, c"CALLS");
    let d = g.all();
    let entries = array(&d["entrypoints"]);
    assert_eq!(entries.len(), 4);
    for (row, id) in entries.iter().zip([launcher, view, method, cart]) {
        assert_eq!(row["id"], id);
    }
    assert_eq!(d["totals"]["entrypoints"], 4);
    let paths = array(&d["paths"]);
    assert_eq!(paths.len(), 2);
    assert_eq!(paths[0]["entrypoint_id"], launcher);
    assert_eq!(paths[1]["entrypoint_id"], view);
    assert_eq!(paths[1]["nodes"][1]["id"], query);
}
unsafe extern "C" {
    fn cbm_mem_class_reset_peaks();
    fn cbm_mem_class_peak_bytes(class: i32) -> usize;
    fn cbm_mem_class_live_blocks(class: i32) -> usize;
    fn cbm_mem_class_live_bytes(class: i32) -> usize;
    fn cbm_mem_usable_size(p: *const c_void) -> usize;
    fn cbm_alloc(class: i32, n: usize) -> Store;
    fn cbm_architecture_jobs_new() -> Store;
    fn cbm_architecture_jobs_request(
        jobs: Store,
        s: Store,
        p: Text,
        entry: i64,
    ) -> *mut c_char;
    fn cbm_architecture_jobs_free(jobs: Store);
}
fn usage() -> (usize, usize) {
    // SAFETY: Class zero is OTHER.
    unsafe { (cbm_mem_class_live_blocks(0), cbm_mem_class_live_bytes(0)) }
}
#[test]
fn projection_scratch_contributes_to_peak_and_unwinds() {
    crate::store_fixture::isolated_store_test(|| {
        use crate::architecture_projection::{
            Component, Edge as PartEdge, GroupRow, Node as PartNode, Partition,
            mori_architecture_partition, mori_architecture_snapshot,
        };
        struct State {
            partition: Partition,
            polls: i32,
            unexpected: bool,
        }
        unsafe extern "C" fn cancel(ctx: Store) -> bool {
            // SAFETY: Snapshot invokes callbacks synchronously with the test state.
            let s = unsafe {
                &mut *std::ptr::addr_of_mut!((*ctx.cast::<State>()).polls)
            };
            *s += 1;
            *s == 2
        }
        unsafe extern "C" fn unexpected(
            ctx: Store,
            _row: *const GroupRow,
            _id: usize,
            _label: usize,
        ) -> bool {
            // SAFETY: The caller retains the test state for this callback.
            unsafe {
                (*ctx.cast::<State>()).unexpected = true;
            }
            false
        }
        unsafe extern "C" fn run(ctx: Store) -> i32 {
            // SAFETY: The partition borrows the test arrays for the entire snapshot.
            unsafe {
                mori_architecture_partition(
                    std::ptr::addr_of_mut!((*ctx.cast::<State>()).partition),
                    ctx,
                    cancel,
                    unexpected,
                )
            }
        }
        let g = Graph::new();
        let mut nodes = [(c"projection.a", c"a.c"), (c"projection.b", c"b.c")]
            .map(|(qn, file)| PartNode {
                qn: qn.as_ptr(),
                file: file.as_ptr(),
                label: c"Function".as_ptr(),
                ..Default::default()
            });
        let edges: [PartEdge; 64] = std::array::from_fn(|_| PartEdge {
            id: 0,
            source: 0,
            target: 1,
            kind: 1,
        });
        let mut parts = [Component::default(); 2];
        let mut state = State {
            partition: Partition {
                nodes: nodes.as_mut_ptr(),
                edges: edges.as_ptr(),
                components: parts.as_mut_ptr(),
                node_count: 2,
                edge_count: 64,
                component_count: 0,
                accounted: 0,
                grouping_depth: 0,
                relationship_edges: 0,
                text_bytes: 0,
                text_budget: 1024,
            },
            polls: 0,
            unexpected: false,
        };
        let before = usage();
        // SAFETY: Test owns all arrays and the database until the synchronous snapshot completes.
        unsafe {
            cbm_mem_class_reset_peaks();
            assert_eq!(
                mori_architecture_snapshot(
                    api::get_db(g.raw()),
                    std::ptr::from_mut(&mut state).cast(),
                    cancel,
                    run
                ),
                -1
            );
            assert_eq!(state.polls, 2);
            assert!(!state.unexpected);
            assert!(g.0.sql(|db| db.is_autocommit()));
            assert!(
                cbm_mem_class_peak_bytes(0)
                    >= before.1 + 64 * 4 * size_of::<usize>()
            );
        }
        assert_eq!(usage(), before);
    });
}
#[test]
fn projection_response_memory_returns_to_caller_baseline() {
    crate::store_fixture::isolated_store_test(|| {
        let g = Graph::new();
        g.node(c"File", "projection.a.c", "a.c", false);
        let entry = g.function("projection.start", "a.c", true);
        let target = g.function("projection.finish", "b.c", false);
        g.calls(entry, target);
        let before = usage();
        for nodes in [0, 1] {
            let out = g.run(
                P,
                Some(&Options {
                    entry,
                    evidence: true,
                    nodes,
                    ..Default::default()
                }),
                0,
            );
            // SAFETY: The response is still owned by this caller when measured.
            unsafe {
                assert_eq!(
                    usage(),
                    (before.0 + 1, before.1 + cbm_mem_usable_size(out.cast()))
                );
                cbm_free(0, out.cast());
            }
            assert_eq!(usage(), before);
        }
    });
}
#[test]
fn projection_completed_job_memory_returns_to_caller_baseline() {
    crate::store_fixture::isolated_store_test(|| {
        use std::time::{Duration, Instant};
        let dir = crate::settings::test_dir::TestDir::new("projection-job");
        let g = Graph(TestStore::open(&dir.path().join("index.db")));
        let root =
            CString::new(dir.path().as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: The root is live through project insertion.
        assert_eq!(
            unsafe { cbm_store_upsert_project(g.raw(), P, root.as_ptr()) },
            0
        );
        g.function("projection.entry", "entry.c", true);
        // SAFETY: The jobs own the worker until join. Responses and the sentinel are freed by this caller.
        unsafe {
            let sentinel = cbm_alloc(0, 64);
            assert!(!sentinel.is_null());
            let before = usage();
            let jobs = cbm_architecture_jobs_new();
            assert!(!jobs.is_null());
            let request = || {
                let out = cbm_architecture_jobs_request(jobs, g.raw(), P, 0);
                assert!(!out.is_null());
                decode(out)
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            let ready = loop {
                let d = request();
                if d["status"] != "pending" || Instant::now() >= deadline {
                    break d["status"] == "ready";
                }
                std::thread::yield_now();
            };
            let cached = ready && request()["status"] == "ready";
            cbm_architecture_jobs_free(jobs);
            let after = usage();
            cbm_free(0, sentinel);
            assert!(ready && cached);
            assert_eq!(before, after);
        }
    });
}
