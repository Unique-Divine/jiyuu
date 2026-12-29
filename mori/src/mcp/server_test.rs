use super::*;
use crate::mcp_server::{
    cbm_mcp_server_set_tool_profile, dispatch::cbm_mcp_server_handle,
};

unsafe extern "C" {
    fn cbm_mcp_parse_tool_profile_args(
        argc: i32,
        argv: *const *mut c_char,
        out: *mut i32,
    ) -> i32;
    fn cbm_mcp_tool_profile_allows_http(profile: i32) -> bool;
    fn cbm_log_set_sink_ex(sink: Option<unsafe extern "C" fn(Text)>, mode: i32);
    fn cbm_log_set_level(level: i32);
    fn cbm_log_set_format(format: i32);
}

impl Server {
    pub(super) fn profile(&self, profile: i32) {
        // SAFETY: the fixture keeps the server alive across this synchronous call.
        unsafe {
            cbm_mcp_server_set_tool_profile(
                self.0.cast::<crate::mcp_server::Server>().as_ref(),
                profile,
            );
        }
    }
    pub(super) fn frame(&self, raw: &str) -> Option<String> {
        // SAFETY: the server borrows the frame and returns null or a new allocation.
        unsafe {
            let p = cbm_mcp_server_handle(&*self.0.cast(), c(raw).as_ptr());
            (!p.is_null()).then(|| take(p))
        }
    }
    pub(super) fn reply(&self, raw: &str) -> String {
        self.frame(raw).unwrap()
    }
}
fn tool_names(raw: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(raw).unwrap();
    v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
unsafe extern "C" fn capture(line: Text) {
    if !line.is_null() {
        // SAFETY: the logger lends a terminated line for this callback.
        let text = unsafe { CStr::from_ptr(line) }
            .to_string_lossy()
            .into_owned();
        LOG.lock().unwrap_or_else(|e| e.into_inner()).push(text);
    }
}
pub(super) fn logging(debug: bool) {
    // SAFETY: this test runs in its own child and the sink has static storage.
    unsafe {
        if debug {
            cbm_log_set_level(0);
            cbm_log_set_format(0);
        }
        cbm_log_set_sink_ex(Some(capture), 0);
    }
}
pub(super) fn logs() -> Vec<String> {
    std::mem::take(&mut *LOG.lock().unwrap())
}
#[test]
fn pages() {
    isolated(|_| {
        let s = Server::new();
        let raw = s.reply(r#"{"jsonrpc":"2.0","id":200,"method":"tools/list"}"#);
        check(
            &raw,
            &[
                r#""id":200"#,
                "index_repository",
                "manage_adr",
                "ingest_traces",
            ],
            &[r#""nextCursor""#],
        );
        let raw = s.reply(
            r#"{"jsonrpc":"2.0","id":202,"method":"tools/list","params":{}}"#,
        );
        check(
            &raw,
            &[r#""id":202"#, "manage_adr", "ingest_traces"],
            &[r#""nextCursor""#],
        );
        let total = tool_names(
            &s.reply(r#"{"jsonrpc":"2.0","id":203,"method":"tools/list"}"#),
        )
        .len();
        assert!(total > 1);
        let raw=s.reply(&json!({"jsonrpc":"2.0","id":201,"method":"tools/list","params":{"cursor":(total-1).to_string()}}).to_string());
        check(&raw, &[r#""id":201"#], &[r#""nextCursor""#]);
        assert_eq!(tool_names(&raw).len(), 1);
        assert!(s.reply(r#"{"jsonrpc":"2.0","id":204,"method":"tools/list","params":{"cursor":"0"}}"#).contains(r#""nextCursor""#));
    });
}
#[test]
fn profile_arguments() {
    let mut profile = 0;
    for (args, expected) in [
        ("", Some(0)),
        ("--tool-profile=analysis", Some(1)),
        ("--tool-profile analysis", Some(1)),
        ("--tool-profile=scout", Some(2)),
        ("--tool-profile=analaysis", None),
        ("--tool-profile all", None),
        ("--tool-profile", None),
    ] {
        let strings: Vec<_> = std::iter::once("codebase-memory-mcp")
            .chain(args.split_whitespace())
            .map(c)
            .collect();
        let argv: Vec<_> =
            strings.iter().map(|v| v.as_ptr().cast_mut()).collect();
        // SAFETY: argv borrows the live string array and profile is writable.
        unsafe {
            let status = cbm_mcp_parse_tool_profile_args(
                argv.len() as i32,
                argv.as_ptr(),
                &mut profile,
            );
            if let Some(value) = expected {
                assert_eq!(status, 0);
                assert_eq!(profile, value);
                assert_eq!(
                    cbm_mcp_tool_profile_allows_http(profile),
                    value == 0
                );
            } else {
                assert_eq!(status, -1);
            }
        }
    }
}
#[test]
fn analysis() {
    isolated(|_| {
        let s = Server::new();
        s.profile(1);
        let raw = s.reply(
            r#"{"jsonrpc":"2.0","id":219,"method":"initialize","params":{}}"#,
        );
        check(
            &raw,
            &[
                "analysis tool profile",
                "check_index_coverage",
                "who calls a function",
                "which code a change affects",
            ],
            &["index_repository"],
        );
        let names = tool_names(
            &s.reply(r#"{"jsonrpc":"2.0","id":220,"method":"tools/list"}"#),
        );
        let expected = "search_graph query_graph trace_path get_code_snippet get_file_outline get_graph_schema compare_graphs get_architecture search_code list_projects index_status check_index_coverage detect_changes";
        assert_eq!(names.len(), expected.split_whitespace().count());
        for name in expected.split_whitespace() {
            assert!(names.iter().any(|n| n == name), "{name}");
        }
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":221,"method":"tools/call","params":{"name":"delete_project","arguments":{"project":"anything"}}}"#);
        check(
            &raw,
            &["not available in the analysis tool profile", "isError"],
            &[],
        );
    });
}
#[test]
fn scout() {
    isolated(|_| {
        let s = Server::new();
        s.profile(2);
        logging(false);
        let raw = s.reply(
            r#"{"jsonrpc":"2.0","id":222,"method":"initialize","params":{}}"#,
        );
        check(
            &raw,
            &[
                "scout tool profile",
                "check_index_coverage",
                "who calls a function",
            ],
            &["index_repository"],
        );
        assert!(!logs().iter().any(|line| line.contains("msg=autoindex.")));
        let names = tool_names(
            &s.reply(r#"{"jsonrpc":"2.0","id":223,"method":"tools/list"}"#),
        );
        let expected = "search_graph trace_path get_code_snippet get_file_outline get_architecture list_projects index_status check_index_coverage";
        assert_eq!(names.len(), 8);
        for name in expected.split_whitespace() {
            assert!(names.iter().any(|n| n == name), "{name}");
        }
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":224,"method":"tools/call","params":{"name":"query_graph","arguments":{}}}"#);
        check(
            &raw,
            &["not available in the scout tool profile", "isError"],
            &[],
        );
    });
}
#[test]
fn initialize() {
    isolated(|_| {
        let s = Server::new();
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#);
        check(
            &raw,
            &["\"id\":1", "\"name\":\"mori-graph\"", "capabilities"],
            &[],
        );
    });
}
#[test]
fn notification() {
    isolated(|_| {
        let s = Server::new();
        assert!(
            s.frame(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );
    });
}
#[test]
fn tool_list() {
    isolated(|_| {
        let s = Server::new();
        let raw = s.reply(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
        check(&raw, &["\"id\":2", "search_graph", "query_graph"], &[]);
    });
}
#[test]
fn prompts() {
    isolated(|_| {
        let s = Server::new();
        let raw =
            s.reply(r#"{"jsonrpc":"2.0","id":203,"method":"prompts/list"}"#);
        check(
            &raw,
            &[
                "\"id\":203",
                "\"name\":\"explore_codebase\"",
                "\"name\":\"review_change_impact\"",
                "\"name\":\"project\"",
                "\"name\":\"question\"",
                "\"name\":\"change\"",
                "\"name\":\"base_branch\"",
                "\"required\":true",
            ],
            &["\"nextCursor\""],
        );
    });
}
#[test]
fn workflows() {
    isolated(|_| {
        let s = Server::new();
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":204,"method":"prompts/get","params":{"name":"explore_codebase","arguments":{"project":"payments","question":"How are refunds routed?"}}}"#);
        check(
            &raw,
            &[
                "\"role\":\"user\"",
                "\"type\":\"text\"",
                "payments",
                "How are refunds routed?",
                "search_graph",
                "trace_path",
                "get_code_snippet",
            ],
            &[],
        );
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":205,"method":"prompts/get","params":{"name":"review_change_impact","arguments":{"project":"payments","change":"refund retry policy","base_branch":"develop"}}}"#);
        check(
            &raw,
            &[
                "refund retry policy",
                "develop",
                "detect_changes",
                "trace_path",
                "include_tests",
            ],
            &[],
        );
    });
}
#[test]
fn prompt_validation() {
    isolated(|_| {
        let s = Server::new();
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":206,"method":"prompts/get","params":{"name":"unknown","arguments":{}}}"#);
        check(&raw, &["\"code\":-32602", "Invalid prompt name"], &[]);
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":207,"method":"prompts/get","params":{"name":"explore_codebase","arguments":{"project":"payments"}}}"#);
        check(
            &raw,
            &["\"code\":-32602", "Missing required prompt arguments"],
            &[],
        );
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":208,"method":"prompts/get","params":{"name":"review_change_impact","arguments":{"project":"payments","change":"refund retry policy"}}}"#);
        check(&raw, &["base_branch \\\"main\\\""], &["\"error\""]);
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":209,"method":"prompts/get","params":{"name":"review_change_impact","arguments":{"project":"payments","change":"refund retry policy","base_branch":""}}}"#);
        check(&raw, &["\"code\":-32602", "Invalid prompt arguments"], &[]);
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":210,"method":"prompts/get","params":{"name":"review_change_impact","arguments":{"project":"payments","change":"refund retry policy","base_branch":17}}}"#);
        check(&raw, &["\"code\":-32602", "Invalid prompt arguments"], &[]);
    });
}
#[test]
fn request_log() {
    isolated(|_| {
        logging(true);
        let s = Server::new();
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":210,"method":"tools/list","params":{"token":"secret"}}"#);
        drop(raw);
        drop(s);
        check(
            logs().last().unwrap(),
            &[
                "msg=mcp.request",
                "protocol=jsonrpc",
                "method=tools/list",
                "status=ok",
                "handler_duration_ms=",
                "response_serialization_ms=",
                "cancelled=false",
                "timed_out=false",
            ],
            &["token", "secret"],
        );
    });
}
#[test]
fn unknown() {
    isolated(|_| {
        let s = Server::new();
        let raw =
            s.reply(r#"{"jsonrpc":"2.0","id":3,"method":"unknown/method"}"#);
        check(&raw, &["\"error\"", "-32601"], &[]);
    });
}
#[test]
fn discover() {
    isolated(|_| {
        logging(true);
        let s = Server::new();
        let raw =
            s.reply(r#"{"jsonrpc":"2.0","id":1,"method":"server/discover"}"#);
        check(&raw, &["\"code\":-32601", "Method not found"], &[]);
        check(
            logs().last().unwrap(),
            &["method=server/discover", "level=info", "status=ok"],
            &["level=warn", "status=error"],
        );
        let raw =
            s.reply(r#"{"jsonrpc":"2.0","id":3,"method":"unknown/method"}"#);
        check(&raw, &["-32601"], &[]);
        check(
            logs().last().unwrap(),
            &["method=unknown/method", "level=warn", "status=error"],
            &[],
        );
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":4,"method":"initialize","params":{"protocolVersion":"2026-07-28"}}"#);
        check(&raw, &["2025-11-25"], &["2026-07-28"]);
        let raw =
            s.reply(r#"{"jsonrpc":"2.0","id":5,"method":"resources/list"}"#);
        check(&raw, &["\"resources\":[]"], &["-32601"]);
    });
}
#[test]
fn invalid_json() {
    isolated(|_| {
        let s = Server::new();
        let raw = s.reply(r#"this is not json at all"#);
        check(&raw, &["\"error\"", "-32700"], &[]);
    });
}
#[test]
fn empty_object() {
    isolated(|_| {
        let s = Server::new();
        let raw = s.reply(r#"{}"#);
        check(&raw, &["\"error\""], &[]);
    });
}
#[test]
fn missing_name() {
    isolated(|_| {
        let s = Server::new();
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":50,"method":"tools/call","params":{"arguments":{}}}"#);
        assert!(
            ["error", "isError", "unknown"]
                .iter()
                .any(|p| raw.contains(p))
        );
        check(&raw, &["\"id\":50"], &[]);
    });
}
#[test]
fn empty_projects() {
    isolated(|_| {
        let raw=Server::new().reply(r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"list_projects","arguments":{}}}"#);
        check(&raw, &[r#""id":10"#, r#""result""#], &[]);
    });
}
#[test]
fn empty_cache() {
    isolated(|_| {
        let s = Server::new();
        for (args, parts) in [
            (
                json!({"format":"json"}),
                [
                    r#""projects":[]"#,
                    r#""total":0"#,
                    r#""returned":0"#,
                    r#""has_more":false"#,
                ],
            ),
            (
                json!({}),
                [
                    "projects: 0 ",
                    "total: 0\n",
                    "returned: 0\n",
                    "has_more: false\n",
                ],
            ),
        ] {
            let reply = s.call("list_projects", args);
            success(&reply);
            let envelope: Value = serde_json::from_str(&reply).unwrap();
            let text = envelope["content"][0]["text"].as_str().unwrap();
            check(text, &parts, &["next_offset"]);
            assert!(text.contains("No projects indexed"));
        }
    });
}
#[test]
fn empty_schema() {
    isolated(|_| {
        let raw=Server::new().reply(r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"get_graph_schema","arguments":{}}}"#);
        assert!(raw.contains(r#""result""#));
    });
}
#[test]
fn unknown_tool() {
    isolated(|_| {
        let raw=Server::new().reply(r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"nonexistent_tool","arguments":{}}}"#);
        assert!(raw.contains("isError"));
    });
}
#[test]
fn compare_registered() {
    isolated(|_| {
        let raw=Server::new().reply(r#"{"jsonrpc":"2.0","id":525,"method":"tools/call","params":{"name":"compare_graphs","arguments":{"base_project":"base525","target_project":"target525"}}}"#);
        assert!(!raw.contains("unknown tool: compare_graphs"));
    });
}
