use super::*;

#[test]
fn vocabulary() {
    unsafe extern "C" {
        fn cbm_mcp_edge_strategy_class(strategy: Text) -> Text;
    }
    let classify = |name: Option<&str>| {
        let name = name.map(c);
        // SAFETY: the input is borrowed through classification and classes are static.
        unsafe {
            crate::request::optional(cbm_mcp_edge_strategy_class(
                name.as_ref().map_or(null(), |n| n.as_ptr()),
            ))
            .map(|v| v.to_str().unwrap())
        }
    };
    for (class, names) in [
        (
            "lsp",
            "lsp_direct lsp_base_dispatch lsp_embed_dispatch lsp_implicit_this lsp_inherited_dispatch lsp_method_dispatch lsp_proc_macro lsp_smart_ptr_dispatch lsp_strategy_cross_file lsp_trait_dispatch lsp_type_dispatch lsp_virtual_dispatch",
        ),
        (
            "language_rule",
            "php_self_static php_static_resolved perl_method_static perl_method_typed",
        ),
        (
            "heuristic",
            "callee_suffix field_type_hint service_pattern fastapi_depends some_future_resolver",
        ),
        ("unresolved", "lsp_unresolved unknown"),
    ] {
        for name in names.split_whitespace() {
            assert_eq!(classify(Some(name)), Some(class), "{name}");
        }
    }
    assert_eq!(classify(None), None);
    assert_eq!(classify(Some("")), None);
}
fn fixture(project: &str, confidence: Value, run: impl FnOnce(&Server)) {
    isolated(|root| {
        let s = Server::embedded(project, root);
        let caller = s.node(
            project,
            "Function",
            "caller",
            &format!("{project}.src.caller"),
            "src/a.c",
            1..=5,
        );
        let target = s.node(
            project,
            "Function",
            "target",
            &format!("{project}.src.target"),
            "src/a.c",
            10..=20,
        );
        let props = json!({"callee":"target","confidence":confidence,"strategy":"lsp_trait_dispatch","candidates":1});
        s.insert_edge(
            project,
            caller,
            target,
            "CALLS",
            Some(&props.to_string()),
        );
        run(&s);
    });
}
#[test]
fn unreadable() {
    fixture("badconf-proj", Value::Null, |s| {
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":93,"method":"tools/call","params":{"name":"trace_path","arguments":{"function_name":"caller","project":"badconf-proj","direction":"outbound","include_evidence":true}}}"#);
        check(&content(&raw), &["target", "lsp"], &["0.00"]);
    });
}
#[test]
fn opt_in() {
    fixture("ev-proj", json!(0.95), |s| {
        let send = |id: i32, args: &Value| {
            content(&s.reply(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"trace_path","arguments":args}}).to_string()))
        };
        let mut args = json!({"function_name":"caller","project":"ev-proj","direction":"outbound"});
        check(&send(91, &args), &["target"], &["lsp", "0.95"]);
        args["include_evidence"] = json!(true);
        check(
            &send(92, &args),
            &["target", "lsp", "0.95"],
            &["lsp_trait_dispatch"],
        );
        args["format"] = json!("json");
        let text = send(93, &args);
        assert!(!text.contains("lsp_trait_dispatch"));
        let data: Value = serde_json::from_str(&text).unwrap();
        let leg = &data["callees"];
        assert_eq!(
            leg["cols"],
            json!(["name", "hop", "strategy", "confidence"])
        );
        let (_, row) = grouped_row(leg, "target");
        assert_eq!(row.as_array().unwrap().len(), 4);
        assert_eq!(row[1], 1);
        assert_eq!(row[2], "lsp");
        assert_eq!((row[3].as_f64().unwrap() * 100.0) as i32, 95);
    });
}
fn hash(s: &Server, project: &str, file: &str) {
    unsafe extern "C" {
        fn cbm_store_upsert_file_hash(
            s: Handle,
            p: Text,
            file: Text,
            hash: Text,
            mtime: i64,
            size: i64,
        ) -> i32;
    }
    // SAFETY: the fixture borrows the paths only during this insert.
    assert_eq!(
        unsafe {
            cbm_store_upsert_file_hash(
                s.store(),
                c(project).as_ptr(),
                c(file).as_ptr(),
                c"fixture".as_ptr(),
                0,
                0,
            )
        },
        0
    );
}
fn record(
    s: &Server,
    project: &str,
    file: &str,
    detail: &str,
    time: Option<&CStr>,
) {
    use crate::store_coverage_ffi::{Meta, Row};
    unsafe extern "C" {
        fn cbm_store_coverage_replace_ex(
            s: Handle,
            p: Text,
            rows: *const Row,
            n: i32,
            meta: *const Meta,
        ) -> i32;
    }
    let [file, detail] = [file, detail].map(c);
    let row = Row {
        fields: [file.as_ptr(), c"unresolved_calls".as_ptr(), detail.as_ptr()],
    };
    let meta = Meta {
        fields: [
            null(),
            c"fixture".as_ptr(),
            c"full".as_ptr(),
            time.map_or(null(), CStr::as_ptr),
            c"complete".as_ptr(),
        ],
        version: 5,
        hashes: true,
        unresolved: true,
        ..Meta::default()
    };
    // SAFETY: the single row and metadata remain valid until the transaction ends.
    assert_eq!(
        unsafe {
            cbm_store_coverage_replace_ex(
                s.store(),
                c(project).as_ptr(),
                &row,
                1,
                &meta,
            )
        },
        0
    );
}
fn relations(s: &Server, project: &str, outbound: &str, inbound: &str) {
    for (direction, field, expected) in [
        ("outbound", "callees_total_relation", outbound),
        ("inbound", "callers_total_relation", inbound),
    ] {
        let data=inner(&s.call("trace_path",json!({"project":project,"function_name":"run","direction":direction,"format":"json"})));
        assert_eq!(data[field], expected);
    }
}
#[test]
fn unrelated() {
    isolated(|root| {
        let project = "bounded-trace";
        let s = Server::embedded(project, root);
        s.node(
            project,
            "Function",
            "run",
            "bounded-trace.run",
            "clean.js",
            1..=4,
        );
        hash(&s, project, "unrelated.js");
        record(
            &s,
            project,
            "unrelated.js",
            r#"[{"caller":"bounded-trace.other","leaf":"other","candidate":"bounded-trace.other"}]"#,
            None,
        );
        unsafe extern "C" {
            fn cbm_store_exec(s: Handle, sql: Text) -> i32;
        }
        // SAFETY: the SQL literal only modifies this test's embedded store.
        assert_eq!(
            unsafe {
                cbm_store_exec(s.store(),c"UPDATE index_coverage SET detail='broken json' WHERE project='bounded-trace';".as_ptr())
            },
            0
        );
        relations(&s, project, "eq", "eq");
    });
}
#[test]
fn truncated() {
    isolated(|root| {
        let project = "truncated-trace";
        let s = Server::embedded(project, root);
        s.node(
            project,
            "Function",
            "run",
            "truncated-trace.run",
            "clean.js",
            1..=4,
        );
        for file in ["unrelated.js", "clean.js"] {
            hash(&s, project, file);
        }
        for detail in [r#"[{"truncated":true}]"#, "[null]", "broken json"] {
            for (file, expected) in
                [("unrelated.js", "eq"), ("clean.js", "unknown")]
            {
                record(&s, project, file, detail, None);
                relations(&s, project, expected, "unknown");
            }
        }
    });
}

