use super::*;
const TOOL: &str = "search_code";
const P: &str = "test-project";

fn rpc(s: &Server, id: i32, args: Value) -> String {
    let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":TOOL,"arguments":args}});
    s.reply(&req.to_string())
}
fn properties(id: i32) -> Value {
    let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/list","params":{}});
    let r = Server::new().reply(&req.to_string());
    let v: Value = serde_json::from_str(&r).unwrap();
    let tool = v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == TOOL)
        .unwrap();
    tool["inputSchema"]["properties"].clone()
}
#[test]
fn missing_pattern() {
    isolated(|_| {
        assert!(rpc(&Server::new(), 33, json!({})).contains("required"))
    });
}
#[test]
fn negative_limit() {
    isolated(|_| {
        let r = rpc(
            &Server::new(),
            35,
            json!({"pattern":"func main","project":"nonexistent","limit":-5}),
        );
        assert!(!r.contains("results: -5"));
    });
}
#[test]
fn minimum() {
    isolated(|_| {
        assert!(properties(36)["limit"]["minimum"].as_i64().unwrap() >= 1)
    });
}
#[test]
fn paging() {
    isolated(|_| {
        let fields = properties(37);
        for key in ["result_limit", "result_offset", "raw_content_offset"] {
            assert!(fields.get(key).is_some());
        }
    });
}
#[test]
fn no_project() {
    isolated(|_| {
        let r = rpc(
            &Server::new(),
            34,
            json!({"pattern":"func main","project":"nonexistent"}),
        );
        assert!(
            ["not found", "not indexed", "required"]
                .iter()
                .any(|msg| r.contains(msg)),
            "{r}"
        );
    });
}
#[test]
fn early_errors() {
    isolated(|_| {
        let s = Server::new();
        for (mut args, reason) in [
            (json!({"project":"nonexistent"}), "pattern is required"),
            (json!({"pattern":"main"}), "project is required"),
            (
                json!({"pattern":"main","project":"nonexistent","file_pattern":"*.c"}),
                "project not found or not indexed",
            ),
        ] {
            args["path_filter"] = json!("^cbm_leak_probe/");
            let r = s.call(TOOL, args);
            assert!(r.contains(reason), "{r}");
        }
    });
}
#[test]
fn multi_word() {
    snippet(|s, _| {
        let r = rpc(s, 90, json!({"pattern":"HandleRequest error","project":P}));
        success(&r);
        assert!(r.contains("HandleRequest"));
    });
}
#[test]
fn unicode() {
    isolated(|dir| {
        let p = "search-utf8";
        fs::write(
            dir.join("unicode.c"),
            "void unicode_needle(void) { /* Grüße 世界 */ }\n",
        )
        .unwrap();
        let s = Server::embedded(p, dir);
        s.node(
            p,
            "Function",
            "unicode_needle",
            "search-utf8.unicode_needle",
            "unicode.c",
            1..=1,
        );
        let r=s.call(TOOL,json!({"pattern":"unicode_needle","project":p,"mode":"full","format":"json"}));
        check(&content(&r), &["Grüße", "世界"], &["Gr??e"]);
    });
}
#[test]
fn invalid_regex() {
    snippet(|s, _| {
        error(
            &rpc(s, 91, json!({"pattern":"func(","regex":true,"project":P})),
            "invalid regex",
        );
        let literal =
            rpc(s, 92, json!({"pattern":"func(","regex":false,"project":P}));
        assert!(!literal.contains("invalid regex"));
    });
}
#[test]
fn literal_pipe() {
    snippet(|s, _| {
        let r = rpc(
            s,
            93,
            json!({"pattern":"HandleRequest|Nope","regex":false,"project":P}),
        );
        check(&r, &["warning", "regex=true", "elapsed_ms"], &[]);
    });
}
#[test]
fn timings() {
    snippet(|s, _| {
        let mut args = json!({"pattern":"HandleRequest","project":P});
        check(
            &s.call(TOOL, args.clone()),
            &["elapsed_ms"],
            &["scope_ms", "scan_ms", "enrich_ms"],
        );
        args["debug"] = json!(true);
        check(
            &s.call(TOOL, args.clone()),
            &["scope_ms", "scan_ms", "enrich_ms", "elapsed_ms"],
            &[],
        );
        args["format"] = json!("json");
        let r = s.call(TOOL, args);
        for key in ["scope_ms", "scan_ms", "enrich_ms", "elapsed_ms"] {
            assert!(r.contains(&format!(r#"\"{key}\":"#)));
        }
    });
}
#[test]
fn ampersand() {
    snippet(|s, _| {
        let r = rpc(
            s,
            94,
            json!({"pattern":"HandleRequest","file_pattern":"*R&D*.go","project":P}),
        );
        assert!(!r.contains("invalid characters"));
    });
}

fn context_fixture(run: impl FnOnce(&Server)) {
    snippet(|s, root| {
        let lines: String = (1..=1000)
            .map(|line| {
                if line == 500 {
                    "needle-context-window\n".to_owned()
                } else {
                    format!("line {line:04}\n")
                }
            })
            .collect();
        fs::write(root.join("long.md"), lines).unwrap();
        s.node(
            P,
            "Section",
            "long",
            "test-project.long",
            "long.md",
            1..=1000,
        );
        run(s);
    });
}
fn context(s: &Server, lines: i32) -> Option<Value> {
    let v=inner(&s.call(TOOL,json!({"project":P,"pattern":"needle-context-window","format":"json","context":lines,"limit":5})));
    let first = v["rows"].as_array().unwrap().first().unwrap();
    let i = v["cols"]
        .as_array()
        .unwrap()
        .iter()
        .position(|name| name == "context")?;
    first.get(i).cloned()
}
#[test]
fn bounded_context() {
    context_fixture(|s| {
        let ctx = context(s, 100000).unwrap();
        assert_eq!(ctx["context_start"], 300);
        let text = ctx["context"].as_str().unwrap();
        assert_eq!(text.matches('\n').count(), 401);
        assert!(text.starts_with("line 0300\n"));
        check(
            text,
            &["\nneedle-context-window\n", "\nline 0700\n"],
            &["line 0701"],
        );
        let ctx = context(s, 3).unwrap();
        assert_eq!(ctx["context_start"], 497);
        let text = ctx["context"].as_str().unwrap();
        assert_eq!(text.matches('\n').count(), 7);
        assert!(text.starts_with("line 0497\n"));
    });
}
#[test]
fn extreme_context() {
    context_fixture(|s| {
        let ctx = context(s, i32::MAX).unwrap();
        assert_eq!(ctx["context_start"], 300);
        assert_eq!(ctx["context"].as_str().unwrap().matches('\n').count(), 401);
        assert!(context(s, -5).is_none());
    });
}
#[test]
fn quotes() {
    snippet(|s, _| {
        for pattern in ["*.go\"", "*.go'"] {
            let text=content(&s.call(TOOL,json!({"project":P,"pattern":"HandleRequest","file_pattern":pattern,"format":"json"})));
            assert!(
                text.contains(
                    "path or file_pattern contains invalid characters"
                )
            );
        }
    });
}
