use super::super::test_support::{
    Scratch, count, count_hook_command, hooks_of, read,
};
use super::*;

fn upsert<'a>(path: &'a str, command: &'a str) -> HookUpsert<'a> {
    HookUpsert {
        settings_path: path.as_ref(),
        hook_event: "PreToolUse",
        matcher: Some("Bash"),
        command,
        ..HookUpsert::default()
    }
}

fn remove<'a>(path: &'a str, command: &'a str) -> HookRemove<'a> {
    HookRemove {
        settings_path: path.as_ref(),
        hook_event: "PreToolUse",
        matcher: Some("Bash"),
        match_command: command,
        ..HookRemove::default()
    }
}

#[test]
fn upsert_into_a_missing_file_writes_the_canonical_entry() {
    let scratch = Scratch::new("json-fresh");
    let path = scratch.path("nested/settings.json");
    assert_eq!(
        upsert_hooks_json(&HookUpsert {
            command_windows: Some("mori.exe hook"),
            shell: Some("powershell"),
            command_args: &["hook-augment"],
            timeout: 5,
            ..upsert(&path, "mori hook")
        }),
        Ok(())
    );
    let root = Node::parse(read(&path).as_bytes()).unwrap();
    let event = root.get("hooks").and_then(|hooks| hooks.get("PreToolUse"));
    assert_eq!(
        String::from_utf8(event.unwrap().pretty().unwrap()).unwrap(),
        r#"[
    {
        "matcher": "Bash",
        "hooks": [
            {
                "type": "command",
                "command": "mori hook",
                "args": [
                    "hook-augment"
                ],
                "command_windows": "mori.exe hook",
                "shell": "powershell",
                "timeout": 5
            }
        ]
    }
]"#
    );
}

/// The edit rewrites the whole event array, so a foreign entry's numbers
/// must come back as the file spelled them.
#[test]
fn foreign_numbers_keep_their_text_through_upsert_and_remove() {
    const FOREIGN: &str = r#"{
                "matcher": "Read",
                "big": 9007199254740993.0,
                "small": 0.000001,
                "hooks": [
                    {
                        "type": "command",
                        "command": "other",
                        "timeout": 1.50
                    }
                ]
            }"#;
    let foreign_numbers = |path: &str| {
        let text = read(path);
        ["9007199254740993.0", "0.000001", "1.50"]
            .map(|number| count(&text, number))
    };
    let scratch = Scratch::new("json-foreign-numbers");
    let path = scratch.path("settings.json");
    std::fs::write(
        &path,
        format!(r#"{{"hooks": {{"PreToolUse": [{FOREIGN}]}}}}"#),
    )
    .unwrap();

    assert_eq!(upsert_hooks_json(&upsert(&path, "mori hook")), Ok(()));
    assert_eq!(
        count_hook_command(&read(&path), "PreToolUse", "mori hook"),
        1
    );
    assert_eq!(foreign_numbers(&path), [1, 1, 1]);

    assert_eq!(remove_hooks_json(&remove(&path, "mori hook")), Ok(()));
    assert_eq!(
        count_hook_command(&read(&path), "PreToolUse", "mori hook"),
        0
    );
    assert_eq!(foreign_numbers(&path), [1, 1, 1]);
}

#[test]
fn optional_fields_are_left_out() {
    let scratch = Scratch::new("json-minimal");
    let path = scratch.path("settings.json");
    assert_eq!(
        upsert_hooks_json(&HookUpsert {
            matcher: None,
            shell: Some(""),
            timeout: 0,
            ..upsert(&path, "mori hook")
        }),
        Ok(())
    );
    let root = Node::parse(read(&path).as_bytes()).unwrap();
    let event = root.get("hooks").and_then(|hooks| hooks.get("PreToolUse"));
    assert_eq!(
        event,
        Node::parse(
            br#"[{"hooks":[{"type":"command","command":"mori hook"}]}]"#
        )
        .ok()
        .as_ref()
    );
}

#[test]
fn upsert_is_idempotent_and_remove_drops_the_event() {
    let scratch = Scratch::new("json-cycle");
    let path = scratch.write("settings.json", "{\"apiKey\":\"sk-123\"}\n");
    for _ in 0..2 {
        assert_eq!(upsert_hooks_json(&upsert(&path, "mori hook")), Ok(()));
        assert_eq!(count(&read(&path), "mori hook"), 1);
    }
    assert_eq!(remove_hooks_json(&remove(&path, "mori hook")), Ok(()));
    let after = read(&path);
    assert!(!after.contains("PreToolUse"));
    assert!(after.contains("sk-123"));
}