#[test]
fn unresolved() {
    isolated(|root| {
        let p = "unresolved-trace";
        let s = Server::embedded(p, root);
        s.node(
            p,
            "Function",
            "run",
            "unresolved-trace.service.run",
            "service.js",
            1..=4,
        );
        s.node(
            p,
            "Function",
            "buscar",
            "unresolved-trace.client.buscar",
            "client.js",
            1..=2,
        );
        hash(&s, p, "service.js");
        let send = |id: i32, tool: &str, arguments: Value| {
            content(&s.reply(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":arguments}}).to_string()))
        };
        let trace = |id, name: &str, direction: &str| {
            send(
                id,
                "trace_path",
                json!({"project":p,"function_name":name,"direction":direction,"format":"json"}),
            )
        };
        let unknown = r#""callees_total_relation":"unknown""#;
        assert!(trace(0, "run", "outbound").contains(unknown));
        record(
            &s,
            p,
            "service.js",
            r#"[{"caller":"unresolved-trace.service.run","leaf":"buscar","start_byte":42,"end_byte":59,"line":3,"candidate":"unresolved-trace.client.buscar","reason":"method_not_in_registry"}]"#,
            Some(c"2026-09-24T00:00:00Z"),
        );
        assert!(trace(1, "run", "outbound").contains(unknown));
        assert!(
            trace(2, "buscar", "inbound")
                .contains(r#""callers_total_relation":"unknown""#)
        );
        s.node(
            p,
            "Function",
            "buscar",
            "unresolved-trace.other.buscar",
            "other.js",
            1..=2,
        );
        assert!(
            trace(20, "unresolved-trace.other.buscar", "inbound")
                .contains(r#""callers_total_relation":"eq""#)
        );
        let coverage = send(
            3,
            "check_index_coverage",
            json!({"project":p,"paths":["service.js"],"diagnostics":"full","format":"json"}),
        );
        check(
            &coverage,
            &[r#""status":"unresolved_calls""#, "method_not_in_registry"],
            &[],
        );
        let imports = send(
            4,
            "trace_path",
            json!({"project":p,"function_name":"run","direction":"outbound","edge_types":["IMPORTS"],"format":"json"}),
        );
        assert!(imports.contains(r#""callees_total_relation":"eq""#));
    });
}
#[test]
fn project_symbol() {
    isolated(|root| {
        let p = "project-symbol-trace";
        let s = Server::embedded(p, root);
        s.node(
            p,
            "Function",
            "run",
            "project-symbol-trace.service.run",
            "service.js",
            1..=4,
        );
        s.node(
            p,
            "Function",
            "buscar",
            "project-symbol-trace.client.buscar",
            "client.js",
            0..=0,
        );
        s.node(
            p,
            "Class",
            "Cliente",
            "project-symbol-trace.client.Cliente",
            "client.js",
            0..=0,
        );
        upsert(s.store(), "other-project", &root.join("other-project"));
        s.node(
            "other-project",
            "Function",
            "foreignOnly",
            "other-project.client.foreignOnly",
            "client.js",
            0..=0,
        );
        for label in
            ["File", "Folder", "Project", "Module", "Package", "Section"]
        {
            let name = format!("external{label}");
            let qn = c(&format!("{p}.{name}"));
            let name = c(&name);
            let label = c(label);
            let row = Node {
                project: c"project-symbol-trace".as_ptr(),
                label: label.as_ptr(),
                name: name.as_ptr(),
                qualified_name: qn.as_ptr(),
                ..Node::default()
            };
            // SAFETY: the store copies the live fields, with an absent file path.
            assert!(unsafe { cbm_store_upsert_node(s.store(), &row) } > 0);
        }
        hash(&s, p, "service.js");
        for leaf in "printf foreignOnly Buscar externalFile externalFolder externalProject externalModule externalPackage externalSection buscar Cliente".split_whitespace(){
 let detail=json!([{"caller":"project-symbol-trace.service.run","leaf":leaf,"start_byte":42,"end_byte":59,"line":3,"reason":"method_not_in_registry"}]);
 record(&s,p,"service.js",&detail.to_string(),Some(c"2026-09-29T00:00:00Z"));
 let text=content(&s.reply(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"trace_path","arguments":{"project":"project-symbol-trace","function_name":"run","direction":"outbound","format":"json"}}}"#));
 let data:Value=serde_json::from_str(&text).unwrap();
 assert_eq!(data["callees_total_relation"],if matches!(leaf,"buscar"|"Cliente"){"unknown"}else{"eq"},"{leaf}");
 assert_eq!(data["callees_total"],0);
 }
    });
}

#[test]
fn predecessor() {
    isolated(|dir| {
        let p = "trace-predecessor";
        let s = Server::embedded(p, dir);
        let wrong = s.node(
            p,
            "Function",
            "wrong_target",
            "trace-predecessor.wrong_target",
            "src/wrong.c",
            1..=2,
        );
        let caller = s.node(
            p,
            "Function",
            "caller",
            "trace-predecessor.caller",
            "src/caller.c",
            3..=4,
        );
        let root = s.node(
            p,
            "Function",
            "root",
            "trace-predecessor.root",
            "src/root.c",
            5..=6,
        );
        assert!(wrong < caller && caller < root);
        for (from, to, e, strategy, confidence) in [
            (caller, wrong, "decoy", "callee_suffix", 0.1),
            (wrong, root, "other", "callee_suffix", 0.2),
            (caller, root, "correct", "lsp_trait_dispatch", 0.9),
        ] {
            let props = json!({"args":[{"e":e}],"strategy":strategy,"confidence":confidence});
            s.insert_edge(p, from, to, "CALLS", Some(&props.to_string()));
        }
        let text=content(&s.call("trace_path",json!({"project":p,"function_name":"root","direction":"inbound","mode":"data_flow","include_evidence":true,"format":"json"})));
        let data: Value = serde_json::from_str(&text).unwrap();
        let (_, row) = grouped_row(&data["callers"], "caller");
        assert_eq!(row[1], 1);
        assert!(row[4].is_array());
        assert_eq!(row[4][0]["e"], "correct");
        assert_eq!(row[2], "lsp");
        assert_eq!((row[3].as_f64().unwrap() * 10.0) as i32, 9);
        assert!(!text.contains("decoy"));
    });
}

#[test]
fn optional_modes() {
    isolated(|dir| {
        let p = "ev-align";
        let s = Server::embedded(p, dir);
        let caller = s.node(
            p,
            "Function",
            "caller",
            "ev-align.src.caller",
            "src/caller.c",
            1..=5,
        );
        let target = s.node(
            p,
            "Function",
            "target",
            "ev-align.src.target",
            "src/target.c",
            10..=20,
        );
        let dotless = s.node(
            p,
            "Function",
            "dotless_target",
            "dotless_target",
            "tests/test_target.c",
            1..=4,
        );
        s.insert_edge(p,caller,target,"CALLS",Some(r#"{"args":[{"i":0,"e":"payload"}],"confidence":0.95,"strategy":"lsp_trait_dispatch"}"#));
        s.insert_edge(p,caller,dotless,"CALLS",Some(r#"{"args":[{"i":1,"e":"fixture"}],"confidence":0.5,"strategy":"callee_suffix"}"#));
        let trace = |mut args: Value| {
            args["project"] = json!(p);
            args["function_name"] = json!("caller");
            args["direction"] = json!("outbound");
            args["include_tests"] = json!(true);
            content(&s.call("trace_path", args))
        };
        let raw = trace(
            json!({"mode":"data_flow","risk_labels":true,"include_evidence":true,"format":"json"}),
        );
        let data: Value = serde_json::from_str(&raw).unwrap();
        let leg = &data["callees"];
        assert_eq!(
            leg["qn_rule"],
            r#"qn = qn_prefix == "" ? name : qn_prefix + "." + name"#
        );
        assert_eq!(
            leg["cols"],
            json!([
                "name",
                "hop",
                "risk",
                "test",
                "strategy",
                "confidence",
                "args"
            ])
        );
        let (_, row) = grouped_row(leg, "target");
        assert_eq!(row.as_array().unwrap().len(), 7);
        assert_eq!(row[1], 1);
        assert_eq!(row[2], "CRITICAL");
        assert_eq!(row[3], false);
        assert_eq!(row[4], "lsp");
        assert_eq!((row[5].as_f64().unwrap() * 100.0) as i32, 95);
        assert_eq!(row[6].as_array().unwrap().len(), 1);
        assert_eq!(row[6][0]["e"], "payload");
        let (prefix, row) = grouped_row(leg, "dotless_target");
        assert_eq!(prefix, "");
        assert_eq!(row.as_array().unwrap().len(), 7);
        assert_eq!(row[3], true);
        assert_eq!(row[4], "heuristic");
        assert_eq!((row[5].as_f64().unwrap() * 10.0) as i32, 5);
        check(
            &trace(json!({"risk_labels":true})),
            &[
                "(cols: qn hop risk test)",
                "ev-align.src.target 1 CRITICAL false",
            ],
            &["strategy", "0.95"],
        );
        check(
            &trace(json!({"risk_labels":true,"include_evidence":true})),
            &[
                "(cols: qn hop risk test strategy confidence)",
                "ev-align.src.target 1 CRITICAL false lsp 0.95",
                "dotless_target 1 CRITICAL true heuristic 0.5",
            ],
            &[],
        );
        check(
            &trace(json!({"mode":"data_flow","include_evidence":true})),
            &[
                "(cols: qn hop test strategy confidence args)",
                "lsp 0.95",
                "heuristic 0.5",
            ],
            &[],
        );
        check(
            &trace(json!({"include_evidence":true})),
            &[
                "(cols: qn hop test strategy confidence)",
                "ev-align.src.target 1 false lsp 0.95",
                "dotless_target 1 true heuristic 0.5",
            ],
            &["qn = group prefix"],
        );
    });
}

#[test]
fn header_order() {
    isolated(|root| {
        let p = "ev-order";
        let s = Server::embedded(p, root);
        let caller = s.node(
            p,
            "Function",
            "caller",
            "ev-order.src.caller",
            "src/a.c",
            1..=5,
        );
        let target = s.node(
            p,
            "Function",
            "target",
            "ev-order.src.target",
            "src/a.c",
            10..=20,
        );
        s.insert_edge(p,caller,target,"CALLS",Some(r#"{"callee":"target","confidence":0.95,"strategy":"lsp_trait_dispatch","candidates":1,"args":["x"]}"#));
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":94,"method":"tools/call","params":{"name":"trace_path","arguments":{"function_name":"caller","project":"ev-order","direction":"outbound","include_evidence":true,"mode":"data_flow","format":"json"}}}"#);
        let data: Value = serde_json::from_str(&content(&raw)).unwrap();
        let leg = &data["callees"];
        assert_eq!(
            leg["cols"],
            json!(["name", "hop", "strategy", "confidence", "args"])
        );
        let row = leg["groups"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["rows"].as_array().into_iter().flatten())
            .find(|r| r[1].as_i64().unwrap_or(0) >= 1)
            .unwrap();
        assert_eq!(row.as_array().unwrap().len(), 5);
        assert_eq!(row[2], "lsp");
        assert!(row[3].is_number());
        assert!(row[4].is_array());
        let tree=s.reply(r#"{"jsonrpc":"2.0","id":95,"method":"tools/call","params":{"name":"trace_path","arguments":{"function_name":"caller","project":"ev-order","direction":"outbound","include_evidence":true,"risk_labels":true}}}"#);
        check(
            &content(&tree),
            &["strategy", "confidence", "lsp", "0.95"],
            &["lsp_trait_dispatch"],
        );
    });
}
