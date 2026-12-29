use super::*;
const TOOL: &str = "search_graph";
#[test]
fn empty_store() {
    isolated(|_| {
        let raw=Server::new().reply(r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"search_graph","arguments":{"label":"Function","limit":10}}}"#);
        assert!(raw.contains(r#""result""#));
    });
}
#[test]
fn combined_filters() {
    let filtered_hint = Some(
        "No results match the current filters; broaden or remove filters and retry.",
    );
    let core_hint =
        Some("Core qn/name/label/file/lines fields are already present.");
    let semantic_hint = Some(
        "No semantic matches; use a moderate/full index or broader keywords.",
    );
    let cases = [
        (
            json!({"label":"Function","name_pattern":"^entry$"}),
            1usize,
            None,
            false,
        ),
        (
            json!({"label":"Function","name_pattern":"^entry$","file_pattern":"src/*.c","qn_pattern":"^hint1366[.]src[.]entry$","relationship":"CALLS","min_degree":1,"max_degree":1}),
            1usize,
            None,
            false,
        ),
        (
            json!({"label":"Function","file_pattern":"missing-file-sentinel/*"}),
            0usize,
            filtered_hint,
            false,
        ),
        (
            json!({"label":"Function","name_pattern":"^entry$","qn_pattern":"missing-qn-sentinel"}),
            0usize,
            filtered_hint,
            false,
        ),
        (
            json!({"label":"Function","name_pattern":"^entry$","relationship":"IMPORTS"}),
            0usize,
            filtered_hint,
            false,
        ),
        (
            json!({"label":"Function","name_pattern":"^entry$","min_degree":2}),
            0usize,
            filtered_hint,
            false,
        ),
        (
            json!({"label":"Function","name_pattern":"^entry$","max_degree":0}),
            0usize,
            filtered_hint,
            false,
        ),
        (
            json!({"label":"Function","name_pattern":"^entry$","exclude_entry_points":true}),
            0usize,
            filtered_hint,
            false,
        ),
        (
            json!({"label":"Function","name_pattern":"^entry$","file_pattern":"missing-file-sentinel/*","qn_pattern":"missing-qn-sentinel"}),
            0usize,
            filtered_hint,
            false,
        ),
        (
            json!({"file_pattern":"missing-file-sentinel/*"}),
            0usize,
            filtered_hint,
            false,
        ),
        (
            json!({"label":"Function","name_pattern":"^entry$","fields":["name","file"]}),
            1usize,
            core_hint,
            false,
        ),
        (
            json!({"semantic_query":["hint1366-no-vectors"]}),
            0usize,
            semantic_hint,
            true,
        ),
    ];
    isolated(|root| {
        let project = "hint1366";
        let s = Server::embedded(project, root);
        let entry = s.node(
            project,
            "Function",
            "entry",
            "hint1366.src.entry",
            "src/entry.c",
            1..=3,
        );
        let target = s.node(
            project,
            "Method",
            "target",
            "hint1366.src.target",
            "src/target.c",
            1..=2,
        );
        s.edge(project, entry, target, "CALLS");
        for format in ["tree", "json"] {
            for (mut args, total, hint, semantic) in cases.clone() {
                args["project"] = json!(project);
                args["format"] = json!(format);
                assert!(args.to_string().len() < 1024);
                let raw = s.call(TOOL, args);
                let v: Value = serde_json::from_str(&raw).unwrap();
                assert_eq!(v["isError"], false);
                assert_eq!(v["content"].as_array().unwrap().len(), 1);
                assert_eq!(v["content"][0]["type"], "text");
                let text = v["content"][0]["text"].as_str().unwrap();
                if format == "json" {
                    let data: Value = serde_json::from_str(text).unwrap();
                    assert_eq!(data["total"], total);
                    assert_eq!(data["count"], total);
                    let groups = data["groups"].as_array().unwrap();
                    assert_eq!(groups.len(), total);
                    if total == 1 {
                        let group = &groups[0];
                        assert_eq!(group["qn_prefix"], "hint1366.src");
                        assert_eq!(group["file"], "src/entry.c");
                        let rows = group["rows"].as_array().unwrap();
                        assert_eq!(rows.len(), 1);
                        assert_eq!(rows[0][0], "entry");
                        assert_eq!(rows[0][1], "Function");
                    }
                    assert_eq!(data.get("hint").cloned(), hint.map(Value::from));
                } else {
                    check(
                        text,
                        &[
                            &format!("total: {total}\n"),
                            &format!("returned: {total}\n"),
                        ],
                        &[],
                    );
                    if semantic {
                        check(text, &["semantic: 0"], &["results:"]);
                    } else {
                        assert!(text.contains(&format!("results: {total}")));
                    }
                    if total == 1 {
                        check(text, &["entry", "Function", "src/entry.c"], &[]);
                    }
                    if let Some(hint) = hint {
                        assert!(text.contains(hint));
                    } else {
                        assert!(!text.contains("hint:"));
                    }
                }
                check(
                    text,
                    &[],
                    &[
                        "No nodes have this label",
                        "check spelling",
                        "broaden name_pattern",
                        "missing-file-sentinel",
                        "missing-qn-sentinel",
                    ],
                );
            }
        }
    });
}
#[test]
fn semantic_only() {
    isolated(|root| {
        let project = "semantic-only";
        let s = Server::embedded(project, root);
        s.node(
            project,
            "Function",
            "unrelated_node",
            "semantic-only.unrelated_node",
            "unrelated.c",
            1..=2,
        );
        let mut args =
            json!({"project":project,"semantic_query":["publish"],"limit":5});
        assert!(
            !content(&s.call(TOOL, args.clone())).contains("unrelated_node")
        );
        args["format"] = json!("json");
        check(
            &content(&s.call(TOOL, args)),
            &[r#""total":0"#, r#""count":0"#, r#""groups":[]"#],
            &["unrelated_node"],
        );
    });
}
#[test]
fn dotless() {
    isolated(|root| {
        let project = "search-dotless-qn";
        let s = Server::embedded(project, root);
        let qn = "__route__ANY__/api/adr";
        s.node(project, "Route", "dotless_route", qn, "src/routes.c", 7..=7);
        let mut args = json!({"project":project,"name_pattern":"dotless_route"});
        check(
            &content(&s.call(TOOL, args.clone())),
            &[
                "(cols: qn label file lines in out)",
                "__route__ANY__/api/adr Route src/routes.c 7-7",
            ],
            &["group prefix", ".__route__ANY__/api/adr"],
        );
        args["format"] = json!("json");
        let result = inner(&s.call(TOOL, args));
        assert_eq!(
            result["qn_rule"],
            r#"qn = qn_prefix == "" ? name : qn_prefix + "." + name"#
        );
        let groups = result["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["qn_prefix"], "");
        let rows = groups[0]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][0], qn);
    });
}
#[test]
fn ties() {
    isolated(|root| {
        let project = "search-group-order";
        let s = Server::embedded(project, root);
        let cases = [
            ("a/app/app.go", "p.z"),
            ("a/app/app.go", "p.zz"),
            ("z/app/app.go", "p.a"),
        ];
        for (file, prefix) in cases.into_iter().rev() {
            s.node(
                project,
                "Function",
                "BeginBlocker",
                &format!("{prefix}.BeginBlocker"),
                file,
                0..=0,
            );
        }
        for degree in [false, true] {
            for (offset, (file, prefix)) in cases.into_iter().enumerate() {
                let mut args = json!({"project":project,"name_pattern":"^BeginBlocker$","file_pattern":"app/app.go","format":"json","limit":1,"offset":offset});
                if degree {
                    args["min_degree"] = json!(0);
                }
                let data = inner(&s.call(TOOL, args));
                let groups = data["groups"].as_array().unwrap();
                assert_eq!(groups.len(), 1);
                assert_eq!(groups[0]["file"], file);
                assert_eq!(groups[0]["qn_prefix"], prefix);
                assert_eq!(data["total"], cases.len());
                let more = offset + 1 < cases.len();
                assert_eq!(data["has_more"], more);
                if more {
                    assert_eq!(data["next_offset"], offset + 1);
                }
            }
        }
    });
}
#[test]
fn swift_overloads() {
    isolated(|root| {
        let project = "swift-overloads";
        let s = Server::embedded(project, root);
        let [flag, name, target, caller] = [
            ("work", "swift-overloads.Service.work(flag:Bool)", 5..=7),
            ("work", "swift-overloads.Service.work(name:String)", 10..=12),
            ("target", "swift-overloads.Sink.target()", 10..=12),
            (
                "onlyCallsOverloadB",
                "swift-overloads.Caller.onlyCallsOverloadB()",
                10..=12,
            ),
        ]
        .map(|(name, qn, lines)| {
            s.node(project, "Method", name, qn, "Sources/Service.swift", lines)
        });
        s.edge(project, flag, target, "CALLS");
        s.edge(project, caller, name, "CALLS");
        let result = inner(&s.call(
            TOOL,
            json!({"project":project,"name_pattern":"^work$","format":"json"}),
        ));
        assert_eq!(result["total"], 2);
        let (prefix, row) = grouped_row(&result, "work(flag:Bool)");
        assert_eq!(prefix, "swift-overloads.Service");
        assert_eq!(row[2], "5-7");
        assert_eq!(grouped_row(&result, "work(name:String)").1[2], "10-12");
        let trace=inner(&s.call("trace_path",json!({"project":project,"function_name":"target","direction":"inbound","depth":3,"format":"json"})));
        assert_eq!(trace["callers_total"], 1);
        assert_eq!(grouped_row(&trace["callers"], "work(flag:Bool)").1[1], 1);
    });
}
#[test]
fn properties() {
    snippet(|s, _| {
        let search = |id: i32, fields: &[&str], structured: bool| {
            let mut args = json!({"project":"test-project","label":"Function","name_pattern":"HandleRequest","limit":5});
            if !fields.is_empty() {
                args["fields"] = json!(fields);
            }
            if structured {
                args["format"] = json!("json");
            }
            s.reply(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":TOOL,"arguments":args}}).to_string())
        };
        let reply = search(42, &[], false);
        assert!(!reply.contains(r#""structuredContent""#));
        check(
            &content(&reply),
            &[
                "results:",
                "(cols: qn label file lines in out)",
                "HandleRequest",
            ],
            &["func HandleRequest", "is_exported"],
        );
        check(
            &content(&search(43, &["signature"], false)),
            &[
                "(rows: name label lines in out signature;",
                r#""func HandleRequest() error""#,
            ],
            &[],
        );
        check(
            &content(&search(431, &["base_classes"], false)),
            &["base_classes", "HandlerBase", "Audited"],
            &[],
        );
        check(
            &content(&search(44, &["signature", "base_classes"], true)),
            &[
                r#""qn_prefix""#,
                r#""cols""#,
                r#""rows""#,
                r#""signature""#,
                "func HandleRequest",
                r#""base_classes""#,
                r#"["HandlerBase","Audited"]"#,
            ],
            &["is_exported"],
        );
    });
}
#[test]
fn internal_fields() {
    snippet(|s, _| {
        let node=Node{project:c"test-project".as_ptr(),label:c"Function".as_ptr(),name:c"fpCarrier".as_ptr(),qualified_name:c"test-project.src.fpCarrier".as_ptr(),file_path:c"src/fp.go".as_ptr(),start_line:1,end_line:2,properties:cr#"{"fp":"FPSENTINEL00","sp":"SPSENTINEL00","bt":"BTSENTINEL00","complexity":7}"#.as_ptr(),..Node::default()};
        // SAFETY: the embedded store copies the node and all fields are static.
        assert!(unsafe { cbm_store_upsert_node(s.store(), &node) } > 0);
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":45,"method":"tools/call","params":{"name":"search_graph","arguments":{"project":"test-project","name_pattern":"fpCarrier","fields":["fp","sp","bt","complexity"],"limit":5}}}"#);
        check(
            &content(&raw),
            &["fpCarrier", "complexity"],
            &["FPSENTINEL00", "SPSENTINEL00", "BTSENTINEL00"],
        );
    });
}