#[test]
fn ownership_needs_the_matcher_the_command_and_the_args() {
    let scratch = Scratch::new("json-identity");
    let original = r#"{"hooks":{"PreToolUse":[
        {"matcher":"Bash","hooks":[{"type":"command","command":"mori hook --x"}]},
        {"matcher":"Other","hooks":[{"type":"command","command":"mori hook"}]},
        {"matcher":"Bash","hooks":[{"type":"prompt","command":"mori hook"}]},
        {"matcher":"Bash","hooks":[{"type":"command","command":"mori hook","args":["a"]}]},
        {"matcher":7,"hooks":[{"type":"command","command":"mori hook"}]},
        {"matcher":"Bash","hooks":{"type":"command","command":"mori hook"}},
        "mori hook"
    ]}}"#;
    let path = scratch.write("settings.json", original);
    assert_eq!(remove_hooks_json(&remove(&path, "mori hook")), Ok(()));
    // Nothing matched, so the file was not written at all.
    assert_eq!(read(&path), original);

    assert_eq!(
        remove_hooks_json(&HookRemove {
            match_args: &["a"],
            ..remove(&path, "mori hook")
        }),
        Ok(())
    );
    let after = read(&path);
    assert_eq!(count(&after, "\"args\""), 0);
    assert_eq!(count(&after, "mori hook"), 6);
}

#[test]
fn old_matchers_and_old_commands_are_also_ours() {
    let scratch = Scratch::new("json-old");
    let path = scratch.write(
        "settings.json",
        r#"{"hooks":{"PreToolUse":[
        {"matcher":"Old","hooks":[{"type":"command","command":"released"}]},
        {"matcher":"Bash","hooks":[{"type":"command","command":"released","args":["x"]}]},
        {"matcher":"Bash","hooks":[{"type":"command","command":"mori hook"}]}
    ]}}"#,
    );
    assert_eq!(
        upsert_hooks_json(&HookUpsert {
            old_matchers: &["Old"],
            old_commands: &["released"],
            ..upsert(&path, "mori hook")
        }),
        Ok(())
    );
    let after = read(&path);
    // An old command only counts without args.
    assert_eq!(count_hook_command(&after, "PreToolUse", "released"), 1);
    assert_eq!(count_hook_command(&after, "PreToolUse", "mori hook"), 1);
    assert_eq!(hooks_of(&after, "PreToolUse", Some("Old")).len(), 0);
}

#[test]
fn match_command_overrides_the_written_command_as_identity() {
    let scratch = Scratch::new("json-match-command");
    let path = scratch.write(
        "settings.json",
        r#"{"hooks":{"PreToolUse":[
        {"matcher":"Bash","hooks":[{"type":"command","command":"identity"}]}]}}"#,
    );
    assert_eq!(
        upsert_hooks_json(&HookUpsert {
            match_command: Some("identity"),
            ..upsert(&path, "written")
        }),
        Ok(())
    );
    let after = read(&path);
    assert_eq!(count_hook_command(&after, "PreToolUse", "identity"), 0);
    assert_eq!(count_hook_command(&after, "PreToolUse", "written"), 1);
}

#[test]
fn removal_keeps_foreign_siblings_and_entries_with_extra_keys() {
    let scratch = Scratch::new("json-siblings");
    let path = scratch.write(
        "settings.json",
        r#"{"hooks":{"PreToolUse":[
        {"matcher":"Bash","hooks":[
            {"type":"command","command":"mori hook"},
            {"type":"command","command":"echo sibling"},
            {"type":"command","command":"mori hook"}]},
        {"matcher":"Bash","note":"mine","hooks":[
            {"type":"command","command":"mori hook"}]},
        {"matcher":"Bash","hooks":[{"type":"command","command":"mori hook"}]}
    ]}}"#,
    );
    assert_eq!(remove_hooks_json(&remove(&path, "mori hook")), Ok(()));
    let root = Node::parse(read(&path).as_bytes()).unwrap();
    let event = root.get("hooks").and_then(|hooks| hooks.get("PreToolUse"));
    // The entry with a user key stays, emptied. The plain one goes.
    assert_eq!(
        event,
        Node::parse(
            br#"[{"matcher":"Bash","hooks":[{"type":"command","command":"echo sibling"}]},
                {"matcher":"Bash","note":"mine","hooks":[]}]"#
        )
        .ok()
        .as_ref()
    );
}

