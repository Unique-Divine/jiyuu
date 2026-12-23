//! The test_cli.c cases that pin the augmenter's parsers and fixed strings.
//! None of them opens a store or reads the environment.

use super::test_support::{cstring, noop, specific};
use super::*;

fn graph_tool(tool: &CStr) -> bool {
    // SAFETY: the tool is a C string.
    unsafe { cbm_hook_augment_is_graph_tool(tool.as_ptr()) }
}

// C: cli_hook_augment_is_graph_tool_accepts_both_keys
#[test]
fn is_graph_tool_accepts_both_keys() {
    for tool in [
        c"mcp__mori-graph__search_graph",
        c"mcp__codebase-memory-mcp__trace_path",
        c"mcp__plugin_mori_mori-graph__search_graph",
        c"mcp__plugin_codebase-memory-mcp_codebase-memory-mcp__search_graph",
    ] {
        assert!(graph_tool(tool), "{tool:?}");
    }
    for tool in [
        c"mcp__other__search",
        c"mcp__other__mori-graph__search",
        c"mcp__other_mori-graph__search",
        c"mcp__plugin__mori-graph__search",
        c"mcp__not-mori-graph__search",
        c"mcp__mori-graph-extra__search",
        c"mcp__mori-graph__",
        c"mori-graph__search_graph",
        c"Grep",
    ] {
        assert!(!graph_tool(tool), "{tool:?}");
    }
    // SAFETY: the entry point accepts null.
    assert!(!unsafe { cbm_hook_augment_is_graph_tool(ptr::null()) });
}

fn admission_notice(reason: c_int, dialect: Option<&CStr>) -> Option<&str> {
    let notice = cbm_hook_admission_notice(
        reason,
        dialect.map_or(ptr::null(), CStr::as_ptr),
    );
    // SAFETY: a non-null notice is a static C string.
    (!notice.is_null())
        .then(|| unsafe { CStr::from_ptr(notice) }.to_str().unwrap())
}

// C: cli_hook_conflict_emits_stdout_notice_issue1388
#[test]
fn conflict_emits_stdout_notice_issue1388() {
    // cbm_hook_admission_t in cli/cli.h.
    const DAEMON_ABSENT: c_int = 0;
    const DAEMON_CONFLICT: c_int = 1;

    let conflict = admission_notice(DAEMON_CONFLICT, None).unwrap();
    assert!(conflict.contains("systemMessage"));
    assert!(conflict.contains("cannot serve this binary"));
    // A conflicted daemon must be stopped, not started.
    assert!(conflict.contains("daemon stop"));

    let absent = admission_notice(DAEMON_ABSENT, None).unwrap();
    assert!(absent.contains("daemon start"));
    assert_ne!(conflict, absent);
    assert!(!conflict.contains("no CBM daemon is running"));

    // Other dialects do not consume a bare stdout JSON object.
    assert_eq!(admission_notice(DAEMON_CONFLICT, Some(c"codex")), None);
    assert_eq!(admission_notice(DAEMON_ABSENT, Some(c"codex")), None);
}

fn sanitized(input: &[u8], cap: usize) -> Vec<u8> {
    let input = cstring(input);
    let mut output = vec![0xff_u8; cap];
    // SAFETY: the input is a C string and the output holds `cap` bytes.
    unsafe {
        cbm_hook_sanitize_metadata_for_testing(
            input.as_ptr(),
            output.as_mut_ptr().cast(),
            cap,
        );
    }
    CStr::from_bytes_until_nul(&output)
        .unwrap()
        .to_bytes()
        .to_vec()
}

// C: cli_hook_metadata_rejects_truncated_utf8_without_oob
#[test]
fn metadata_rejects_truncated_utf8_without_oob() {
    // A lead byte whose continuation bytes would lie past the terminator.
    assert_eq!(sanitized(b"\xf0", 16), b"?");

    let invalid: [(&[u8], &[u8]); 8] = [
        (b"\x80", b"?"),
        (b"\xc0\x80", b"??"),
        (b"\xc1\xbf", b"??"),
        (b"\xe0\x80\x80", b"???"),
        (b"\xed\xa0\x80", b"???"),
        (b"\xf0\x80\x80\x80", b"????"),
        (b"\xf4\x90\x80\x80", b"????"),
        (b"\xf5\x80\x80\x80", b"????"),
    ];
    for (input, expected) in invalid {
        assert_eq!(sanitized(input, 16), expected, "{input:?}");
    }

    let valid = b"A\xe2\x82\xac\xf4\x8f\xbf\xbfZ";
    assert_eq!(sanitized(valid, 16), valid);
    assert_eq!(sanitized(b"A\xe2\x82\xac", 4), b"A");
}

