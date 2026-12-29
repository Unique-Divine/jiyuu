use super::*;
use crate::mcp_server::{
    cbm_mcp_server_set_tool_profile,
    dispatch::cbm_mcp_server_handle,
    hooks::cbm_mcp_server_set_config,
    session::{
        cbm_mcp_ignore_worktrees_enabled,
        cbm_mcp_ignore_worktrees_runtime_enabled,
    },
};
use crate::settings::ffi::{cbm_config_close, cbm_config_open, cbm_config_set};

unsafe extern "C" {
    fn cbm_cli_set_version(version: Text);
    fn cbm_mcp_initialize_response(params: Text) -> *mut c_char;
    fn cbm_mcp_tools_list() -> *mut c_char;
    fn cbm_mcp_tools_help_list() -> *mut c_char;
    fn cbm_mcp_tool_count() -> i32;
    fn cbm_mcp_tool_name(i: i32) -> Text;
    fn cbm_mcp_tool_input_schema(name: Text) -> Text;
}
fn init(version: Option<&str>) -> String {
    let params = version.map(|v| c(&json!({"protocolVersion":v}).to_string()));
    // SAFETY: parameters are absent or borrowed for the duration of the call.
    unsafe {
        take(cbm_mcp_initialize_response(
            params.as_ref().map_or(null(), |v| v.as_ptr()),
        ))
    }
}
pub(super) fn list() -> String {
    // SAFETY: the registry returns a fresh allocation.
    unsafe { take(cbm_mcp_tools_list()) }
}
pub(super) fn names() -> Vec<&'static str> {
    // SAFETY: registry names are static C strings for every index below count.
    unsafe {
        (0..cbm_mcp_tool_count())
            .map(|i| {
                let name = cbm_mcp_tool_name(i);
                assert!(!name.is_null());
                CStr::from_ptr(name).to_str().unwrap()
            })
            .collect()
    }
}
pub(super) fn schema(name: &str) -> Value {
    // SAFETY: the immutable schema belongs to the registry.
    unsafe {
        let raw = cbm_mcp_tool_input_schema(c(name).as_ptr());
        assert!(!raw.is_null());
        serde_json::from_slice(CStr::from_ptr(raw).to_bytes()).unwrap()
    }
}
#[test]
fn negotiation() {
    isolated(|_| {
        // SAFETY: version is static and this process runs only this test.
        unsafe {
            cbm_cli_set_version(c"9.8.7-test".as_ptr());
        }
        let raw = init(None);
        for part in [
            r#""name":"mori-graph""#,
            r#""version":"9.8.7-test""#,
            "capabilities",
            "tools",
            r#""listChanged":false"#,
            r#""prompts":{"listChanged":false}"#,
            r#""instructions":"#,
            "search_graph",
            "refreshes automatically",
            "2025-11-25",
        ] {
            assert!(raw.contains(part), "{part}");
        }
        for v in ["2024-11-05", "2025-06-18"] {
            assert!(init(Some(v)).contains(v));
        }
        assert!(init(Some("9999-01-01")).contains("2025-11-25"));
    });
}
#[test]
fn worktree_precedence() {
    isolated(|cache| {
        let s = Server::new();
        // SAFETY: the server borrows the private config only until it is detached below.
        unsafe {
            let raw = s.0.cast::<crate::mcp_server::Server>();
            assert!(!cbm_mcp_ignore_worktrees_runtime_enabled(raw.as_ref()));
            assert!(!cache.join("_config.db").exists());
            let runtime = cbm_config_open(path(cache).as_ptr());
            assert!(!runtime.is_null());
            assert_eq!(
                cbm_config_set(
                    runtime,
                    c"ignore_worktrees".as_ptr(),
                    c"true".as_ptr()
                ),
                0
            );
            cbm_config_close(runtime);
            assert!(cbm_mcp_ignore_worktrees_runtime_enabled(raw.as_ref()));
            assert!(!cbm_mcp_ignore_worktrees_enabled(raw.as_ref()));
            let own = cbm_config_open(path(&cache.join("own")).as_ptr());
            assert!(!own.is_null());
            cbm_mcp_server_set_config(raw.as_mut(), own.cast());
            assert!(!cbm_mcp_ignore_worktrees_runtime_enabled(raw.as_ref()));
            cbm_mcp_server_set_config(raw.as_mut(), null_mut());
            cbm_config_close(own);
        }
    });
}
#[test]
fn advertised_tools() {
    let raw = list();
    for name in "index_repository search_graph query_graph trace_path get_code_snippet get_file_outline get_graph_schema get_architecture search_code list_projects delete_project index_status check_index_coverage detect_changes manage_adr ingest_traces".split_whitespace(){assert!(raw.contains(name),"{name}");}
}
#[test]
fn help_matches_registry() {
    // SAFETY: the renderer transfers ownership of the help string.
    let help = unsafe { take(cbm_mcp_tools_help_list()) };
    let tools = names();
    assert!(!tools.is_empty());
    for name in &tools {
        assert!(help.contains(name));
    }
    assert_eq!(help.matches(',').count(), tools.len() - 1);
    assert!(help.lines().all(|line| line.len() < 80));
}
#[test]
fn latest_metadata() {
    let raw = list();
    for part in [
        r#""title":"#,
        r#""outputSchema""#,
        "TOTAL degree across ALL edge types",
    ] {
        assert!(!raw.contains(part));
    }
    for part in [
        "Find symbols via BM25 query, regex name/qn filters, or semantic_query",
        "Rows keep qn/file/lines and in/out over CALLS",
        "USAGE",
        "CALL_REFERENCE",
        "INHERITS",
        "IMPLEMENTS",
    ] {
        assert!(raw.contains(part), "{part}");
    }
}
#[test]
fn enums_list_the_values_handlers_accept() {
    assert_eq!(
        schema("detect_changes")["properties"]["scope"]["enum"],
        json!(["files", "symbols", "impact"])
    );
    assert_eq!(
        schema("manage_adr")["properties"]["mode"]["enum"],
        json!([
            "outline",
            "get",
            "update",
            "store",
            "set_sections",
            "sections"
        ])
    );
}
#[test]
fn search_defaults() {
    let search = schema("search_graph");
    assert_eq!(search["properties"]["format"]["default"], "tree");
    assert_eq!(search["properties"]["detail"]["default"], "default");
    assert_eq!(
        schema("detect_changes")["properties"]["scope"]["default"],
        "impact"
    );
    isolated(|cache| {
        let project = "discovery-default-contract";
        let s = Server::embedded(project, cache);
        let node = Node {
            project: c"discovery-default-contract".as_ptr(),
            label: c"Function".as_ptr(),
            name: c"default_contract".as_ptr(),
            qualified_name: c"fixture.default_contract".as_ptr(),
            file_path: c"src/default.c".as_ptr(),
            start_line: 1,
            end_line: 2,
            ..Node::default()
        };
        // SAFETY: the server owns the store and copies the supplied node.
        assert!(unsafe { cbm_store_upsert_node(s.store(), &node) } > 0);
        let mut args =
            json!({"project":project,"name_pattern":"default_contract"});
        let implicit = s.call("search_graph", args.clone());
        args["format"] = json!("tree");
        args["detail"] = json!("default");
        assert_eq!(implicit, s.call("search_graph", args));
    });
}
#[test]
fn byte_budget() {
    assert!(init(None).len() < 1536);
    let raw = list();
    assert!(raw.len() < 21 * 1024);
    let data: Value = serde_json::from_str(&raw).unwrap();
    let tools = data["tools"].as_array().unwrap();
    assert_eq!(tools.len(), names().len());
    for tool in tools {
        let limit = if tool["name"] == "detect_changes" {
            4096
        } else {
            3200
        };
        assert!(tool.to_string().len() < limit, "{}", tool["name"]);
    }
}
#[test]
fn always_loaded() {
    isolated(|_| {
        for profile in [0, 1, 2] {
            let s = Server::new();
            // SAFETY: the server stays live throughout the call and owns no part of the frame.
            let raw = unsafe {
                let server = &*s.0.cast::<crate::mcp_server::Server>();
                cbm_mcp_server_set_tool_profile(Some(server), profile);
                take(cbm_mcp_server_handle(
                    server,
                    cr#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#
                        .as_ptr(),
                ))
            };
            let data: Value = serde_json::from_str(&raw).unwrap();
            let mut count = 0;
            for tool in data["result"]["tools"].as_array().unwrap() {
                match tool["name"].as_str().unwrap() {
                    "search_graph" | "trace_path" | "get_code_snippet" => {
                        assert_eq!(
                            tool["_meta"],
                            json!({"anthropic/alwaysLoad":true})
                        );
                        count += 1;
                    }
                    _ => assert!(tool.get("_meta").is_none()),
                }
            }
            assert_eq!(count, 3);
        }
    });
}
#[test]
fn instructions() {
    let data: Value = serde_json::from_str(&init(None)).unwrap();
    let instructions = data["instructions"].as_str().unwrap();
    assert!(instructions.len() <= 4096);
    for part in [
        "code knowledge graph",
        "who calls a function",
        "call chains",
        "which code a change affects",
        "Grep and file reads fit literal text",
    ] {
        assert!(instructions.contains(part), "{part}");
    }
}
fn tools() -> Vec<Value> {
    let data: Value = serde_json::from_str(&list()).unwrap();
    data["tools"].as_array().unwrap().clone()
}
fn find<'a>(tools: &'a [Value], name: &str) -> &'a Value {
    tools.iter().find(|tool| tool["name"] == name).unwrap()
}
#[test]
fn annotations() {
    let all = tools();
    let read_only = "search_graph query_graph trace_path get_code_snippet get_file_outline get_graph_schema compare_graphs get_architecture search_code list_projects index_status check_index_coverage detect_changes";
    assert_eq!(all.len(), 17);
    for (name, readonly, destructive, idempotent) in read_only
        .split_whitespace()
        .map(|n| (n, true, false, true))
        .chain([
            ("index_repository", false, false, true),
            ("delete_project", false, true, true),
            ("manage_adr", false, true, false),
            ("ingest_traces", false, true, false),
        ])
    {
        let annotations = &find(&all, name)["annotations"];
        for (key, value) in [
            ("readOnlyHint", readonly),
            ("destructiveHint", destructive),
            ("idempotentHint", idempotent),
            ("openWorldHint", false),
        ] {
            assert_eq!(annotations[key], value, "{name} {key}");
        }
    }
}
#[test]
fn only_mutators_write() {
    let all = tools();
    let registered = names();
    assert!(!registered.is_empty());
    assert_eq!(all.len(), registered.len());
    for name in registered {
        let a = &find(&all, name)["annotations"];
        let destructive =
            matches!(name, "manage_adr" | "delete_project" | "ingest_traces");
        assert_eq!(
            a["readOnlyHint"],
            !destructive && name != "index_repository"
        );
        assert_eq!(a["destructiveHint"], destructive);
    }
}
#[test]
fn index_name_override() {
    let raw = list();
    for part in [
        r#""index_repository""#,
        r#""name":{"type":"string""#,
        "Non-ASCII bytes are encoded",
    ] {
        assert!(raw.contains(part));
    }
}
#[test]
fn array_items() {
    let raw = list();
    let mut remaining = raw.as_str();
    while let Some((_, rest)) = remaining.split_once(r#""type":"array""#) {
        let (property, tail) = rest.split_once('}').unwrap();
        assert!(property.contains(r#""items""#));
        remaining = tail;
    }
}
#[test]
fn trace_properties() {
    let all = tools();
    let traces =
        &find(&all, "ingest_traces")["inputSchema"]["properties"]["traces"];
    assert_eq!(traces["type"], "array");
    let items = &traces["items"];
    assert_eq!(items["type"], "object");
    for (name, kind) in [
        ("caller", "string"),
        ("callee", "string"),
        ("count", "integer"),
    ] {
        assert_eq!(items["properties"][name]["type"], kind);
    }
    assert_eq!(items["additionalProperties"], false);
}
#[test]
fn aspects() {
    let all = tools();
    let aspects =
        &find(&all, "get_architecture")["inputSchema"]["properties"]["aspects"];
    assert_eq!(aspects["type"], "array");
    assert_eq!(aspects["items"]["type"], "string");
    let values = aspects["items"]["enum"].as_array().unwrap();
    let expected = "all overview structure dependencies routes languages packages entry_points hotspots boundaries layers file_tree clusters cycles system_structure";
    assert_eq!(values.len(), expected.split_whitespace().count());
    for v in expected.split_whitespace() {
        assert!(values.contains(&json!(v)));
    }
}
#[test]
fn behavior_evidence() {
    let schema = schema("get_architecture");
    let flag = &schema["properties"]["include_behavior_evidence"];
    assert_eq!(flag["type"], "boolean");
    assert_eq!(flag["default"], false);
    unsafe extern "C" {
        fn cbm_mcp_tool_description(name: Text) -> Text;
    }
    // SAFETY: descriptions are static strings in the registry.
    let text = unsafe {
        let raw = cbm_mcp_tool_description(c"get_architecture".as_ptr());
        assert!(!raw.is_null());
        CStr::from_ptr(raw).to_str().unwrap()
    };
    for part in [
        "include_behavior_evidence=true",
        "indexed",
        "call arguments",
        "parameter declarations",
        "return types",
        "not full dataflow",
    ] {
        assert!(text.contains(part), "{part}");
    }
}
