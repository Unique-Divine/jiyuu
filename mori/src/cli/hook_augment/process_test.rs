//! The test_cli.c cases that send tool events through a live in-memory
//! server: graph search before a search tool, coverage after a read, and
//! the drift reminder.
//!
//! A project the server does not hold is looked up under CBM_CACHE_DIR, so
//! each body runs in a child with a scratch cache.

use super::test_support::{
    Server, format_context, index_partial_file, isolated, project_name,
};
use serde_json::Value;
use std::path::Path;

/// The request `search` in engine.rs builds for the token.
const SEARCH_ARGS: &str = r#"{"project":"hookproj","name_pattern":".*someIndexedSymbol.*","limit":5,"format":"json"}"#;

/// The server whose project carries the name derived from `/tmp/hookproj`.
fn hookproj_server() -> Server {
    Server::hookproj(&project_name("/tmp/hookproj"))
}

// C: cli_hook_augment_context_tracks_search_json_shape
#[test]
fn context_tracks_search_json_shape() {
    isolated(|_| {
        // The real envelope, so a change in the response shape fails here.
        let envelope =
            Server::hookproj("hookproj").tool(c"search_graph", SEARCH_ARGS);
        let (context, is_error) =
            format_context(&envelope, c"someIndexedSymbol");
        assert!(!is_error, "{envelope}");
        let context = context.expect("one hit must produce context");
        assert!(context.contains("someIndexedSymbol"), "{context}");
        assert!(context.contains("mod.py"), "{context}");
    });
}

// C: cli_hook_augment_context_names_graph_follow_ups
#[test]
fn context_names_graph_follow_ups() {
    isolated(|_| {
        let envelope =
            Server::hookproj("hookproj").tool(c"search_graph", SEARCH_ARGS);
        let (context, is_error) =
            format_context(&envelope, c"someIndexedSymbol");
        assert!(!is_error, "{envelope}");
        let context = context.expect("one hit must produce context");
        let list = context
            .find("\n- hookproj.mod.someIndexedSymbol")
            .expect("the symbol list");
        let follow = context
            .find(
                "\n[mori] For these symbols, trace_path lists callers and \
                 callees, get_code_snippet returns the exact source, and \
                 search_graph finds related symbols by name.",
            )
            .expect("the follow-up line");
        assert!(follow > list, "{context}");
        // The follow-up line carries no repository-derived value.
        assert!(!context[follow..].contains("someIndexedSymbol"));
        assert!(!context[follow..].contains("mod.py"));
    });
}

// C: cli_hook_augment_bash_pretooluse_reaches_augmenter
#[test]
fn bash_pretooluse_reaches_augmenter() {
    isolated(|_| {
        let input = r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","cwd":"/tmp/hookproj","tool_input":{"command":"rg -n someIndexedSymbol ."}}"#;
        let output = hookproj_server()
            .process(input)
            .expect("PreToolUse Bash must reach graph search augmentation");
        for term in ["hookSpecificOutput", "someIndexedSymbol", "mod.py"] {
            assert!(output.contains(term), "{term}: {output}");
        }
    });
}

// C: cli_hook_augment_codex_pretooluse_payload
#[test]
fn codex_pretooluse_payload() {
    isolated(|_| {
        // Codex names its shell tool "Bash" and adds its own fields.
        let input = r#"{"session_id":"0199a1b2-codex","turn_id":"turn-1","transcript_path":null,"cwd":"/tmp/hookproj","hook_event_name":"PreToolUse","model":"gpt-5.6","permission_mode":"default","tool_name":"Bash","tool_input":{"command":"rg -n someIndexedSymbol ."},"tool_use_id":"call_1"}"#;
        let output = hookproj_server()
            .process(input)
            .expect("a Codex-shaped payload must reach graph search");
        for term in [
            r#""hookEventName":"PreToolUse""#,
            "additionalContext",
            "someIndexedSymbol",
        ] {
            assert!(output.contains(term), "{term}: {output}");
        }
    });
}

// C: cli_hook_augment_copilot_posttooluse_search
#[test]
fn copilot_posttooluse_search() {
    isolated(|_| {
        let server = hookproj_server();
        // The runtime tool name, the Claude tool name, and camelCase fields
        // with the arguments as a JSON string.
        for input in [
            r#"{"hook_event_name":"PostToolUse","tool_name":"rg","cwd":"/tmp/hookproj","tool_input":{"pattern":"someIndexedSymbol"},"tool_result":{"result_type":"success","text_result_for_llm":"mod.py:1"}}"#,
            r#"{"hook_event_name":"PostToolUse","tool_name":"Bash","cwd":"/tmp/hookproj","tool_input":{"command":"rg -n someIndexedSymbol ."}}"#,
            r#"{"cwd":"/tmp/hookproj","toolName":"bash","toolArgs":"{\"command\":\"grep -rn someIndexedSymbol .\"}"}"#,
        ] {
            let output = server
                .process_for(input, c"PostToolUse", c"copilot")
                .unwrap_or_else(|| panic!("no reply for {input}"));
            let root: Value = serde_json::from_str(&output).unwrap();
            let context = root["additionalContext"].as_str().expect("a context");
            assert!(context.contains("someIndexedSymbol"), "{context}");
            assert!(context.contains("mod.py"), "{context}");
            // Copilot appends the context after the tool result.
            assert!(!context.contains("below"), "{context}");
            assert!(root.get("hookSpecificOutput").is_none());
        }
        let view = server.process_for(
            r#"{"hook_event_name":"PostToolUse","tool_name":"view","cwd":"/tmp/hookproj","tool_input":{"path":"mod.py"}}"#,
            c"PostToolUse",
            c"copilot",
        );
        assert_eq!(view, None);
        let supported = |forced: &std::ffi::CStr| {
            // SAFETY: both arguments are C strings.
            unsafe {
                super::cbm_hook_augment_invocation_supported(
                    forced.as_ptr(),
                    c"copilot".as_ptr(),
                )
            }
        };
        assert!(supported(c"PostToolUse"));
        assert!(!supported(c"PreToolUse"));
    });
}

