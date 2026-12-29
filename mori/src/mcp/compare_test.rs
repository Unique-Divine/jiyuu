use super::{coverage_test::cbm_store_coverage_replace_ex, *};
use crate::{
    store_compare_ffi::{Output, cbm_store_compare_graphs, seams},
    store_coverage_ffi::Meta,
    store_rows::Edge,
};
use std::sync::atomic::Ordering::SeqCst;

unsafe extern "C" {
    fn cbm_store_prepare_for_publish(s: Handle) -> i32;
    fn cbm_store_insert_edge(s: Handle, edge: *const Edge) -> i64;
    fn cbm_store_exec(s: Handle, sql: Text) -> i32;
}

struct Graph(Db, CString);
impl Graph {
    fn new(cache: &Path, project: &str, root: &str) -> Self {
        let db = Db::open(&cache.join(format!("{project}.db")));
        upsert(db.0, project, Path::new(root));
        Self(db, c(project))
    }
    fn node(&self, name: &CStr, qn: &CStr, label: &CStr, file: &CStr) -> i64 {
        let n = Node {
            project: self.1.as_ptr(),
            label: label.as_ptr(),
            name: name.as_ptr(),
            qualified_name: qn.as_ptr(),
            file_path: file.as_ptr(),
            properties: c"{}".as_ptr(),
            ..Default::default()
        };
        // SAFETY: each field is live for insertion into this store.
        let id = unsafe { cbm_store_upsert_node(self.0.0, &n) };
        assert!(id > 0);
        id
    }
    fn edge(&self, source: i64, target: i64, kind: &CStr, props: &CStr) {
        let e = Edge {
            id: 0,
            project: self.1.as_ptr(),
            source,
            target,
            kind: kind.as_ptr(),
            props: props.as_ptr(),
        };
        // SAFETY: the store copies the live strings before returning.
        assert!(unsafe { cbm_store_insert_edge(self.0.0, &e) } > 0);
    }
    fn publish(self, generation: &CStr, mode: &CStr) {
        let meta = Meta {
            fields: [
                null(),
                generation.as_ptr(),
                mode.as_ptr(),
                c"2026-08-28T00:00:00Z".as_ptr(),
                c"complete".as_ptr(),
            ],
            version: 1,
            hashes: true,
            ..Default::default()
        };
        // SAFETY: the metadata has no file rows and all fields outlive publication.
        unsafe {
            assert_eq!(
                cbm_store_coverage_replace_ex(
                    self.0.0,
                    self.1.as_ptr(),
                    null(),
                    0,
                    &meta
                ),
                0
            );
            assert_eq!(cbm_store_prepare_for_publish(self.0.0), 0);
        }
    }
}