#[test]
fn a_matcherless_identity_ignores_the_matcher_key() {
    let scratch = Scratch::new("json-matcherless");
    let path = scratch.write(
        "settings.json",
        r#"{"hooks":{"PreToolUse":[
        {"matcher":"Anything","hooks":[{"type":"command","command":"mori hook"}]},
        {"hooks":[{"type":"command","command":"mori hook"}]}]}}"#,
    );
    assert_eq!(
        remove_hooks_json(&HookRemove {
            matcher: None,
            ..remove(&path, "mori hook")
        }),
        Ok(())
    );
    let root = Node::parse(read(&path).as_bytes()).unwrap();
    let event = root.get("hooks").and_then(|hooks| hooks.get("PreToolUse"));
    // An entry with a matcher is not the one-key shape, so it stays, emptied.
    assert_eq!(
        event,
        Node::parse(br#"[{"matcher":"Anything","hooks":[]}]"#)
            .ok()
            .as_ref()
    );
}

// The C printed the surviving array again, four spaces from column 0,
// which left a two-space file with mixed indentation and no comments.
#[test]
fn remove_keeps_the_indentation_and_comments_of_what_stays() {
    let scratch = Scratch::new("json-remove-bytes");
    let ours = "{\"type\": \"command\", \"command\": \"mori hook\"}";
    let path = scratch.write(
        "settings.json",
        &format!(
            "{{\n  \"model\": \"opus\",\n  \"hooks\": {{\n    \"PreToolUse\": [\n      \
             // mine\n      {{\n        \"matcher\": \"Bash\",\n        \"hooks\": [\n          \
             {{\"type\": \"command\", \"command\": \"echo guard\"}},\n          \
             {ours}\n        ]\n      }},\n      {{\n        \"matcher\": \"Bash\",\n        \
             \"hooks\": [{ours}]\n      }},\n      {{\"hooks\": [{ours}], \"note\": 1.50}}\n    \
             ]\n  }}\n}}\n"
        ),
    );
    let mut args = remove(&path, "mori hook");
    args.matcher = None;
    assert_eq!(remove_hooks_json(&args), Ok(()));
    assert_eq!(
        read(&path),
        "{\n  \"model\": \"opus\",\n  \"hooks\": {\n    \"PreToolUse\": [\n      \
         // mine\n      {\n        \"matcher\": \"Bash\",\n        \"hooks\": [\n          \
         {\"type\": \"command\", \"command\": \"echo guard\"}\n        ]\n      },\n      \
         {\n        \"matcher\": \"Bash\",\n        \"hooks\": []\n      },\n      \
         {\"hooks\": [], \"note\": 1.50}\n    ]\n  }\n}\n"
    );
}

const OURS: &str = r#"{"hooks": [{"type": "command", "command": "mori hook"}]}"#;
const GUARD: &str = r#"{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo guard"}]}"#;

fn remove_ours(document: &str) -> (HookResult, String) {
    let scratch = Scratch::new("json-remove-comment");
    let path = scratch.write("settings.json", document);
    let mut args = remove(&path, "mori hook");
    args.matcher = None;
    (remove_hooks_json(&args), read(&path))
}

