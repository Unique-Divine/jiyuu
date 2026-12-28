use super::*;

const TOOL: &str = "get_code_snippet";
const PROJECT: &str = "test-project";
const HANDLER: &str = "test-project.cmd.server.main.HandleRequest";
const ORDER: &str = "test-project.cmd.server.main.ProcessOrder";

fn request(id: i32, args: Value, expected: &str) {
    isolated(|_| {
        let rpc = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":TOOL,"arguments":args}});
        let r = Server::new().reply(&rpc.to_string());
        assert!(r.contains(expected), "{r}");
    });
}
#[test]
fn missing_name() {
    request(31, json!({}), "required");
}
#[test]
fn unknown_project() {
    request(
        32,
        json!({"qualified_name":"nonexistent.func","project":"nonexistent"}),
        "not found",
    );
}

fn get(s: &Server, name: &str) -> String {
    content(&s.call(
        TOOL,
        json!({"project":PROJECT,"qualified_name":name,"format":"json"}),
    ))
}
fn lookup(name: &str, required: &[&str], excluded: &[&str]) {
    snippet(|s, _| check(&get(s, name), required, excluded));
}
#[test]
fn exact() {
    lookup(
        HANDLER,
        &[
            r#""name":"HandleRequest""#,
            r#""source""#,
            r#""callers":0"#,
            r#""callees":2"#,
        ],
        &[r#""match_method""#, r#""signature""#, r#""return_type""#],
    );
}

#[test]
fn candidate_links() {
    use crate::store_doc_candidates_ffi::Row;
    snippet(|s, _| {
        let section = c"test-project.README.Orders";
        s.node(
            PROJECT,
            "Section",
            "Orders",
            section.to_str().unwrap(),
            "README.md",
            1..=4,
        );
        let candidate = |target: &CStr, rank, score, p, evidence: &CStr| Row {
            section: section.as_ptr(),
            target: target.as_ptr(),
            rank,
            score,
            p,
            evidence: evidence.as_ptr(),
        };
        let rows=[
 candidate(c"test-project.cmd.server.main.HandleRequest",2,0.25,0.36,cr#"{"shared_terms":2,"name_tokens":0}"#),
 candidate(c"test-project.cmd.server.main.ProcessOrder",1,0.45,0.548,cr#"{"shared_terms":5,"name_tokens":2,"kind":"function","position":"local"}"#),
 candidate(c"test-project.gone.Missing",3,0.31,0.42,cr#"{"shared_terms":1,"name_tokens":0}"#)
 ];
        // SAFETY: the strings are static and the store copies all three rows.
        let rc = unsafe {
            super::outline_test::cbm_store_doc_candidates_replace(
                s.store(),
                c"test-project".as_ptr(),
                rows.as_ptr(),
                3,
            )
        };
        assert_eq!(rc, 0);
        let doc: Value =
            serde_json::from_str(&get(s, "test-project.README.Orders")).unwrap();
        let about = doc["possibly_about"].as_array().unwrap();
        assert_eq!(about.len(), 2);
        let first = &about[0];
        assert_eq!(first["qualified_name"], ORDER);
        assert!((first["p"].as_f64().unwrap() - 0.548).abs() < 1e-9);
        assert_eq!(first["shared_terms"], 5);
        assert_eq!(first["start_line"], 7);
        assert_eq!(first["label"], "Function");
        assert_eq!(first["kind"], "function");
        assert_eq!(first["position"], "local");
        assert_eq!(about[1]["qualified_name"], HANDLER);
        assert!(doc.get("candidates_note").is_some());
        let order: Value = serde_json::from_str(&get(s, ORDER)).unwrap();
        let sections = order["possibly_described_in"].as_array().unwrap();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0]["section"], "test-project.README.Orders");
        assert_eq!(sections[0]["file_path"], "README.md");
        check(
            &get(s, "test-project.cmd.server.Run"),
            &[],
            &["possibly_", "candidates_note"],
        );
    });
}
#[test]
fn suffix() {
    lookup(
        "main.HandleRequest",
        &[
            r#""name":"HandleRequest""#,
            r#""match_method":"suffix""#,
            r#""source""#,
        ],
        &[],
    );
}
#[test]
fn unique() {
    lookup(
        "ProcessOrder",
        &[
            r#""name":"ProcessOrder""#,
            r#""match_method":"suffix""#,
            r#""source""#,
        ],
        &[],
    );
}
#[test]
fn macro_namespace() {
    snippet(|s, _| {
        let fenced = "test-project.lib.cfg.MAX_LEN#macro";
        let ty = "test-project.lib.xx.state_t";
        s.node(PROJECT, "Macro", "MAX_LEN", fenced, "main.go", 7..=8);
        s.node(PROJECT, "Type", "state_t", ty, "main.go", 3..=3);
        s.node(
            PROJECT,
            "Macro",
            "state_t",
            "test-project.lib.xx.state_t#macro",
            "main.go",
            11..=12,
        );
        for name in [
            "MAX_LEN",
            "cfg.MAX_LEN",
            "test-project.lib.cfg.MAX_LEN",
            fenced,
        ] {
            check(
                &get(s, name),
                &[
                    r#""qualified_name":"test-project.lib.cfg.MAX_LEN#macro""#,
                    r#""label":"Macro""#,
                ],
                &[],
            );
        }
        for name in [ty, "xx.state_t", "state_t"] {
            check(
                &get(s, name),
                &[
                    r#""qualified_name":"test-project.lib.xx.state_t""#,
                    r#""label":"Type""#,
                ],
                &[],
            );
        }
    });
}
#[test]
fn name_tier() {
    lookup(
        "HandleRequest",
        &[r#""name":"HandleRequest""#, r#""match_method":"suffix""#],
        &[],
    );
}
#[test]
fn ambiguous() {
    lookup(
        "Run",
        &[
            r#""status":"ambiguous""#,
            r#""message""#,
            r#""suggestions""#,
            "test-project.cmd.server.Run",
            "test-project.cmd.worker.Run",
        ],
        &[r#""error""#, r#""source""#],
    );
}
#[test]
fn missing() {
    snippet(|s, _| {
        let text = get(s, "CompletelyNonexistentFunctionXYZ123");
        assert!(
            text.contains("not found") || text.contains("suggestions"),
            "{text}"
        );
    });
}
#[test]
fn fuzzy() {
    lookup("Handle", &["search_graph"], &[]);
}
#[test]
fn properties() {
    lookup(
        HANDLER,
        &[r#""source""#],
        &[
            r#""signature""#,
            r#""return_type""#,
            r#""is_exported""#,
            r#""fp""#,
            r#""bt""#,
        ],
    );
}
#[test]
fn last_segment() {
    snippet(|s, _| {
        let text = get(s, "auth.handlers.HandleRequest");
        assert!(
            text.contains("HandleRequest") || text.contains("search_graph"),
            "{text}"
        );
    });
}
#[test]
fn default_resolution() {
    lookup("Run", &[r#""status":"ambiguous""#], &[r#""source""#]);
}
#[test]
fn suggested_name() {
    lookup("Run", &["Run"], &[]);
}
#[test]
fn degree_only() {
    lookup(
        HANDLER,
        &[r#""callers""#, r#""callees""#],
        &[r#""caller_names""#, r#""callee_names""#],
    );
}
#[test]
fn neighbors() {
    snippet(|s, _| {
        let text=content(&s.call(TOOL,json!({"project":PROJECT,"qualified_name":HANDLER,"include_neighbors":true,"format":"json"})));
        check(
            &text,
            &[r#""source""#, r#""callee_names""#, "ProcessOrder", "Run"],
            &[r#""caller_names""#],
        );
    });
}
#[test]
fn invalid_utf8() {
    snippet(|s, root| {
        fs::write(root.join("main.go"),b"package main\n\nfunc HandleRequest() error {\n\t// \xc0\xd4\xb7\xc2\n\treturn nil\n}\n").unwrap();
        let text = get(s, HANDLER);
        check(&text, &["HandleRequest", "return nil"], &[]);
        let v: Value = serde_json::from_str(&text).unwrap();
        assert!(
            v["source"]
                .as_str()
                .unwrap()
                .contains(char::REPLACEMENT_CHARACTER)
        );
    });
}

#[test]
fn whole_file() {
    isolated(|dir| {
        let root = dir.join("project");
        fs::create_dir(&root).unwrap();
        let lines: String = (0..2000)
            .map(|i| {
                format!(
                    "line_{i:04} = {i}  # padding to blow up an unclipped read\n"
                )
            })
            .collect();
        fs::write(root.join("big.py"), lines).unwrap();
        let s = Server::embedded(PROJECT, &root);
        s.node(
            PROJECT,
            "Module",
            "big",
            "test-project.big",
            "big.py",
            1..=2000,
        );
        let request = |id: i32, args: Value| {
            let rpc = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":TOOL,"arguments":args}});
            content(&s.reply(&rpc.to_string()))
        };
        let mut args =
            json!({"project":PROJECT,"qualified_name":"test-project.big"});
        let outline = request(70, args.clone());
        assert!(outline.len() < 4000);
        check(
            &outline,
            &["source_mode: outline", "end_line: 2000"],
            &[
                "source_truncated",
                "next_start_line",
                "line_0000",
                "line_1999",
            ],
        );
        args["source_mode"] = json!("full");
        args["format"] = json!("json");
        check(
            &request(72, args.clone()),
            &["line_0499", r#""next_start_line":501"#],
            &["line_0500"],
        );
        args["max_output_tokens"] = json!(10000);
        check(
            &request(71, args),
            &[r#""source_clipped":true"#, "line_0000"],
            &["line_1999"],
        );
    });
}

#[test]
fn wide_line() {
    isolated(|root| {
        let p = "snippet-wide";
        let line = format!(
            "void wide(void) {{ /* TOKEN_NEEDLE {} */ }}\n",
            "x".repeat(40000)
        );
        fs::write(root.join("wide.c"), &line).unwrap();
        let s = Server::embedded(p, root);
        s.node(p, "Function", "wide", "snippet-wide.wide", "wide.c", 1..=1);
        let mut args = json!({"project":p,"qualified_name":"snippet-wide.wide"});
        let excluded = ["next_start_line", "cursor", "TOKEN_NEEDLE"];
        let tree = content(&s.call(TOOL, args.clone()));
        check(
            &tree,
            &[
                "source_omitted: true",
                "qualified_name: snippet-wide.wide",
                "wide.c",
                "start_line: 1",
                "end_line: 1",
                "original_end_line: 1",
                "source_lines_returned: 0",
                "continuation_requires_higher_budget: true",
                "raise max_output_tokens",
            ],
            &excluded,
        );
        args["format"] = json!("json");
        let text = content(&s.call(TOOL, args.clone()));
        assert!(text.len() <= 10000);
        check(
            &text,
            &[
                r#""source_omitted":true"#,
                r#""truncation_reason":"output_budget""#,
                r#""qualified_name":"snippet-wide.wide""#,
                "wide.c",
                r#""start_line":1"#,
                r#""end_line":1"#,
                r#""original_end_line":1"#,
                r#""source_lines_returned":0"#,
                r#""continuation_requires_higher_budget":true"#,
                "raise max_output_tokens",
            ],
            &excluded,
        );
        args["max_output_tokens"] = json!(20000);
        let full = inner(&s.call(TOOL, args));
        assert_eq!(full["source"], line);
        assert!(full.get("source_omitted").is_none());
        assert!(full.get("continuation_requires_higher_budget").is_none());
    });
}

#[test]
fn outline_budget() {
    isolated(|root| {
        let p = "snippet-outline";
        let qn = "snippet-outline.very.long.package.module";
        let lines: String = (1..=400).map(|i| format!("# line {i}\n")).collect();
        fs::write(root.join("module.py"), lines).unwrap();
        let s = Server::embedded(p, root);
        s.node(p, "Module", "module", qn, "module.py", 1..=400);
        for i in 0..80 {
            let name = format!("member_{i:02}");
            s.node(
                p,
                "Function",
                &name,
                &format!("{qn}.subsystem.component.{name}"),
                "module.py",
                i * 4 + 2..=i * 4 + 4,
            );
        }
        let text=content(&s.call(TOOL,json!({"project":p,"qualified_name":qn,"max_output_tokens":128,"format":"json"})));
        assert!(text.len() <= 512);
        check(
            &text,
            &[
                qn,
                r#""source_mode":"outline""#,
                r#""members_has_more":true"#,
                r#""next_member_offset":"#,
                r#""truncation_reason":"output_budget""#,
            ],
            &[],
        );
    });
}
