//! Kimi and Hermes hooks against real files. These need the config editors,
//! which link only with the C program.

use super::super::super::test_support::{Scratch, count, read};
use super::*;

const BINARY: &str = "/opt/codebase-memory-mcp";

// C: cli_registry_installs_kimi_rovo_amp_durable_context (Kimi hook half)
#[test]
fn kimi_hook_is_a_managed_block_that_keeps_foreign_tables() {
    let scratch = Scratch::new("kimi");
    let original = "theme = \"dark\"\n";
    let path = scratch.write("config.toml", original);
    for _ in 0..2 {
        assert_eq!(upsert_kimi_context_hook(&path, BINARY), Ok(()));
        let data = read(&path);
        assert!(data.starts_with(original));
        assert_eq!(count(&data, KIMI_HOOK_BEGIN), 1);
        assert_eq!(count(&data, KIMI_HOOK_END), 1);
        assert_eq!(
            count(
                &data,
                "[[hooks]]\nevent = \"UserPromptSubmit\"\n\
                 command = \"'/opt/codebase-memory-mcp' hook-augment --dialect kimi\"\n\
                 timeout = 5\n"
            ),
            1
        );
    }
    assert_eq!(remove_kimi_context_hook(&path), Ok(()));
    assert_eq!(read(&path), original);
    // Removing again, and from a missing file, changes nothing.
    assert_eq!(remove_kimi_context_hook(&path), Ok(()));
    assert_eq!(
        remove_kimi_context_hook(&scratch.path("absent.toml")),
        Ok(())
    );
    assert_eq!(
        upsert_kimi_context_hook(&path, "/bad\npath"),
        Err(HookError)
    );
    assert_eq!(read(&path), original);
}

// C: cli_hermes_hook_reinstalls_after_uninstall_empties_hooks, at hook level.
#[test]
fn hermes_hook_reinstalls_after_removal_empties_hooks() {
    let scratch = Scratch::new("hermes-cycle");
    let path = scratch.write("config.yaml", "theme: solarized\n");
    assert_eq!(
        upsert_hermes_context_hook(&path, BINARY),
        Ok(Ownership::Owned)
    );
    let installed = read(&path);
    assert_eq!(count(&installed, "pre_llm_call:"), 1);
    assert_eq!(count(&installed, "hook-augment"), 1);
    assert!(installed.contains("id: \"codebase-memory-mcp\""));

    assert_eq!(
        remove_hermes_context_hook(&path, BINARY),
        Ok(Ownership::Owned)
    );
    let emptied = read(&path);
    assert!(emptied.contains("theme: solarized\n"));
    assert_eq!(count(&emptied, "hooks: {}\n"), 1);
    assert!(!emptied.contains("pre_llm_call"));
    assert!(!emptied.contains("hook-augment"));

    assert_eq!(
        remove_hermes_context_hook(&path, BINARY),
        Ok(Ownership::Owned)
    );
    assert_eq!(read(&path), emptied);

    assert_eq!(
        upsert_hermes_context_hook(&path, BINARY),
        Ok(Ownership::Owned)
    );
    assert_eq!(read(&path), installed);
}

// C: cli_hermes_hook_cycle_keeps_foreign_pre_llm_hook, at hook level.
#[test]
fn hermes_hook_cycle_keeps_foreign_pre_llm_hook() {
    let scratch = Scratch::new("hermes-foreign");
    let original = "theme: solarized\n\
                    mcp_servers: {}\n\
                    hooks:\n  \
                    pre_llm_call:\n    \
                    - command: \"/usr/bin/user-hermes-hook\"\n";
    let path = scratch.write("config.yaml", original);
    assert_eq!(
        upsert_hermes_context_hook(&path, BINARY),
        Ok(Ownership::Owned)
    );
    let installed = read(&path);
    assert_eq!(count(&installed, "/usr/bin/user-hermes-hook"), 1);
    assert_eq!(count(&installed, "pre_llm_call:"), 1);
    assert_eq!(count(&installed, "hook-augment"), 1);

    assert_eq!(
        remove_hermes_context_hook(&path, BINARY),
        Ok(Ownership::Owned)
    );
    assert_eq!(read(&path), original);

    assert_eq!(
        upsert_hermes_context_hook(&path, BINARY),
        Ok(Ownership::Owned)
    );
    assert_eq!(read(&path), installed);
}

#[test]
fn hermes_item_with_our_id_in_another_shape_is_foreign() {
    let scratch = Scratch::new("hermes-shape");
    let original = "hooks:\n  pre_llm_call:\n    \
                    - id: \"codebase-memory-mcp\"\n      \
                    type: \"command\"\n      \
                    command: \"/usr/bin/other\"\n";
    let path = scratch.write("config.yaml", original);
    assert_eq!(
        upsert_hermes_context_hook(&path, BINARY),
        Ok(Ownership::Foreign)
    );
    assert_eq!(
        remove_hermes_context_hook(&path, BINARY),
        Ok(Ownership::Foreign)
    );
    assert_eq!(read(&path), original);
    assert_eq!(
        remove_hermes_context_hook(&scratch.path("absent.yaml"), BINARY),
        Ok(Ownership::Owned)
    );
    assert_eq!(
        upsert_hermes_context_hook(&path, "/bad\npath"),
        Err(HookError)
    );
}