// Joining the next line to a `//` line would turn what follows our entry
// into comment text: the user's hook would stop running.
#[test]
fn remove_keeps_the_line_break_after_a_line_comment() {
    for comment in ["// user hooks,", "// keep {", "// list ["] {
        let document = |entries: &str| {
            format!(
                "{{\"hooks\": {{\"PreToolUse\": [\n  {comment}\n  {entries}\n]}}}}\n"
            )
        };
        // The indent of our entry goes with it. The space after its
        // comma stays.
        assert_eq!(
            remove_ours(&document(&format!("{OURS}, {GUARD}"))),
            (Ok(()), document(GUARD).replace("\n  {", "\n {")),
            "{comment}"
        );
        assert_eq!(
            remove_ours(&document(&format!("{GUARD}, {OURS}"))),
            (Ok(()), document(GUARD)),
            "{comment}"
        );
    }
    // A `//` inside a string, as in a URL, is no comment: the line below
    // it goes whole and no empty line stays.
    let url = "{\"hooks\": [{\"type\": \"command\", \
               \"command\": \"curl http://x\"}]}";
    let document = |entries: &str| {
        format!("{{\"hooks\": {{\"PreToolUse\": [\n  {entries}\n]}}}}\n")
    };
    assert_eq!(
        remove_ours(&document(&format!("{url},\n  {OURS}"))),
        (Ok(()), document(url))
    );
    // A quote inside a block comment opens no string: the `//` after it
    // is still a comment, and the line break below it stays.
    let quoted = "/* \" */ // user hooks,";
    let document = |entries: &str| {
        format!(
            "{{\"hooks\": {{\"PreToolUse\": [\n  {quoted}\n  {entries}\n]}}}}\n"
        )
    };
    assert_eq!(
        remove_ours(&document(&format!("{OURS}, {GUARD}"))),
        (Ok(()), document(GUARD).replace("\n  {", "\n {"))
    );
    // A `//` inside a block comment is no line comment.
    let block = format!("{GUARD} /* see http://x */");
    let document = |entries: &str| {
        format!("{{\"hooks\": {{\"PreToolUse\": [\n  {entries}\n]}}}}\n")
    };
    assert_eq!(
        remove_ours(&document(&format!("{block},\n  {OURS}"))),
        (Ok(()), document(&block))
    );
}

// A comment may end in a lone CR. `Node` once read on to the LF and took
// the user's entry for comment text, so the editor deleted that entry and
// kept ours.
#[test]
fn remove_counts_entries_after_a_comment_that_ends_in_a_lone_cr() {
    let document = |entries: &str| {
        format!(
            "{{\"hooks\": {{\"PreToolUse\": [\n  // mine\r  {entries}\n]}}}}\n"
        )
    };
    assert_eq!(
        remove_ours(&document(&format!("{GUARD},\n  {OURS}"))),
        (Ok(()), document(GUARD))
    );
}

// The uninstall case of `scripts/cli-parity.ts`: a legacy gate hook beside
// the user's own in a file `JSON.stringify(value, null, 2)` wrote.
#[test]
fn remove_leaves_a_two_space_file_two_space() {
    let scratch = Scratch::new("json-remove-indent");
    let entry = |matcher: &str, command: &str| {
        format!(
            "      {{\n        \"matcher\": \"{matcher}\",\n        \"hooks\": [\n          \
             {{\n            \"type\": \"command\",\n            \"command\": \
             \"{command}\"\n          }}\n        ]\n      }}"
        )
    };
    let document = |entries: &[String]| {
        format!(
            "{{\n  \"model\": \"opus\",\n  \"hooks\": {{\n    \"PreToolUse\": [\n{}\n    \
             ]\n  }}\n}}\n",
            entries.join(",\n")
        )
    };
    let mine = entry("Bash", "~/bin/my-own-hook");
    let gate =
        entry("Grep|Glob|Bash", "~/.claude/hooks/cbm-code-discovery-gate");
    let path = scratch.write("settings.json", &document(&[mine.clone(), gate]));
    assert_eq!(
        remove_hooks_json(&HookRemove {
            matcher: Some("Grep|Glob|Bash"),
            ..remove(&path, "~/.claude/hooks/cbm-code-discovery-gate")
        }),
        Ok(())
    );
    assert_eq!(read(&path), document(&[mine]));
}

#[test]
fn remove_is_a_no_op_without_a_file_hooks_or_event() {
    let scratch = Scratch::new("json-absent");
    let missing = scratch.path("settings.json");
    assert_eq!(remove_hooks_json(&remove(&missing, "mori hook")), Ok(()));
    assert!(!std::path::Path::new(&missing).exists());
    for document in ["{}", "{\"hooks\":{}}", "{\"hooks\":{\"Other\":[]}}"] {
        let path = scratch.write("settings.json", document);
        assert_eq!(remove_hooks_json(&remove(&path, "mori hook")), Ok(()));
        assert_eq!(read(&path), document);
    }
}

