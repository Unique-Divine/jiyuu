use super::*;
const TOOL: &str = "query_graph";
const NAMES: &str = "MATCH (n) RETURN n.name";
fn rpc(id: i32, args: Value, expected: &str) {
    isolated(|_| {
        let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":TOOL,"arguments":args}});
        let r = Server::new().reply(&req.to_string());
        assert!(r.contains(expected), "{r}");
    });
}
#[test]
fn basic() {
    rpc(
        14,
        json!({"query":"MATCH (f:Function) RETURN f.name"}),
        r#""result""#,
    );
}
#[test]
fn missing_query() {
    rpc(23, json!({}), "required");
}

fn seed(s: &Server, p: &str, count: i32, width: usize) {
    for i in 0..count {
        let name = format!("row_{i:0width$}");
        s.node(
            p,
            "Function",
            &name,
            &format!("{p}.rows.{name}"),
            "rows.c",
            i + 1..=i + 1,
        );
    }
}
#[test]
fn default_budget() {
    isolated(|dir| {
        let p = "query-budget";
        let s = Server::embedded(p, dir);
        seed(&s, p, 202, 3);
        let page = |mut args: Value| {
            args["project"] = json!(p);
            args["query"] = json!("MATCH (n) RETURN n.name ORDER BY n.name");
            args["format"] = json!("json");
            args["max_output_tokens"] = json!(20000);
            inner(&s.call(TOOL, args))
        };
        let first = page(json!({}));
        assert_eq!(first["returned"], 200);
        assert_eq!(first["total"], 202);
        assert_eq!(first["total_relation"], "eq");
        assert_eq!(first["has_more"], true);
        assert_eq!(first["truncation_reason"], "page_limit");
        assert_eq!(first["next_offset"], 200);
        assert_eq!(first["rows"].as_array().unwrap().len(), 200);
        let second = page(json!({"offset":200}));
        assert_eq!(second["returned"], 2);
        assert_eq!(second["offset"], 200);
        assert_eq!(second["has_more"], false);
        assert_eq!(second["rows"][0][0], "row_200");
        for max in [250, 0] {
            let full = page(json!({"max_rows":max}));
            assert_eq!(full["returned"], 202);
            assert_eq!(full["has_more"], false);
            if max == 250 {
                assert_eq!(full["total"], 202);
                assert_eq!(full["total_relation"], "eq");
            }
        }
        let count=inner(&s.call(TOOL,json!({"project":p,"query":"MATCH (n) RETURN count(*) AS n","format":"json"})));
        assert_eq!(count["rows"].as_array().unwrap().len(), 1);
        assert_eq!(count["rows"][0][0], "202");
        assert_eq!(count["total_relation"], "eq");
        let skip=inner(&s.call(TOOL,json!({"project":p,"query":"MATCH (n) RETURN n.name ORDER BY n.name SKIP 200","format":"json"})));
        assert_eq!(skip["returned"], 2);
        assert_eq!(skip["total"], 2);
        assert_eq!(skip["total_relation"], "eq");
    });
}
#[test]
fn snapshot_cursor() {
    isolated(|dir| {
        let p = "query-cursor";
        let s = Server::embedded(p, dir);
        let long = "p".repeat(3000);
        for i in 0..5 {
            let name = format!("row_{i}");
            s.node(
                p,
                "Function",
                &name,
                &format!("{p}.{name}"),
                if i == 4 { &long } else { "src/short.c" },
                i + 1..=i + 1,
            );
        }
        let query = "MATCH (n:Function) RETURN n.qualified_name AS qn, n.file_path AS file ORDER BY qn";
        let first_args = json!({"project":p,"query":query,"max_rows":2,"max_output_tokens":2000,"format":"json"});
        let first = inner(&s.call(TOOL, first_args.clone()));
        let cursor = first["next_cursor"].as_str().unwrap();
        assert_eq!(first["next_offset"], 2);
        assert_eq!(first["rows"][0][0], "query-cursor.row_0");
        let tree=content(&s.call(TOOL,json!({"project":p,"query":query,"max_rows":2,"max_output_tokens":1000,"format":"tree","cursor":cursor})));
        check(
            &tree,
            &["query-cursor.row_2", "query-cursor.row_3"],
            &["query-cursor.row_0"],
        );
        let next = tree
            .split_once("next_cursor: ")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap();
        assert!((1..224).contains(&next.len()));
        let resume = |budget: i32| {
            inner(&s.call(TOOL,json!({"project":p,"query":query,"max_rows":9,"max_output_tokens":budget,"format":"json","cursor":next})))
        };
        let small = resume(128);
        assert_eq!(small["returned"], 0);
        assert_eq!(small["has_more"], true);
        assert!(small.get("next_cursor").is_none());
        let last = resume(2000);
        assert_eq!(last["returned"], 1);
        assert_eq!(last["rows"][0][0], "query-cursor.row_4");
        assert_eq!(last["has_more"], false);
        s.node(
            p,
            "Function",
            "row_3",
            "query-cursor.row_3",
            "src/changed.c",
            4..=4,
        );
        let replay = |value: &str| {
            s.call(TOOL, json!({"project":p,"query":query,"cursor":value}))
        };
        error(&replay(cursor), "stale_cursor");
        let mismatch =
            s.call(TOOL, json!({"project":p,"query":NAMES,"cursor":cursor}));
        assert!(content(&mismatch).contains("cursor_params_mismatch"));
        let offset = s.call(
            TOOL,
            json!({"project":p,"query":query,"offset":1,"cursor":cursor}),
        );
        assert!(content(&offset).contains("cannot be combined"));
        let mut changed = cursor.to_owned();
        let digit = changed.pop().unwrap();
        changed.push(if digit == '0' { '1' } else { '0' });
        assert!(content(&replay(&changed)).contains("invalid_cursor"));
        let fresh = inner(&s.call(TOOL, first_args.clone()));
        upsert(s.store(), p, dir);
        assert!(
            content(&replay(fresh["next_cursor"].as_str().unwrap()))
                .contains("stale_cursor")
        );
        // SAFETY: the fixture retains its store through this metadata update.
        let db = unsafe {
            rusqlite::Connection::from_handle(store_api::get_db(s.store()))
        }
        .unwrap();
        db.execute_batch(
            "UPDATE store_meta SET v='not-a-number' WHERE k='mutation_gen';",
        )
        .unwrap();
        error(&s.call(TOOL, first_args), "index_metadata_error");
    });
}

