use super::*;
const PROJECT: &str = "test-project";

#[test]
fn duplication() {
    snippet(|s, _| {
        let names = super::discovery_test::names();
        assert!(!names.is_empty());
        let mut checked = 0;
        for name in names {
            let r = s.call(name, json!({"project":PROJECT}));
            let v: Value = serde_json::from_str(&r).unwrap();
            let text = v["content"][0]["text"].as_str().unwrap_or_default();
            if v["isError"] == true
                || serde_json::from_str::<Value>(text)
                    .is_ok_and(|p| p.is_object())
            {
                assert!(
                    !v["structuredContent"].as_object().unwrap().is_empty(),
                    "{name}: {r}"
                );
            } else if !text.is_empty() {
                assert!(v.get("structuredContent").is_none(), "{name}: {r}");
                checked += 1;
            }
        }
        assert!(checked > 0);
    });
}
fn rpc(s: &Server, id: i32, name: &str, mut args: Value) -> String {
    args["project"] = json!(PROJECT);
    let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}});
    content(&s.reply(&req.to_string()))
}
#[test]
fn budgets() {
    snippet(|s, _| {
        let results = rpc(
            s,
            46,
            "search_graph",
            json!({"label":"Function","name_pattern":"HandleRequest","limit":5}),
        );
        assert!(
            results.contains("HandleRequest") && results.len() < 600,
            "{results}"
        );
        let path = rpc(
            s,
            47,
            "trace_call_path",
            json!({"function_name":"HandleRequest","direction":"both","depth":2}),
        );
        assert!(path.contains("callees:") && path.len() < 800, "{path}");
    });
}

#[test]
fn defaults() {
    snippet(|s, _| {
        let node = Node {
            project: c"test-project".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"schemaCarrier".as_ptr(),
            qualified_name: c"test-project.src.schemaCarrier".as_ptr(),
            file_path: c"src/sc.go".as_ptr(),
            start_line: 1,
            end_line: 2,
            properties: cr#"{"fp":"x","sp":"y","bt":"z","complexity":3}"#
                .as_ptr(),
            ..Node::default()
        };
        // SAFETY: the node borrows static strings through insertion.
        assert!(unsafe { cbm_store_upsert_node(s.store(), &node) } > 0);
        let file = "src/lean-default-partial.c";
        super::coverage_test::hash(s, PROJECT, file, "fixture", 1, 1);
        super::coverage_test::replace(
            s,
            PROJECT,
            &[(file, "parse_partial", "7-9")],
        );
        let full = json!({"diagnostics":"full","format":"json"});
        let schema = rpc(s, 48, "get_graph_schema", full.clone());
        check(
            &schema,
            &["Function", "complexity"],
            &[r#""fp""#, r#""sp""#, r#""bt""#],
        );
        let brief = rpc(s, 49, "index_status", json!({"format":"json"}));
        check(
            &brief,
            &[
                r#""status":"#,
                r#""indexed_at":"#,
                r#""parse_partial":"#,
                r#""count":1"#,
                r#""truncated":true"#,
            ],
            &[r#""git":"#, file],
        );
        check(
            &rpc(s, 501, "index_status", full),
            &[file, r#""count":1"#],
            &[],
        );
        assert!(
            rpc(
                s,
                50,
                "index_status",
                json!({"verbose":true,"format":"json"})
            )
            .contains(r#""git""#)
        );
    });
}
#[test]
fn regression() {
    snippet(|s, _| {
        for (id, tool, args, limit, required) in [
            (
                70,
                "search_graph",
                json!({"name_pattern":".*","limit":50}),
                6000,
                "results:",
            ),
            (71, "get_graph_schema", json!({}), 6000, "node_labels"),
            (72, "index_status", json!({}), 2500, "status:"),
            (
                73,
                "trace_call_path",
                json!({"function_name":"HandleRequest","direction":"both"}),
                1500,
                "callees:",
            ),
        ] {
            let text = rpc(s, id, tool, args);
            assert!(text.len() < limit, "{tool}: {} bytes", text.len());
            check(&text, &[required], &[r#""fp":"#, r#""sp":"#, r#""bt":"#]);
            for key in ["name", "label", "file", "path", "qualified_name", "qn"]
            {
                assert!(
                    text.matches(&format!(r#""{key}":"#)).count() <= 32,
                    "{tool}: repeated {key}"
                );
            }
            for (start, _) in text.match_indices(r#""note":""#) {
                let bytes = &text.as_bytes()[start + 9..];
                if let Some(end) = (0..bytes.len()).find(|&i| {
                    bytes[i] == b'"' && (i == 0 || bytes[i - 1] != b'\\')
                }) {
                    assert!(end <= 220, "{tool}: long note");
                }
            }
        }
    });
}
#[test]
fn resources() {
    isolated(|_| {
        let s = Server::new();
        for (id, method, expected) in [
            (100, "resources/list", r#""resources":[]"#),
            (101, "resources/templates/list", r#""resourceTemplates":[]"#),
        ] {
            let r = s.reply(
                &json!({"jsonrpc":"2.0","id":id,"method":method}).to_string(),
            );
            check(&r, &[expected], &["Method not found"]);
        }
    });
}
#[test]
fn notice() {
    use crate::protocol::native::{
        cbm_mcp_text_result, cbm_mcp_tool_result_add_notice,
    };
    let append = |payload: &CStr, failed| {
        // SAFETY: add_notice takes ownership of the fresh result and returns an owned reply.
        unsafe {
            take(cbm_mcp_tool_result_add_notice(
                cbm_mcp_text_result(payload.as_ptr(), failed),
                c"retry async".as_ptr(),
            ))
        }
    };
    check(
        &append(cr#"{"status":"indexed"}"#, false),
        &[
            r#""structuredContent":{"status":"indexed","notice":"retry async"}"#,
            r#""isError":false"#,
        ],
        &[],
    );
    check(
        &append(c"plain failure", true),
        &[r#"plain failure\n\nretry async"#, r#""isError":true"#],
        &[],
    );
}