// C: cli_hook_upsert_rejects_malformed_settings
#[test]
fn malformed_or_misshapen_settings_fail_closed() {
    let scratch = Scratch::new("json-malformed");
    for original in [
        "{ this is not valid JSON\n",
        "",
        "[]",
        "{\"hooks\":[]}",
        "{\"hooks\":{\"PreToolUse\":{}}}",
    ] {
        let path = scratch.write("settings.json", original);
        assert_eq!(
            upsert_hooks_json(&upsert(&path, "mori hook")),
            Err(HookError),
            "{original:?}"
        );
        assert_eq!(
            remove_hooks_json(&remove(&path, "mori hook")),
            Err(HookError),
            "{original:?}"
        );
        assert_eq!(read(&path), original);
    }
}

// C: cli_hook_upsert_rejects_concurrent_same_event_update
#[test]
fn a_concurrent_update_between_read_and_write_is_not_lost() {
    let scratch = Scratch::new("json-race");
    let path = scratch.write(
        "settings.json",
        "{\"hooks\":{\"PreToolUse\":[{\"matcher\":\"user\",\"hooks\":[{\
         \"type\":\"command\",\"command\":\"echo existing\"}]}]}}\n",
    );
    const CONCURRENT: &str = "{\"hooks\":{\"PreToolUse\":[{\"matcher\":\"user\",\"hooks\":[{\"type\":\
         \"command\",\"command\":\"echo existing\"}]},{\"matcher\":\"concurrent\",\
         \"hooks\":[{\"type\":\"command\",\"command\":\"echo concurrent\"}]}]}}\n";
    prewrite::once(|path| std::fs::write(path, CONCURRENT).unwrap());
    assert_eq!(
        upsert_hooks_json(&upsert(&path, "mori hook")),
        Err(HookError)
    );
    assert_eq!(read(&path), CONCURRENT);
}

#[test]
fn comments_and_trailing_commas_are_read() {
    let scratch = Scratch::new("json-jsonc");
    let path = scratch.write(
        "settings.json",
        "{\n  // user note\n  \"hooks\": {\n    \"PreToolUse\": [\n      \
         {\"matcher\": \"Bash\", \"hooks\": [{\"type\": \"command\", \
         \"command\": \"echo guard\"},],},\n    ],\n  },\n}\n",
    );
    assert_eq!(upsert_hooks_json(&upsert(&path, "mori hook")), Ok(()));
    let after = read(&path);
    assert_eq!(count_hook_command(&after, "PreToolUse", "echo guard"), 1);
    assert_eq!(count_hook_command(&after, "PreToolUse", "mori hook"), 1);
    // The editor splices the event array and keeps the user's bytes.
    assert!(after.contains("// user note"));
}

// C: cli_hook_upsert_rejects_linked_settings
#[cfg(unix)]
#[test]
fn linked_settings_are_rejected_without_changing_the_target() {
    let scratch = Scratch::new("json-links");
    let original = "{\"userOwned\":true}\n";
    let target = scratch.write("user-settings.json", original);
    let settings = scratch.path("settings.json");

    std::os::unix::fs::symlink(&target, &settings).unwrap();
    assert_eq!(
        upsert_hooks_json(&upsert(&settings, "mori hook")),
        Err(HookError)
    );
    assert_eq!(read(&target), original);
    std::fs::remove_file(&settings).unwrap();

    std::fs::hard_link(&target, &settings).unwrap();
    assert_eq!(
        upsert_hooks_json(&upsert(&settings, "mori hook")),
        Err(HookError)
    );
    assert_eq!(read(&target), original);
}

// APFS refuses to create a name that is not UTF-8.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn hook_editor_keeps_the_original_bytes_of_its_file_name() {
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    let scratch = super::super::test_support::Scratch::new("byte-path");
    let path = Path::new(&scratch.path(""))
        .join(std::ffi::OsStr::from_bytes(b"settings-\xff.json"));
    let args = HookUpsert {
        settings_path: path.as_os_str(),
        hook_event: "SessionStart",
        command: "mori hook-augment",
        ..HookUpsert::default()
    };
    upsert_hooks_json(&args).unwrap();
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("mori hook-augment")
    );
    remove_hooks_json(&HookRemove {
        settings_path: path.as_os_str(),
        hook_event: "SessionStart",
        match_command: "mori hook-augment",
        ..HookRemove::default()
    })
    .unwrap();
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("mori hook-augment")
    );
}