#[test]
fn escaping() {
    isolated(|dir| {
        let p = "query-wide-row";
        let s = Server::embedded(p, dir);
        s.node(
            p,
            "Function",
            &"\\\"".repeat(2500),
            "query-wide-row.wide",
            "wide.c",
            0..=0,
        );
        let call = |query: &str, format: &str| {
            let text=content(&s.call(TOOL,json!({"project":p,"query":query,"format":format,"max_output_tokens":128})));
            assert!(text.len() <= 512);
            text
        };
        check(
            &call(NAMES, "tree"),
            &["returned: 0", "truncation_reason: output_budget"],
            &[],
        );
        let row: Value = serde_json::from_str(&call(NAMES, "json")).unwrap();
        assert_eq!(row["returned"], 0);
        assert_eq!(row["has_more"], true);
        assert_eq!(row["truncation_reason"], "output_budget");
        let alias = format!("{NAMES} AS {}", "a".repeat(5000));
        let columns: Value =
            serde_json::from_str(&call(&alias, "json")).unwrap();
        assert_eq!(columns["columns_omitted"], true);
        assert_eq!(columns["returned"], 0);
        assert_eq!(columns["truncation_reason"], "output_budget");
    });
}

#[test]
fn prefix_directory() {
    isolated(|dir| {
        let p = "prefix-directory";
        let s = Server::embedded(p, dir);
        let file = "src/deep/module/shared_file.c";
        let base = "prefix-directory.src.deep.module.";
        for i in 0..24 {
            let name = format!("function_{i:03}");
            s.node(
                p,
                "Function",
                &name,
                &format!("{base}{name}"),
                file,
                i + 1..=i + 1,
            );
        }
        let mut args = json!({"project":p,"query":"MATCH (n:Function) RETURN n.qualified_name AS qn, n.file_path AS file ORDER BY n.qualified_name","max_output_tokens":20000});
        let reply = s.call(TOOL, args.clone());
        assert!(!reply.contains("structuredContent"));
        let tree = content(&reply);
        check(
            &tree,
            &[
                "rows_refs:",
                "rows_ref_rule: @N+suffix=prefix+suffix",
                base,
                file,
                "returned: 24",
                "total_relation: eq",
            ],
            &[],
        );
        let token = tree
            .split_whitespace()
            .find(|v| v.contains("+function_000"))
            .unwrap();
        let (id, suffix) =
            token.strip_prefix('@').unwrap().split_once('+').unwrap();
        let map = format!("\n  {} ", id.parse::<usize>().unwrap());
        let prefix =
            tree.split_once(&map).unwrap().1.split_once('\n').unwrap().0;
        let name = format!("{prefix}{suffix}");
        assert!(name.len() < 160);
        assert_eq!(name, "prefix-directory.src.deep.module.function_000");
        args["format"] = json!("json");
        let text = content(&s.call(TOOL, args));
        assert!(!text.contains("rows_refs"));
        let json: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["rows"].as_array().unwrap().len(), 24);
        assert_eq!(json["rows"][0][0], name);
        assert_eq!(json["rows"][0][1], file);
    });
}

