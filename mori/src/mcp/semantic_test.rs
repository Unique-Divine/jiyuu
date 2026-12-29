use super::*;
use rusqlite::{Connection, ffi};

#[test]
fn ceiling() {
    use crate::graph_queries::semantic_paging_for_test as render;
    for (limit, exact) in [(1, false), (2, true)] {
        let v: Value =
            serde_json::from_str(&render(100000, 99998, 1, limit, exact, true))
                .unwrap();
        assert_eq!(v["semantic_total_relation"], "gte");
        assert_eq!(v["semantic_engine_saturated"], true);
        assert!(
            v.get("semantic_next_offset").is_none()
                && v.get("next_offset").is_none()
        );
        if !exact {
            assert_eq!(v["semantic_has_more"], false);
            assert_eq!(v["semantic_continuation_unavailable"], true);
            assert_eq!(v["has_more"], false);
            assert_eq!(v["truncated"], true);
            assert_eq!(v["truncation_reason"], "engine_limit");
        }
    }
    check(
        &render(100000, 99998, 1, 1, false, false),
        &[
            "semantic_total_relation: gte",
            "semantic_has_more: false",
            "semantic_engine_saturated: true",
            "semantic_continuation_unavailable: true",
            "has_more: false",
            "truncated: true",
            "truncation_reason: engine_limit",
        ],
        &["semantic_next_offset:", "next_offset:"],
    );
    let v: Value =
        serde_json::from_str(&render(100000, 99997, 1, 1, false, true)).unwrap();
    assert_eq!(v["semantic_has_more"], true);
    assert_eq!(v["semantic_next_offset"], 99998);
    assert!(
        v.get("semantic_engine_saturated").is_none()
            && v.get("semantic_continuation_unavailable").is_none()
    );
    isolated(|dir| {
        let p = "semantic-ceiling";
        let s = Server::embedded(p, dir);
        error(&s.call("search_graph",json!({"project":p,"semantic_query":["x"],"semantic_offset":99999,"format":"json"})),"semantic_offset maximum is 99998");
        assert!(super::discovery_test::list().contains(r#""semantic_offset":{"type":"integer","default":0,"minimum":0,"maximum":99998}"#));
    });
}

const NODE_VECTORS: &str = "CREATE TABLE node_vectors(node_id INTEGER PRIMARY KEY, project TEXT NOT NULL,vector BLOB NOT NULL);";

fn vector(x: u8, y: u8) -> Vec<u8> {
    let mut v = vec![0; 768];
    v[0] = x;
    v[1] = y;
    v
}
fn add_token(db: &Connection, p: &str, token: &str, x: u8, y: u8) {
    db.execute(
        "INSERT INTO token_vectors(project,token,vector,idf) VALUES(?,?,?,1)",
        rusqlite::params![p, token, vector(x, y)],
    )
    .unwrap();
}
fn add_node(db: &Connection, p: &str, id: i64, x: u8, y: u8) {
    db.execute(
        "INSERT INTO node_vectors(node_id,project,vector) VALUES(?,?,?)",
        rusqlite::params![id, p, vector(x, y)],
    )
    .unwrap();
}

fn rows(v: &Value) -> &[Value] {
    v["semantic"]["rows"].as_array().unwrap()
}
fn compare(page: &Value, full: &Value, start: usize, len: usize) {
    assert_eq!(rows(page).len(), len);
    for (i, row) in rows(page).iter().enumerate() {
        assert_eq!(row[0].as_str().unwrap(), rows(full)[start + i][0]);
    }
}
#[test]
fn pagination() {
    isolated(|dir| {
        let p = "semantic-pagination";
        let s = Server::embedded(p, dir);
        // SAFETY: the server owns this connection and outlives the borrowed handle.
        let db =
            unsafe { Connection::from_handle(store_api::get_db(s.store())) }
                .unwrap();
        db.execute_batch(NODE_VECTORS).unwrap();
        db.execute_batch("CREATE TABLE token_vectors(id INTEGER PRIMARY KEY, project TEXT NOT NULL,token TEXT NOT NULL,vector BLOB NOT NULL,idf INTEGER NOT NULL);").unwrap();
        let token = "semantic-page-token";
        add_token(&db, p, token, 127, 0);
        for i in 1..=6 {
            let qn = if i == 1 {
                "q".repeat(899)
            } else {
                format!("semantic.rank.{i}")
            };
            let id = s.node(
                p,
                "Function",
                &format!("semantic_rank_{i}"),
                &qn,
                &format!("src/semantic_rank_{i}.c"),
                i..=i,
            );
            add_node(&db, p, id, 127, ((i - 1) * 20) as u8);
        }
        let page = |mut args: Value| {
            args["project"] = json!(p);
            args["semantic_query"] = json!([token]);
            args["format"] = json!("json");
            inner(&s.call("search_graph", args))
        };
        let full = page(json!({"semantic_limit":6,"limit":1,"offset":99}));
        assert_eq!(rows(&full).len(), 6);
        assert_eq!(full["semantic_total"], 6);
        assert_eq!(full["semantic_total_relation"], "eq");
        assert_eq!(full["semantic_has_more"], false);
        for start in [0, 2, 4] {
            let v = page(
                json!({"semantic_limit":2,"semantic_offset":start,"limit":1,"offset":99}),
            );
            compare(&v, &full, start, 2);
            assert_eq!(v["semantic_returned"], 2);
            assert_eq!(v["semantic_has_more"], start < 4);
            if start < 4 {
                assert_eq!(v["semantic_next_offset"], start + 2);
                assert_eq!(v["semantic_total_relation"], "gte");
            } else {
                assert!(v.get("semantic_next_offset").is_none());
                assert_eq!(v["semantic_total_relation"], "eq");
            }
        }
        let combined = page(
            json!({"name_pattern":".*","semantic_offset":1,"semantic_limit":2,"limit":1,"offset":4}),
        );
        assert_eq!(combined["returned"], 1);
        compare(&combined, &full, 1, 2);
        let tree=content(&s.call("search_graph",json!({"project":p,"semantic_query":[token],"semantic_offset":2,"semantic_limit":2,"limit":1,"offset":99})));
        check(
            &tree,
            &[
                "semantic_total: 5",
                "semantic_total_relation: gte",
                "semantic_returned: 2",
                "semantic_has_more: true",
                "semantic_next_offset: 4",
                "semantic.rank.3",
            ],
            &["semantic.rank.2"],
        );
        let budget = page(
            json!({"semantic_offset":1,"semantic_limit":5,"max_output_tokens":128}),
        );
        let count = budget["semantic_returned"].as_u64().unwrap() as usize;
        assert!((1..5).contains(&count));
        assert_eq!(budget["semantic_has_more"], true);
        assert_eq!(budget["semantic_next_offset"], count + 1);
        compare(
            &page(json!({"semantic_offset":count+1,"semantic_limit":1})),
            &full,
            count + 1,
            1,
        );
        let floor=content(&s.call("search_graph",json!({"project":p,"semantic_query":[token],"semantic_limit":1,"max_output_tokens":128,"format":"json"})));
        assert!(floor.len() <= 512);
        for (v, key) in [
            (
                page(json!({"semantic_limit":0})),
                "semantic_continuation_requires_positive_limit",
            ),
            (
                serde_json::from_str(&floor).unwrap(),
                "semantic_continuation_requires_higher_budget",
            ),
        ] {
            assert_eq!(v["semantic_returned"], 0);
            assert_eq!(v["semantic_has_more"], true);
            assert_eq!(v[key], true);
            assert!(v.get("semantic_next_offset").is_none());
        }
        // The balanced match follows fifteen decoys that favor the first keyword.
        let stable = "semantic-page-stability";
        upsert(s.store(), stable, &dir.join(stable));
        // SAFETY: the server copies the project before the temporary string drops.
        unsafe { cbm_mcp_server_set_project(s.0, c(stable).as_ptr()) };
        let a = "semantic-rank-first";
        let b = "semantic-rank-second";
        add_token(&db, stable, a, 127, 0);
        add_token(&db, stable, b, 0, 127);
        for i in 1..=16 {
            let id = s.node(
                stable,
                "Function",
                &format!("stable_rank_{i:02}"),
                &format!("semantic.stable.{i:02}"),
                "src/semantic_stable.c",
                i..=i,
            );
            let (x, y) = if i == 16 { (90, 90) } else { (127, i as u8) };
            add_node(&db, stable, id, x, y);
        }
        let ranked = |mut args: Value| {
            args["project"] = json!(stable);
            args["semantic_query"] = json!([a, b]);
            args["format"] = json!("json");
            inner(&s.call("search_graph", args))
        };
        let all = ranked(json!({"semantic_limit":16}));
        assert_eq!(rows(&all).len(), 16);
        for start in [0, 2] {
            compare(
                &ranked(json!({"semantic_offset":start,"semantic_limit":2})),
                &all,
                start,
                2,
            );
        }
        check(
            &super::discovery_test::list(),
            &["semantic_offset", "semantic_limit"],
            &[],
        );
    });
}
#[test]
fn element_types() {
    isolated(|dir| {
        let p = "semantic-element-type";
        let s = Server::embedded(p, dir);
        for q in [json!(["publish", 42]), json!([null]), json!([["publish"]])] {
            let r =
                s.call("search_graph", json!({"project":p,"semantic_query":q}));
            error(&r, "semantic_query must be an array of keyword strings");
            assert!(!content(&r).contains("semantic search failed"));
        }
        success(&s.call("search_graph",json!({"project":p,"semantic_query":["publish","send"],"format":"json"})));
    });
}

#[test]
fn store_error() {
    unsafe extern "C" fn fail(
        ctx: *mut ffi::sqlite3_context,
        _: i32,
        _: *mut *mut ffi::sqlite3_value,
    ) {
        // SAFETY: SQLite provides this context for the duration of the callback.
        unsafe {
            ffi::sqlite3_result_error(
                ctx,
                c"forced semantic scan failure".as_ptr(),
                -1,
            )
        };
    }
    isolated(|dir| {
        let p = "semantic-store-error";
        let s = Server::embedded(p, dir);
        let id = s.node(
            p,
            "Function",
            "semantic_error_probe",
            "semantic.error.probe",
            "src/semantic_error_probe.c",
            1..=2,
        );
        let mut args = json!({"project":p,"semantic_query":["semantic-error-token"],"format":"json"});
        let empty = s.call("search_graph", args.clone());
        success(&empty);
        assert!(empty.contains("moderate/full index"));
        // SAFETY: the server owns this connection until the fixture drops.
        let db =
            unsafe { Connection::from_handle(store_api::get_db(s.store())) }
                .unwrap();
        db.execute_batch(NODE_VECTORS).unwrap();
        add_node(&db, p, id, 127, 0);
        // SAFETY: the function and name are static, and no application data is retained.
        let rc = unsafe {
            ffi::sqlite3_create_function_v2(
                db.handle(),
                c"cbm_cosine_i8".as_ptr(),
                2,
                ffi::SQLITE_UTF8 | ffi::SQLITE_DETERMINISTIC,
                std::ptr::null_mut(),
                Some(fail),
                None,
                None,
                None,
            )
        };
        assert_eq!(rc, ffi::SQLITE_OK);
        let r = s.call("search_graph", args.clone());
        error(&r, "semantic search failed");
        assert!(!content(&r).contains("moderate/full index"));
        args["name_pattern"] = json!("semantic_error");
        let r = s.call("search_graph", args);
        error(&r, "semantic search failed");
        assert!(!r.contains("semantic_error_probe"));
    });
}

#[test]
fn long_values() {
    isolated(|dir| {
        let p = "search-byte-budget";
        let s = Server::embedded(p, dir);
        let prefix = "q".repeat(3900);
        let a = "a".repeat(3900);
        let b = "b".repeat(3900);
        let doc = "v".repeat(5000);
        let properties = c(&json!({"doc":doc}).to_string());
        let pairs = [("a_budget", &a), ("b_budget", &b)];
        for (i, (name, file)) in pairs.into_iter().enumerate() {
            let [name, qn, file] =
                [c(name), c(&format!("{prefix}.{name}")), c(file)];
            let node = Node {
                project: c"search-byte-budget".as_ptr(),
                label: c"Function".as_ptr(),
                name: name.as_ptr(),
                qualified_name: qn.as_ptr(),
                file_path: file.as_ptr(),
                start_line: i as i32 * 2 + 1,
                end_line: i as i32 * 2 + 2,
                properties: properties.as_ptr(),
                ..Node::default()
            };
            // SAFETY: all strings stay live until the store copies the node.
            assert!(unsafe { cbm_store_upsert_node(s.store(), &node) } > 0);
        }
        super::bm25_test::rebuild(&s);
        let search = |args| content(&s.call("search_graph", args));
        let mut args = json!({"project":p,"name_pattern":"._budget","fields":["doc"],"limit":2});
        let page = search(args.clone());
        assert!(page.len() <= 12800);
        check(
            &page,
            &[
                &prefix,
                &a,
                "a_budget",
                "returned: 1",
                "next_offset: 1",
                "fields_omitted: 1",
                "truncation_reason: output_budget",
            ],
            &[&b, &doc],
        );
        let next = search(
            json!({"project":p,"name_pattern":"._budget","limit":2,"offset":1}),
        );
        check(
            &next,
            &[&prefix, &b, "b_budget", "returned: 1", "has_more: false"],
            &[&a],
        );
        args["max_output_tokens"] = json!(100000);
        check(
            &search(args.clone()),
            &[&prefix, &a, &b, &doc, "a_budget", "b_budget"],
            &[],
        );
        args["format"] = json!("json");
        let v: Value = serde_json::from_str(&search(args)).unwrap();
        assert_eq!(v["groups"].as_array().unwrap().len(), 2);
        for (i, (name, file)) in pairs.into_iter().enumerate() {
            let g = &v["groups"][i];
            assert_eq!(g["qn_prefix"], prefix);
            assert_eq!(g["file"], file.as_str());
            assert_eq!(g["rows"][0][0], name);
            assert_eq!(g["rows"][0][5], doc);
        }
        assert_eq!(v["returned"], 2);
        for format in ["tree", "json"] {
            let floor = search(
                json!({"project":p,"name_pattern":"a_budget","max_output_tokens":128,"format":format}),
            );
            assert!(floor.len() <= 512);
            check(
                &floor,
                &[
                    "output_budget_floor_exceeded",
                    "continuation_requires_higher_budget",
                ],
                &["next_offset", &prefix, &a],
            );
        }
        check(
            &search(
                json!({"project":p,"query":"budget","max_output_tokens":128,"format":"json"}),
            ),
            &["continuation_requires_higher_budget"],
            &["next_offset", &prefix],
        );
    });
}