// C: cli_hook_augment_copilot_posttooluse_noop_gate
#[test]
fn copilot_posttooluse_noop_gate() {
    let ls = r#"{"tool_name":"bash","tool_input":{"command":"ls -la"}}"#;
    let search =
        r#"{"tool_name":"bash","tool_input":{"command":"rg -n FooService ."}}"#;
    let string_ls = r#"{"toolName":"powershell","toolArgs":"{\"command\":\"Get-ChildItem\"}"}"#;
    let edit = r#"{"tool_name":"edit","tool_input":{"path":"a.c"}}"#;
    let grep = r#"{"tool_name":"grep","tool_input":{"pattern":"FooService"}}"#;
    let (post, copilot) = (Some(c"PostToolUse"), Some(c"copilot"));
    assert!(noop(ls, post, copilot));
    assert!(!noop(search, post, copilot));
    assert!(noop(string_ls, post, copilot));
    assert!(noop(edit, post, copilot));
    assert!(!noop(grep, post, copilot));
    assert!(!noop(ls, Some(c"SessionStart"), copilot));
    assert!(!noop(ls, None, copilot));

    // The Claude dialect keeps its un-forced PreToolUse Bash gate.
    let claude_ls = r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls -la"}}"#;
    assert!(noop(claude_ls, None, None));
    assert!(noop(claude_ls, None, Some(c"gemini")));
    assert!(!noop(edit, None, None));
}

fn bash_pattern(command: &str) -> Option<String> {
    let command = cstring(command);
    let mut out = [0_u8; 256];
    // SAFETY: the command is a C string and the buffer holds its length.
    let found = unsafe {
        cbm_hook_augment_parse_bash_pattern_for_testing(
            command.as_ptr(),
            out.as_mut_ptr().cast(),
            out.len(),
        )
    };
    found.then(|| {
        let pattern = CStr::from_bytes_until_nul(&out).unwrap();
        pattern.to_str().unwrap().to_owned()
    })
}

// C: cli_hook_augment_bash_pattern_extractor
#[test]
fn bash_pattern_extractor() {
    for command in [
        // Common forms.
        "rg -n CreateStripeCheckout .",
        "grep -rn CreateStripeCheckout .",
        "grep -e CreateStripeCheckout .",
        "ag CreateStripeCheckout src/",
        "git grep CreateStripeCheckout .",
        // Flags that take a value are skipped.
        "grep -A 5 CreateStripeCheckout .",
        "rg -t py CreateStripeCheckout .",
        // An environment assignment and wrappers.
        "FOO=bar rg CreateStripeCheckout .",
        "rtk grep -n CreateStripeCheckout .",
        "tokf run rg CreateStripeCheckout .",
        "env FOO=bar rg CreateStripeCheckout .",
        // The end-of-flags separator.
        "grep -- CreateStripeCheckout .",
    ] {
        assert_eq!(
            bash_pattern(command).as_deref(),
            Some("CreateStripeCheckout"),
            "{command}"
        );
    }
    for command in [
        // rtk's -l takes a value, unlike grep's.
        "rtk grep -l 80 CreateStripeCheckout .",
        "grep -f /path/patterns .",
        "grep -e FOO -e BAR .",
        "ls -la",
        "",
    ] {
        assert_eq!(bash_pattern(command), None, "{command}");
    }
    let mut out = [0; 256];
    // SAFETY: the entry point accepts a null command and the buffer holds
    // its length.
    assert!(!unsafe {
        cbm_hook_augment_parse_bash_pattern_for_testing(
            ptr::null(),
            out.as_mut_ptr(),
            out.len(),
        )
    });
}

// C: cli_hook_augment_bash_overlong_token_fails_open
#[test]
fn bash_overlong_token_fails_open() {
    let word = "A".repeat(256);
    let input = format!(
        r#"{{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{{"command":"rg {word} ."}}}}"#
    );
    assert!(noop(&input, None, None));
}

fn no_project_guidance(event: &CStr, ignored: bool) -> &'static str {
    // SAFETY: the event is a C string and the result is a static C string.
    unsafe {
        let guidance = cbm_hook_no_project_index_guidance_for_testing(
            event.as_ptr(),
            ignored,
        );
        assert!(!guidance.is_null());
        CStr::from_ptr(guidance)
    }
    .to_str()
    .unwrap()
}