#[test]
fn shared_root() {
    isolated(|dir| {
        let p = "prefix-large-shared-root";
        let s = Server::embedded(p, dir);
        let mut prefix = String::new();
        while prefix.len() + c"verylongsegment.".to_bytes_with_nul().len() < 3000
        {
            prefix.push_str("verylongsegment.");
        }
        for i in 0..200 {
            let name = format!("function_{i:03}");
            s.node(
                p,
                "Function",
                &name,
                &format!("{prefix}{name}"),
                "src/shared.c",
                i + 1..=i + 1,
            );
        }
        let tree=content(&s.call(TOOL,json!({"project":p,"query":"MATCH (n:Function) RETURN n.qualified_name AS qn ORDER BY n.qualified_name"})));
        assert!(tree.len() <= 12800);
        check(
            &tree,
            &["rows_refs:", &prefix, "returned: 200", "+function_199"],
            &[],
        );
    });
}

#[test]
fn row_ceiling() {
    use super::paging_test::*;
    isolated(|dir| {
        let p = "row-ceiling";
        let s = Server::embedded(p, dir);
        // SAFETY: this fixture owns the store through the bulk transaction.
        unsafe {
            assert_eq!(cbm_store_begin_bulk(s.store()), 0);
            assert_eq!(cbm_store_begin(s.store()), 0);
        }
        seed(&s, p, 99999, 5);
        // SAFETY: finish the transaction and bulk mode on the same live store.
        unsafe {
            assert_eq!(cbm_store_commit(s.store()), 0);
            assert_eq!(cbm_store_end_bulk(s.store()), 0);
        }
        let v=inner(&s.call(TOOL,json!({"project":p,"query":NAMES,"format":"json","max_rows":i32::MAX,"max_output_tokens":1000000})));
        assert_eq!(v["returned"], 99998);
        assert_eq!(v["total"], 99999);
        assert_eq!(v["has_more"], true);
    });
}
#[test]
fn search_ceiling() {
    use super::paging_test::*;
    isolated(|dir| {
        let p = "limit-ceiling";
        let s = Server::embedded(p, dir);
        // SAFETY: the server retains the store through commit.
        assert_eq!(unsafe { cbm_store_begin(s.store()) }, 0);
        for i in 0..600 {
            let name = format!("fn_{i:03}");
            s.node(
                p,
                "Function",
                &name,
                &format!("{p}.m.{name}"),
                "m.c",
                i + 1..=i + 1,
            );
        }
        // SAFETY: commit on the store used above.
        assert_eq!(unsafe { cbm_store_commit(s.store()) }, 0);
        let v=inner(&s.call("search_graph",json!({"project":p,"label":"Function","limit":9999,"format":"json","max_output_tokens":1000000})));
        assert_eq!(v["returned"], 500);
        assert_eq!(v["total"], 600);
        assert_eq!(v["has_more"], true);
    });
}
#[test]
fn project_alias() {
    isolated(|dir| {
        let p = "alias640b";
        let s = Server::embedded(p, dir);
        s.node(
            p,
            "Function",
            "WidgetHandler",
            "alias640b.svc.WidgetHandler",
            "svc/widget.go",
            1..=2,
        );
        let req = json!({"jsonrpc":"2.0","id":641,"method":"tools/call","params":{"name":"search_graph","arguments":{"project_name":p,"name_pattern":"Widget.*"}}});
        check(
            &content(&s.reply(&req.to_string())),
            &["WidgetHandler"],
            &["project not found"],
        );
    });
}