fn fixture(run: impl FnOnce(&Server, &Path)) {
    isolated(|cache| {
        for target in [false, true] {
            let p = if target { "target525" } else { "base525" };
            let graph = Graph::new(cache, p, "/tmp/compare-graphs-525");
            let specs = [
                (c"pkg.common", c"Function", c"src/common.c"),
                if target {
                    (c"pkg.target", c"Function", c"src/target.c")
                } else {
                    (c"pkg.base", c"Function", c"src/base.c")
                },
                if target {
                    (c"pkg.changed", c"Method", c"src/new.c")
                } else {
                    (c"pkg.changed", c"Function", c"src/old.c")
                },
                (c"pkg.source", c"Module", c"src/source.c"),
                (c"pkg.sink", c"Module", c"src/sink.c"),
            ];
            let mut ids = [0; 5];
            for i in if target {
                [1, 4, 0, 2, 3]
            } else {
                [3, 2, 0, 4, 1]
            } {
                let (name, label, file) = specs[i];
                ids[i] = graph.node(name, name, label, file);
            }
            let edges = [
                (1, 0, c"USES", c"{}"),
                (
                    3,
                    4,
                    c"IMPORTS",
                    if target {
                        cr#"{"local_name":"Gamma"}"#
                    } else {
                        cr#"{"local_name":"Beta"}"#
                    },
                ),
                (3, 4, c"CALLS", c"{}"),
                (3, 4, c"IMPORTS", cr#"{"local_name":"Alpha"}"#),
            ];
            for i in if target { [0, 1, 2, 3] } else { [3, 2, 0, 1] } {
                let (source, sink, kind, props) = edges[i];
                graph.edge(ids[source], ids[sink], kind, props);
            }
            graph.publish(
                if target {
                    c"target-generation-525"
                } else {
                    c"base-generation-525"
                },
                c"full",
            );
        }
        run(&Server::new(), cache);
    });
}

fn compare(s: &Server, mut args: Value) -> String {
    args["base_project"] = json!("base525");
    args["target_project"] = json!("target525");
    s.call("compare_graphs", args)
}

fn set(v: &Value, total: usize, returned: usize, reason: Option<&str>) {
    assert_eq!(v["items"].as_array().unwrap().len(), returned);
    assert_eq!(v["total"], total);
    assert_eq!(v["returned"], returned);
    assert_eq!(v["truncated"], reason.is_some());
    assert_eq!(v["truncation_reasons"], json!(reason.as_slice()));
}

fn sections(r: &Value, total: usize, returned: usize, reason: Option<&str>) {
    for key in ["nodes", "edges"] {
        for side in ["added", "removed"] {
            set(&r[key][side], total, returned, reason);
        }
    }
}

#[test]
fn stable() {
    fixture(|s, _| {
        s.profile(1);
        let reply = compare(s, json!({}));
        assert_eq!(reply, compare(s, json!({})));
        assert!(reply.contains(r#""isError":false"#));
        let r = inner(&reply);
        assert_eq!(r["schema_version"], 1);
        for name in ["base", "target"] {
            assert_eq!(r[name]["project"], format!("{name}525"));
            assert_eq!(r[name]["generation"], format!("{name}-generation-525"));
            assert_eq!(r[name]["index_mode"], "full");
            assert_eq!(r[name]["node_count"], 5);
            assert_eq!(r[name]["edge_count"], 4);
        }
        sections(&r, 2, 2, None);
        let added = &r["nodes"]["added"]["items"];
        let removed = &r["nodes"]["removed"]["items"];
        assert_eq!(added[0]["qualified_name"], "pkg.changed");
        assert_eq!(added[0]["label"], "Method");
        assert_eq!(added[0]["file_path"], "src/new.c");
        assert_eq!(added[1]["qualified_name"], "pkg.target");
        assert_eq!(removed[0]["qualified_name"], "pkg.base");
        assert_eq!(removed[1]["qualified_name"], "pkg.changed");
        let edges = &r["edges"]["added"]["items"];
        assert_eq!(edges[0]["local_name_gen"], "Gamma");
        assert_eq!(r["edges"]["removed"]["items"][1]["local_name_gen"], "Beta");
        assert_eq!(edges[1]["type"], "USES");
        assert_eq!(edges[1]["local_name_gen"], "");
        assert_eq!(edges[0]["source"]["qualified_name"], "pkg.source");
        assert_eq!(edges[0]["target"]["qualified_name"], "pkg.sink");
        assert_eq!(r["limits"]["limit"], 200);
        assert_eq!(r["limits"]["scan_limit"], 2000000);
        assert_eq!(r["limits"]["encoded_byte_budget"], 512 * 1024);
        sections(&inner(&compare(s, json!({"limit":1}))), 2, 1, Some("limit"));
    });
}

#[test]
fn separators() {
    fixture(|s, cache| {
        for (name, generation, source, target) in [
            ("sepbase525", c"sep-base", c"src\\same.c", c"src\\target.c"),
            (
                "septarget525",
                c"sep-target",
                c"src/same.c",
                c"src/target.c",
            ),
        ] {
            let g = Graph::new(cache, name, "/tmp/compare-identity-525");
            let a = g.node(c"pkg.source", c"pkg.source", c"Function", source);
            let b = g.node(c"pkg.target", c"pkg.target", c"Function", target);
            g.edge(a, b, c"CALLS", c"{}");
            g.publish(generation, c"full");
        }
        let r = s.call(
            "compare_graphs",
            json!({"base_project":"sepbase525","target_project":"septarget525"}),
        );
        sections(&inner(&r), 0, 0, None);
    });
}

#[test]
fn malformed() {
    fixture(|s, cache| {
        Graph::new(cache, "utfbase525", "/tmp/compare-identity-525")
            .publish(c"utf-base", c"full");
        let g = Graph::new(cache, "utftarget525", "/tmp/compare-identity-525");
        let a = g.node(
            c"pkg.\xffnode",
            c"pkg.\xffnode",
            c"\xfeFunction",
            c"src/\x80bad.c",
        );
        let b = g.node(c"pkg.sink", c"pkg.sink", c"Function", c"src/sink.c");
        g.edge(a, b, c"\xffEDGE", c"{}");
        g.publish(c"utf-\xffgeneration", c"\xfefull");
        let r = inner(&s.call(
            "compare_graphs",
            json!({"base_project":"utfbase525","target_project":"utftarget525"}),
        ));
        assert_eq!(r["target"]["generation"], "utf-\u{fffd}generation");
        assert_eq!(r["target"]["index_mode"], "\u{fffd}full");
        let node = r["nodes"]["added"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["qualified_name"] == "pkg.\u{fffd}node")
            .unwrap();
        assert_eq!(node["label"], "\u{fffd}Function");
        assert_eq!(node["file_path"], "src/\u{fffd}bad.c");
        let edges = r["edges"]["added"]["items"].as_array().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0]["type"], "\u{fffd}EDGE");
    });
}

fn atomic(reply: &str, reason: &str) {
    error(reply, reason);
    assert!(!content(reply).contains("\"nodes\""));
}

#[test]
fn bind_errors() {
    fixture(|s, _| {
        for n in [0, 4, 6] {
            seams::BIND.store(n, SeqCst);
            atomic(&compare(s, json!({})), "query_failed");
        }
        seams::BIND.store(-1, SeqCst);
    });
}

fn stores(cache: &Path) -> [Db; 2] {
    ["base525.db", "target525.db"].map(|name| {
        // SAFETY: the query store copies the path and Db closes the handle.
        let db = unsafe {
            store_api::open_path_query(path(&cache.join(name)).as_ptr())
        };
        assert!(!db.is_null());
        Db(db)
    })
}

fn totals([base, target]: &[Db; 2], status: i32, n: u64) {
    // SAFETY: Output contains integer fields and byte arrays only.
    let mut out: Output = unsafe { std::mem::zeroed() };
    // SAFETY: both stores and the output slot live through the comparison.
    let rc = unsafe {
        cbm_store_compare_graphs(
            base.0,
            c"base525".as_ptr(),
            target.0,
            c"target525".as_ptr(),
            100,
            None,
            None,
            None,
            null_mut(),
            &mut out,
        )
    };
    assert_eq!(rc, status);
    assert_eq!(
        [
            out.nodes_added,
            out.nodes_removed,
            out.edges_added,
            out.edges_removed
        ],
        [n; 4]
    );
}

#[test]
fn midscan() {
    fixture(|s, cache| {
        seams::CANCEL.store(1, SeqCst);
        atomic(&compare(s, json!({})), "cancelled");
        seams::CANCEL.store(-1, SeqCst);
        let pair = stores(cache);
        seams::CANCEL.store(1, SeqCst);
        totals(&pair, -3, 0);
        seams::CANCEL.store(-1, SeqCst);
        totals(&pair, 0, 2);
        drop(pair);
        assert!(compare(s, json!({})).contains(r#""isError":false"#));
    });
}

#[test]
fn progress() {
    fixture(|s, cache| {
        seams::PROGRESS.store(true, SeqCst);
        atomic(&compare(s, json!({})), "cancelled");
        let pair = stores(cache);
        totals(&pair, -3, 0);
        let sql=c"WITH RECURSIVE sequence(value) AS (VALUES(0) UNION ALL SELECT value+1 FROM sequence WHERE value<5000) SELECT sum(value) FROM sequence;";
        for store in &pair {
            // SAFETY: this store and SQL outlive the synchronous query.
            assert_eq!(unsafe { cbm_store_exec(store.0, sql.as_ptr()) }, 0);
        }
        seams::PROGRESS.store(false, SeqCst);
    });
}

#[test]
fn encoded_budget() {
    fixture(|s, cache| {
        Graph::new(cache, "budgetbase525", "/tmp/compare-budget-525")
            .publish(c"budget-base", c"full");
        let g = Graph::new(cache, "budgettarget525", "/tmp/compare-budget-525");
        g.node(
            c"large",
            &c(&format!("z{}", "x".repeat(529999))),
            c"Function",
            c"src/large.c",
        );
        g.publish(c"budget-target", c"full");
        let reply=s.call("compare_graphs",json!({"base_project":"budgetbase525","target_project":"budgettarget525","limit":1000}));
        assert!(reply.len() < 10000);
        set(
            &inner(&reply)["nodes"]["added"],
            1,
            0,
            Some("encoded_byte_budget"),
        );
    });
}

fn no_journal(cache: &Path, p: &str) {
    for ext in ["wal", "shm"] {
        assert!(!cache.join(format!("{p}.db-{ext}")).exists());
    }
}

#[test]
fn validation() {
    fixture(|s, cache| {
        let same = cache.join("same525.db");
        assert!(!same.exists());
        for args in [
            json!({}),
            json!({"base_project":"same525","target_project":"same525"}),
        ] {
            atomic(&s.call("compare_graphs", args), "");
        }
        for args in [
            json!({"limit":0}),
            json!({"limit":1001}),
            json!({"scan_limit":0}),
            json!({"scan_limit":10000001}),
            json!({"extra":1}),
        ] {
            atomic(&compare(s, args), "");
        }
        // SAFETY: the live server borrows the malformed input and returns owned text.
        let bad = unsafe {
            take(cbm_mcp_handle_tool(
                s.0,
                c"compare_graphs".as_ptr(),
                c"{".as_ptr(),
            ))
        };
        atomic(&bad, "");
        assert!(!same.exists());
        no_journal(cache, "same525");
        let ghost = cache.join("ghost525.db");
        assert!(!ghost.exists());
        assert!(
            s.call(
                "compare_graphs",
                json!({"base_project":"base525","target_project":"ghost525"})
            )
            .contains("project_not_indexed")
        );
        assert!(!ghost.exists());
        no_journal(cache, "ghost525");
        let limited = compare(s, json!({"scan_limit":1}));
        assert!(limited.contains("scan_limit_exceeded"));
        assert!(!content(&limited).contains("\"nodes\""));
        assert!(s.reply("{").contains("-32700"));
    });
}

#[test]
fn release() {
    fixture(|s, cache| {
        let snapshot = || {
            ["base525", "target525"].map(|p| {
                no_journal(cache, p);
                fs::read(cache.join(format!("{p}.db"))).unwrap()
            })
        };
        let before = snapshot();
        // SAFETY: this server owns the request scope until the call completes.
        unsafe {
            assert!(cbm_mcp_server_request_scope_begin(s.0));
            assert!(cbm_mcp_server_cancel_active(s.0));
        }
        atomic(&compare(s, json!({})), "cancelled");
        // SAFETY: the active request was started above.
        unsafe { cbm_mcp_server_request_scope_end(s.0) };
        let rename = || {
            let base = cache.join("base525.db");
            let moved = cache.join("base525.moved");
            fs::rename(&base, &moved).unwrap();
            fs::rename(&moved, &base).unwrap();
        };
        rename();
        assert!(compare(s, json!({})).contains(r#""isError":false"#));
        rename();
        assert!(before == snapshot());
    });
}