// C: cli_hook_augment_subagent_no_project_guidance_is_read_only
#[test]
fn subagent_no_project_guidance_is_read_only() {
    let session = no_project_guidance(c"SessionStart", false);
    let subagent = no_project_guidance(c"SubagentStart", false);
    let worktree = no_project_guidance(c"SessionStart", true);
    assert!(session.contains("Run index_repository"));
    assert!(subagent.contains("Ask the parent agent to run index_repository"));
    assert!(subagent.contains("do not attempt graph mutation"));
    assert!(!subagent.contains("Run index_repository"));
    assert!(worktree.contains("ignore_worktrees is enabled"));
    assert!(worktree.contains("do not run index_repository"));
}

/// `cbm_hook_augment_tool_json_for_testing` with a path buffer of `cap`
/// bytes: the reply and the normalized path.
fn tool_json(
    input: &str,
    dialect: Option<&CStr>,
    context: &CStr,
    cap: usize,
) -> Option<(String, String)> {
    let input = cstring(input);
    let mut path = vec![0_u8; cap];
    // SAFETY: the strings are C strings or null and the path buffer holds
    // `cap` bytes.
    let output = unsafe {
        CBytes::new(cbm_hook_augment_tool_json_for_testing(
            input.as_ptr(),
            dialect.map_or(ptr::null(), CStr::as_ptr),
            context.as_ptr(),
            path.as_mut_ptr().cast(),
            cap,
        ))
    }?;
    let path = CStr::from_bytes_until_nul(&path).unwrap();
    Some((
        String::from_utf8(output.bytes().to_vec()).unwrap(),
        path.to_str().unwrap().to_owned(),
    ))
}

// C: cli_hook_augment_post_read_event_and_path_contract
#[test]
fn post_read_event_and_path_contract() {
    let cases: [(Option<&CStr>, &str, &str, &str); 6] = [
        (
            None,
            r#"{"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{"file_path":"src/a.c"},"cwd":"/repo"}"#,
            "PostToolUse",
            "/repo/src/a.c",
        ),
        (
            Some(c"gemini"),
            r#"{"hook_event_name":"AfterTool","tool_name":"read_file","tool_input":{"file_path":"src/b.c"},"cwd":"/repo"}"#,
            "AfterTool",
            "/repo/src/b.c",
        ),
        (
            Some(c"qwen"),
            r#"{"hook_event_name":"PostToolUse","tool_name":"ReadFile","tool_input":{"path":"src\\c.c"},"cwd":"C:/repo"}"#,
            "PostToolUse",
            "C:/repo/src/c.c",
        ),
        (
            Some(c"qoder"),
            r#"{"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{"path":"src/d.c"},"cwd":"/repo"}"#,
            "PostToolUse",
            "/repo/src/d.c",
        ),
        (
            Some(c"factory"),
            r#"{"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{"file_path":"src/e.c"},"cwd":"/repo"}"#,
            "PostToolUse",
            "/repo/src/e.c",
        ),
        (
            Some(c"augment"),
            r#"{"hook_event_name":"PostToolUse","tool_name":"view","tool_input":{"path":"src/f.c"},"cwd":"/repo"}"#,
            "PostToolUse",
            "/repo/src/f.c",
        ),
    ];
    for (dialect, input, event, expected_path) in cases {
        let (output, path) =
            tool_json(input, dialect, c"coverage-context", 4096)
                .unwrap_or_else(|| panic!("no reply for {input}"));
        assert_eq!(path, expected_path);
        let specific = specific(&output);
        assert_eq!(specific["hookEventName"], event);
        assert_eq!(specific["additionalContext"], "coverage-context");
    }
    assert_eq!(
        tool_json(
            r#"{"hook_event_name":"PreToolUse","tool_name":"Read","tool_input":{"file_path":"a.c"},"cwd":"/repo"}"#,
            None,
            c"context",
            64
        ),
        None
    );
    assert_eq!(
        tool_json(
            r#"{"hook_event_name":"PostToolUse","tool_name":"Read","tool_input":{"file_path":"a.c"},"cwd":"relative"}"#,
            None,
            c"context",
            64
        ),
        None
    );
}

// C: cli_hook_augment_path_is_abs
#[test]
fn path_is_abs() {
    let absolute = |path: &CStr| {
        // SAFETY: the path is a C string.
        unsafe { cbm_hook_path_is_abs(path.as_ptr()) }
    };
    assert!(absolute(c"/home/u/proj"));
    // Windows drive roots.
    assert!(absolute(c"C:/Users/me/proj"));
    assert!(absolute(c"C:/"));
    assert!(absolute(c"C:"));
    assert!(absolute(c"d:/lowercase/drive"));
    assert!(!absolute(c"relative/path"));
    assert!(!absolute(c"proj"));
    assert!(!absolute(c""));
    // SAFETY: the entry point accepts null.
    assert!(!unsafe { cbm_hook_path_is_abs(ptr::null()) });
}
