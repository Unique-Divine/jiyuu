use super::*;
pub(super) fn execute(s: &Server, sql: &CStr) {
    unsafe extern "C" {
        fn cbm_store_exec(s: Handle, sql: Text) -> i32;
    }
    // SAFETY: SQL and the fixture-owned store stay live through execution.
    assert_eq!(unsafe { cbm_store_exec(s.store(), sql.as_ptr()) }, 0);
}
pub(super) fn rebuild(s: &Server) {
    execute(s, c"INSERT INTO nodes_fts(nodes_fts) VALUES('delete-all');");
    execute(s,c"INSERT INTO nodes_fts(rowid, name, qualified_name, label, file_path) SELECT id, cbm_camel_split(name), qualified_name, label, file_path FROM nodes;");
}
fn search(s: &Server, id: i32, args: Value) -> String {
    content(&s.reply(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"search_graph","arguments":args}}).to_string()))
}
#[test]
fn file_filter() {
    isolated(|dir| {
        let p = "issue-552";
        let s = Server::embedded(p, dir);
        for path in ["lib", "components"] {
            s.node(
                p,
                "Function",
                "status",
                &format!("{p}.src.{path}.status"),
                &format!("src/{path}/status.c"),
                1..=3,
            );
        }
        rebuild(&s);
        let text = search(
            &s,
            552,
            json!({"project":p,"query":"status","file_pattern":"src/lib/*","limit":10}),
        );
        check(
            &text,
            &["search_mode: bm25", "src/lib/status.c"],
            &["src/components/status.c"],
        );
    });
}
#[test]
fn saturation() {
    isolated(|dir| {
        let p = "bm25-saturation";
        let s = Server::embedded(p, dir);
        for i in 0..2001 {
            s.node(
                p,
                "Function",
                "saturationneedle",
                &format!("{p}.fn_{i:04}"),
                "many.c",
                i + 1..=i + 1,
            );
        }
        rebuild(&s);
        let text = search(
            &s,
            553,
            json!({"project":p,"query":"saturationneedle","limit":10,"format":"json"}),
        );
        check(
            &text,
            &[
                r#""total":2000"#,
                r#""total_relation":"gte""#,
                r#""candidate_window_saturated":true"#,
                r#""truncated":true"#,
            ],
            &[],
        );
    });
}
fn findability(root: &Path) -> Server {
    let p = "bm25-find";
    let s = Server::embedded(p, root);
    for (i,(label,name,qn,file)) in [
        ("Class", "Table", "bm25-find.core.Table.Table", "core/Table.kt"),
        ("Method", "unquoted", "bm25-find.core.Table.Table.unquoted", "core/Table.kt"),
        ("Method", "describe", "bm25-find.core.Table.Table.describe", "core/Table.kt"),
        ("Method", "table references table with same name in other database",
         "bm25-find.tests.SchemaTests.table_references_table_with_same_name", "tests/Schema.kt"),
        ("Method", "table references table with same name in mysql",
         "bm25-find.tests.SchemaTests.table_references_table_with_same_name_mysql",
         "tests/Schema.kt"),
        ("Function", "get_object_or_404", "bm25-find.shortcuts.get_object_or_404", "shortcuts.py"),
        ("Method", "test_get_object_or_404",
         "bm25-find.tests.GetObjectOr404Tests.test_get_object_or_404", "tests/tests.py"),
        ("Method", "test_get_object_or_404_queryset_attribute_error",
         "bm25-find.tests.GetObjectOr404Tests.test_get_object_or_404_queryset_attribute_error",
         "tests/tests.py"),
        ("Method", "test_get_object_or_404_bad_class",
         "bm25-find.tests.GetListObjectOr404Test.test_get_object_or_404_bad_class",
         "tests/async.py"),
     ].into_iter().enumerate(){let start=i as i32+1;s.node(p,label,name,qn,file,start..=start+1);}
    rebuild(&s);
    s
}
fn noise(root: &Path) -> Server {
    let p = "bm25-noise";
    let s = Server::embedded(p, root);
    for (i, (label, name, qn, file)) in [
        (
            "Function",
            "loadconfig",
            "bm25-noise.app.loadconfig",
            "app/config.py",
        ),
        (
            "File",
            "__file__",
            "bm25-noise.app.config.py",
            "app/config.py",
        ),
        ("Folder", "config", "bm25-noise.app.config", "app/config"),
        (
            "Variable",
            "CONFIG_PATH",
            "bm25-noise.app.config.CONFIG_PATH",
            "app/config.py",
        ),
        ("Project", "bm25-noise", "bm25-noise", ""),
    ]
    .into_iter()
    .enumerate()
    {
        let start = i as i32 + 1;
        s.node(p, label, name, qn, file, start..=start);
    }
    rebuild(&s);
    s
}
#[test]
fn label_filter() {
    isolated(|dir| {
        let s = findability(dir);
        let text = search(
            &s,
            554,
            json!({"project":"bm25-find","query":"Table","label":"Class","limit":5,"format":"json"}),
        );
        check(
            &text,
            &[r#""bm25-find.core.Table.Table","Class""#, r#""total":1"#],
            &[r#""Method""#],
        );
    });
}
#[test]
fn label_window() {
    isolated(|dir| {
        let p = "bm25-label-window";
        let s = Server::embedded(p, dir);
        for i in 0..2001 {
            s.node(
                p,
                "Function",
                "windowneedle",
                &format!("{p}.fn_{i:04}"),
                "many.c",
                i + 1..=i + 1,
            );
        }
        for i in 0..3 {
            s.node(
                p,
                "Class",
                "windowneedle",
                &format!("{p}.cls_{i}"),
                "deeply/nested/package/layout/registry.c",
                i + 1..=i + 1,
            );
        }
        rebuild(&s);
        let query = |label: &str| {
            search(
                &s,
                2386,
                json!({"project":p,"query":"windowneedle","label":label,"limit":10,"format":"json"}),
            )
        };
        check(
            &query("Class"),
            &[
                r#""bm25-label-window.cls_0""#,
                r#""bm25-label-window.cls_2""#,
                r#""total":3"#,
                r#""total_relation":"eq""#,
            ],
            &[r#""Function""#, "candidate_window_saturated"],
        );
        check(
            &query("Function"),
            &[r#""total":2000"#, r#""candidate_window_saturated":true"#],
            &[],
        );
        check(
            &query(r#"Class" OR windowneedle"#),
            &[r#""search_mode":"bm25""#, r#""total":0"#],
            &[],
        );
    });
}
#[test]
fn rank_order() {
    isolated(|root| {
        let s = findability(root);
        let all = search(
            &s,
            2387,
            json!({"project":"bm25-find","query":"table","limit":20,"format":"json"}),
        );
        let methods = search(
            &s,
            2388,
            json!({"project":"bm25-find","query":"table","limit":20,"format":"json","label":"Method"}),
        );
        assert!(methods.contains(r#""total":4"#));
        let order = |text: &str| {
            let mut names = [
                r#""bm25-find.core.Table.Table.unquoted""#,
                r#""bm25-find.core.Table.Table.describe""#,
                r#""bm25-find.tests.SchemaTests.table_references_table_with_same_name""#,
                r#""bm25-find.tests.SchemaTests.table_references_table_with_same_name_mysql""#,
            ];
            names.sort_by_key(|name| text.find(name).unwrap());
            names
        };
        assert_eq!(order(&all), order(&methods));
    });
}
fn noise_query(s: &Server, query: &str, label: Option<&str>) -> String {
    let mut args =
        json!({"project":"bm25-noise","query":query,"limit":10,"format":"json"});
    if let Some(label) = label {
        args["label"] = json!(label);
    }
    search(s, 2423, args)
}
#[test]
fn unranked_labels() {
    isolated(|root| {
        let s = noise(root);
        for (label, qn) in [
            ("File", "bm25-noise.app.config.py"),
            ("Folder", "bm25-noise.app.config"),
            ("Variable", "bm25-noise.app.config.CONFIG_PATH"),
            ("Project", "bm25-noise"),
        ] {
            let text = noise_query(&s, "noise config", Some(label));
            check(
                &text,
                &[
                    r#""search_mode":"bm25""#,
                    &format!(r#""{qn}","{label}""#),
                    r#""total":1,"#,
                    r#""total_relation":"eq""#,
                ],
                &[r#""hint""#],
            );
        }
        check(
            &noise_query(&s, "noise config", None),
            &[r#""bm25-noise.app.loadconfig","Function""#, r#""total":1,"#],
            &[r#""File""#, r#""Folder""#, r#""Variable""#, r#""Project""#],
        );
    });
}
#[test]
fn label_hint() {
    isolated(|root| {
        let s = noise(root);
        let zero = r#""total":0,"#;
        check(
            &noise_query(&s, "config", Some("folder")),
            &[zero, r#""hint":"#, r#"retry with label=\"Folder\""#],
            &[],
        );
        check(
            &noise_query(&s, "config", Some("Widget")),
            &[zero, "get_graph_schema"],
            &[],
        );
        check(
            &noise_query(&s, "zzznomatch", Some("Function")),
            &[zero],
            &[r#""hint""#],
        );
    });
}
#[test]
fn post_window() {
    isolated(|dir| {
        let p = "bm25-post-window";
        let s = Server::embedded(p, dir);
        for i in 0..2001 {
            s.node(
                p,
                "Function",
                "postneedle",
                &format!("{p}.fn_{i:04}"),
                "many.c",
                i + 1..=i + 1,
            );
        }
        for i in 2001..2004 {
            let qn = c(&format!("{p}.rare_{i:04}"));
            let node=Node{project:c"bm25-post-window".as_ptr(),label:c"Function".as_ptr(),name:c"postneedle".as_ptr(),qualified_name:qn.as_ptr(),file_path:c"deeply/nested/package/layout/registry.c".as_ptr(),start_line:i+1,end_line:i+1,properties:cr#"{"kind":"Deployment","obj_key":"apps/Deployment/prod/web"}"#.as_ptr(),..Node::default()};
            // SAFETY: all referenced strings live through insertion into this private store.
            assert!(unsafe { cbm_store_upsert_node(s.store(), &node) } > 0);
        }
        rebuild(&s);
        let query = |mut args: Value, limit: i32, offset: i32| {
            args["project"] = json!(p);
            args["query"] = json!("postneedle");
            args["limit"] = json!(limit);
            args["offset"] = json!(offset);
            args["format"] = json!("json");
            search(&s, 2424, args)
        };
        let path = json!({"file_pattern":"deeply/nested"});
        for filter in [
            path.clone(),
            json!({"kind":"Deployment"}),
            json!({"namespace":"prod"}),
        ] {
            check(
                &query(filter, 10, 0),
                &[
                    r#""search_mode":"bm25""#,
                    r#""bm25-post-window.rare_2001""#,
                    r#""bm25-post-window.rare_2003""#,
                    r#""total":3,"#,
                    r#""total_relation":"eq""#,
                ],
                &[r#""bm25-post-window.fn_"#, "candidate_window_saturated"],
            );
        }
        let first = query(path.clone(), 2, 0);
        let second = query(path, 2, 2);
        assert!(first.contains(r#""returned":2,"#));
        check(&second, &[r#""returned":1,"#, r#""total":3,"#], &[]);
        for i in 2001..2004 {
            let qn = format!("{p}.rare_{i}");
            assert_ne!(first.contains(&qn), second.contains(&qn));
        }
        check(
            &query(json!({}), 10, 0),
            &[r#""total":2000,"#, r#""candidate_window_saturated":true"#],
            &[],
        );
    });
}
#[test]
fn empty_window() {
    isolated(|dir| {
        let p = "bm25-empty-window";
        let s = Server::embedded(p, dir);
        for i in 0..2001 {
            s.node(
                p,
                "Folder",
                "foldneedle",
                &format!("{p}.dir_{i:04}"),
                "d",
                i + 1..=i + 1,
            );
        }
        s.node(
            p,
            "Function",
            "foldneedle",
            "bm25-empty-window.def_2001",
            "deeply/nested/package/layout/registry.c",
            2002..=2002,
        );
        rebuild(&s);
        let text = search(
            &s,
            2425,
            json!({"project":p,"query":"foldneedle","limit":10,"format":"json"}),
        );
        check(
            &text,
            &[
                r#""bm25-empty-window.def_2001","Function""#,
                r#""total":1,"#,
                r#""total_relation":"eq""#,
            ],
            &[r#""Folder""#],
        );
    });
}
#[test]
fn exact_first() {
    isolated(|root| {
        let s = findability(root);
        for (id, query, qn) in [
            (555, "Table", "bm25-find.core.Table.Table"),
            (
                556,
                "get_object_or_404",
                "bm25-find.shortcuts.get_object_or_404",
            ),
        ] {
            let text = search(
                &s,
                id,
                json!({"project":"bm25-find","query":query,"limit":5,"format":"json"}),
            );
            let rows = text.split_once(r#""rows":["#).unwrap().1;
            assert!(rows.starts_with(&format!(r#"["{qn}""#)));
        }
    });
}
#[test]
fn mixed_modes() {
    isolated(|dir| {
        let p = "mixed-search-modes";
        let s = Server::embedded(p, dir);
        s.node(
            p,
            "Function",
            "mixedneedle",
            "mixed-search-modes.mixedneedle",
            "mixed.c",
            1..=1,
        );
        rebuild(&s);
        let raw=s.call("search_graph",json!({"project":p,"query":"mixedneedle","semantic_query":["meaning"],"format":"json"}));
        error(&raw, "query and semantic_query are mutually exclusive");
        assert!(!raw.contains(r#""search_mode":"bm25""#));
        assert!(super::discovery_test::list().contains("Not with query"));
    });
}

fn index_prose(s: &Server) {
    unsafe extern "C" {
        fn cbm_store_fts_rebuild(s: Handle, project: Text, after: i64) -> i32;
    }
    // SAFETY: null selects all projects in this private store.
    assert_eq!(unsafe { cbm_store_fts_rebuild(s.store(), null(), 0) }, 0);
}
fn document(
    s: &Server,
    p: &str,
    label: &str,
    name: &str,
    qn: &str,
    path: &str,
    doc: &str,
) {
    let [project, label, name, qn, path] = [p, label, name, qn, path].map(c);
    let props = c(&json!({"docstring":doc}).to_string());
    let (start_line, end_line) = match label.to_bytes() {
        b"Section" => (1, 20),
        b"Module" => (1, 40),
        _ => (0, 0),
    };
    let row = Node {
        project: project.as_ptr(),
        label: label.as_ptr(),
        name: name.as_ptr(),
        qualified_name: qn.as_ptr(),
        file_path: path.as_ptr(),
        start_line,
        end_line,
        properties: props.as_ptr(),
        ..Node::default()
    };
    // SAFETY: the store copies all fields before the strings are dropped.
    assert!(unsafe { cbm_store_upsert_node(s.store(), &row) } > 0);
}
fn prose(s: &Server, p: &str, query: &str) -> String {
    search(s, 518, json!({"project":p,"query":query,"limit":10}))
}
fn docs(p: &str, query: &str, verify: impl FnOnce(&str)) {
    isolated(|root| {
        let s = Server::embedded(p, root);
        document(
            &s,
            p,
            "Section",
            "Installation",
            "prose.README.Installation",
            "README.md",
            "provisions an ephemeral workstation runner and seeds the cache",
        );
        document(
            &s,
            p,
            "Module",
            "action.yml",
            "prose.action_yml",
            "action.yml",
            "aggregates telemetry from every shard",
        );
        s.node(
            p,
            "Function",
            "telemetryCollector",
            "prose.src.telemetryCollector",
            "src/collect.c",
            3..=9,
        );
        index_prose(&s);
        verify(&prose(&s, p, query));
    });
}
#[test]
fn section() {
    docs("prose518", "ephemeral", |text| {
        check(
            text,
            &["search_mode: bm25", "prose.README.Installation", "Section"],
            &[],
        )
    });
}
#[test]
fn module() {
    docs("prose519", "shard", |text| {
        check(text, &["prose.action_yml", "Module"], &[])
    });
}
#[test]
fn total() {
    docs("prosecount", "telemetry", |text| {
        for field in ["total: ", "results: "] {
            assert_eq!(
                text.split_once(field).unwrap().1.split_whitespace().next(),
                Some("2")
            );
        }
        check(
            text,
            &["prose.action_yml", "prose.src.telemetryCollector"],
            &[],
        );
    });
}
#[test]
fn identifier() {
    isolated(|dir| {
        let p = "prose-rank";
        let s = Server::embedded(p, dir);
        s.node(p, "Function", "reconcile", "pr.a.reconcile", "a.c", 0..=0);
        document(
            &s,
            p,
            "Function",
            "zzz",
            "pr.b.zzz",
            "b.c",
            "reconcile the ledger",
        );
        index_prose(&s);
        let text = prose(&s, p, "reconcile");
        assert!(
            text.find("pr.a.reconcile").unwrap()
                < text.find("pr.b.zzz").unwrap()
        );
    });
}
#[test]
fn legacy_index() {
    isolated(|cache| {
        let p = "legacyfts";
        let db = rusqlite::Connection::open(cache.join("legacyfts.db")).unwrap();
        db.execute_batch("CREATE VIRTUAL TABLE nodes_fts USING fts5(name, qualified_name, label, file_path, content='', tokenize='unicode61 remove_diacritics 2');").unwrap();
        drop(db);
        // SAFETY: use the private on-disk project, transferring ownership to Server.
        let s = unsafe {
            let raw = cbm_mcp_server_new(c"legacyfts".as_ptr());
            assert!(!raw.is_null());
            cbm_mcp_server_set_project(raw, c"legacyfts".as_ptr());
            Server(raw, Box::default())
        };
        upsert(s.store(), p, cache);
        document(
            &s,
            p,
            "Function",
            "reconcile",
            "legacy.a.reconcile",
            "a.c",
            "prose that cannot be indexed here",
        );
        index_prose(&s);
        check(
            &prose(&s, p, "reconcile"),
            &["search_mode: bm25", "legacy.a.reconcile"],
            &[],
        );
        assert!(!prose(&s, p, "indexed").contains("legacy.a.reconcile"));
    });
}