const HIT: &str = "someIndexedSymbol";

/// One Claude Code Grep search: whether it was augmented, and whether the
/// drift line came with it.
fn drift_search(
    server: &Server,
    session: &str,
    extra: &str,
    pattern: &str,
) -> (bool, bool) {
    let output = server.process(&format!(
        r#"{{"hook_event_name":"PreToolUse","session_id":"{session}",{extra}"tool_name":"Grep","cwd":"/tmp/hookproj","tool_input":{{"pattern":"{pattern}"}}}}"#
    ));
    let reminded = output.as_ref().is_some_and(|output| {
        output.contains("searches since its last mori-graph tool call")
    });
    (output.is_some(), reminded)
}

/// One graph tool call, which must get no reply.
fn drift_graph_call(server: &Server, session: &str, tool: &str) {
    let output = server.process(&format!(
        r#"{{"hook_event_name":"PostToolUse","session_id":"{session}","tool_name":"{tool}","cwd":"/tmp/hookproj","tool_input":{{}}}}"#
    ));
    assert_eq!(output, None, "{tool}");
}

// C: cli_hook_augment_drift_reminder_counts_searches
#[test]
fn drift_reminder_counts_searches() {
    isolated(|_| {
        let server = hookproj_server();
        let (a, b) = ("drift-test-a", "drift-test-b");

        // Reminders at 3, 6 and 12 searches; session b interleaves.
        for search in 1..=12 {
            if search <= 3 {
                assert_eq!(
                    drift_search(&server, b, "", HIT),
                    (true, search == 3),
                    "session b search {search}"
                );
            }
            assert_eq!(
                drift_search(&server, a, "", HIT),
                (true, matches!(search, 3 | 6 | 12)),
                "session a search {search}"
            );
        }
        // A graph call resets; the plugin tool name resets too.
        for tool in [
            "mcp__mori-graph__trace_path",
            "mcp__plugin_mori_mori-graph__search_graph",
            "mcp__codebase-memory-mcp__trace_path",
            "mcp__plugin_codebase-memory-mcp_codebase-memory-mcp__search_graph",
        ] {
            drift_graph_call(&server, a, tool);
            for search in 1..=3 {
                assert_eq!(
                    drift_search(&server, a, "", HIT),
                    (true, search == 3),
                    "{tool} search {search}"
                );
            }
        }
        // Another server's tool is no graph call: after a reset and one
        // search it leaves the count alone, so the 3rd search still carries
        // the line.
        drift_graph_call(&server, a, "mcp__mori-graph__search_graph");
        assert_eq!(drift_search(&server, a, "", HIT), (true, false));
        drift_graph_call(&server, a, "mcp__other__search");
        assert_eq!(drift_search(&server, a, "", HIT), (true, false));
        assert_eq!(drift_search(&server, a, "", HIT), (true, true));

        // The 3rd search finds nothing, so the 4th carries the line; the
        // next threshold is 6.
        let expected = [false, false, false, true, false, true];
        for (index, reminded) in expected.into_iter().enumerate() {
            let pattern = if index == 2 {
                "zzzNotIndexedAnywhere"
            } else {
                HIT
            };
            assert_eq!(
                drift_search(&server, "drift-test-c", "", pattern),
                (index != 2, reminded),
                "session c search {}",
                index + 1
            );
        }
        // Untracked: Codex, and no session_id.
        for search in 1..=6 {
            assert_eq!(
                drift_search(
                    &server,
                    "drift-test-codex",
                    r#""turn_id":"turn-1","#,
                    HIT
                ),
                (true, false),
                "untracked search {search}"
            );
            let output = server
                .process(&format!(
                    r#"{{"hook_event_name":"PreToolUse","tool_name":"Grep","cwd":"/tmp/hookproj","tool_input":{{"pattern":"{HIT}"}}}}"#
                ))
                .expect("an augmented search without a session");
            assert!(
                !output.contains("since its last codebase-memory-mcp tool call"),
                "{output}"
            );
        }
    });
}

// C: cli_hook_augment_coverage_requests_machine_json
#[test]
fn coverage_requests_machine_json() {
    isolated(|home| {
        // The cache directory holds the store and the repository.
        let cache = format!("{home}/cache");
        let repo = format!("{cache}/repo");
        let source = format!("{repo}/src/partial.c");
        std::fs::create_dir_all(format!("{repo}/src")).unwrap();
        std::fs::write(&source, "int partial(void) { return 1; }\n").unwrap();
        index_partial_file(
            &Path::new(&cache).join("hook.db"),
            "repo",
            &repo,
            c"src/partial.c",
            c"12-14",
        );

        let input = format!(
            r#"{{"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{{"file_path":"{source}"}},"cwd":"{repo}"}}"#
        );
        let output = Server::with_project("repo")
            .process(&input)
            .expect("a coverage note");
        assert!(output.contains("PARTIALLY indexed"), "{output}");
        assert!(output.contains("12-14"), "{output}");
    });
}
