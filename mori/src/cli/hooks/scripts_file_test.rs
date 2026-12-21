//! Hook scripts against real files. These need the text editor and
//! `cbm_mkdir_p_ex`, which link only with the C program.

use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::super::super::test_support::{Scratch, read};
use super::super::super::upsert_claude_hooks;
use super::super::{
    RELEASED_SESSION_SCRIPT, RELEASED_SUBAGENT_SCRIPT,
    build_released_gate_script,
};
use super::*;

const BINARY: &str = "/usr/local/bin/codebase-memory-mcp";
const UNSET: ClaudeContext<'static> = ClaudeContext {
    config_dir: None,
    previous_binary: None,
};

fn mode(path: &str) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

// C: cli_hook_gate_script_no_predictable_tmp_issue384 and
// cli_hook_scripts_platform_shape_issue929 (POSIX half)
#[test]
fn install_writes_the_three_scripts_under_the_config_dir() {
    let scratch = Scratch::new("scripts-install");
    let home = scratch.path("home");
    for script in ClaudeScript::ALL {
        assert!(install_claude_hook_script(&UNSET, script, &home, BINARY));
        let path = format!("{home}/.claude/hooks/{}", script.name());
        assert_eq!(
            read(&path),
            build_current_hook_script(script, BINARY).unwrap()
        );
        assert_eq!(mode(&path), 0o755);
        assert!(hook_script_write_would_succeed(
            &UNSET,
            &home,
            BINARY,
            script.name()
        ));
        // No .cmd twin on POSIX.
        assert!(!std::path::Path::new(&format!("{path}.cmd")).exists());
        // Installing again is accepted and changes nothing.
        assert!(install_claude_hook_script(&UNSET, script, &home, BINARY));
    }
    let gate = read(&format!("{home}/.claude/hooks/cbm-code-discovery-gate"));
    assert!(!gate.contains("/tmp"));
    assert!(!gate.contains("PPID"));
    assert!(gate.contains("hook-augment"));
    assert!(!install_claude_hook_script(
        &UNSET,
        ClaudeScript::Gate,
        "",
        BINARY
    ));
    assert!(!install_claude_hook_script(
        &UNSET,
        ClaudeScript::Gate,
        &home,
        "/bad\npath"
    ));
}

#[test]
fn install_honors_a_custom_config_dir() {
    let scratch = Scratch::new("scripts-custom");
    let config_dir = scratch.path("custom claude");
    let context = ClaudeContext {
        config_dir: Some(config_dir.as_ref()),
        previous_binary: None,
    };
    assert!(install_claude_hook_script(
        &context,
        ClaudeScript::Session,
        "/nonexistent-home",
        BINARY
    ));
    assert!(
        read(&format!("{config_dir}/hooks/cbm-session-reminder"))
            .contains("SessionStart context adapter")
    );
}

// C: cli_upgrade_migrates_released_claude_hook_scripts (script half)
#[test]
fn upgrade_migrates_released_claude_hook_scripts() {
    let scratch = Scratch::new("scripts-upgrade");
    let home = scratch.path("");
    let home = home.trim_end_matches('/');
    let binary = "/opt/codebase-memory-mcp";
    let released_gate = build_released_gate_script(binary).unwrap();
    for (script, released) in [
        (ClaudeScript::Gate, released_gate.as_str()),
        (ClaudeScript::Session, RELEASED_SESSION_SCRIPT),
        (ClaudeScript::Subagent, RELEASED_SUBAGENT_SCRIPT),
    ] {
        let path =
            scratch.write(&format!(".claude/hooks/{}", script.name()), released);
        assert!(hook_script_write_would_succeed(
            &UNSET,
            home,
            binary,
            script.name()
        ));
        assert!(install_claude_hook_script(&UNSET, script, home, binary));
        assert_eq!(
            read(&path),
            build_current_hook_script(script, binary).unwrap()
        );
    }
}

// C: cli_upgrade_preserves_near_legacy_claude_hook_script,
// cli_dry_run_predicts_refused_hook_script_issue1387 and
// cli_claude_hook_script_collisions_are_not_registered (script half)
#[test]
fn a_modified_script_is_foreign_and_stays() {
    let scratch = Scratch::new("scripts-near-legacy");
    let home = scratch.path("");
    let home = home.trim_end_matches('/');
    let binary = "/opt/codebase-memory-mcp";
    let modified = format!(
        "{}# user change\n",
        build_released_gate_script(binary).unwrap()
    );
    let path = scratch.write(".claude/hooks/cbm-code-discovery-gate", &modified);
    assert!(!hook_script_write_would_succeed(
        &UNSET,
        home,
        binary,
        "cbm-code-discovery-gate"
    ));
    assert!(!install_claude_hook_script(
        &UNSET,
        ClaudeScript::Gate,
        home,
        binary
    ));
    assert_eq!(read(&path), modified);
    // A script written for another binary is not ours either.
    let other =
        build_current_hook_script(ClaudeScript::Gate, "/other/mori").unwrap();
    fs::write(&path, &other).unwrap();
    assert!(!install_claude_hook_script(
        &UNSET,
        ClaudeScript::Gate,
        home,
        binary
    ));
    assert_eq!(read(&path), other);
}

#[test]
fn the_dry_run_check_reads_only() {
    let scratch = Scratch::new("scripts-dry-run");
    let home = scratch.path("home");
    // Nothing on disk: the write would succeed, and nothing is created.
    assert!(hook_script_write_would_succeed(
        &UNSET,
        &home,
        BINARY,
        "cbm-session-reminder"
    ));
    assert!(!std::path::Path::new(&home).exists());
    assert!(!hook_script_write_would_succeed(&UNSET, "", BINARY, "x"));
}

// C: repro_issue409_install_wires_hook_augment_not_blocking_gate
#[test]
#[ignore = "stale repro: a gate script that is not ours stays (#1387), and \
            the search matcher is now Grep|Glob|Bash"]
fn repro_issue409_install_wires_hook_augment_not_blocking_gate() {
    let scratch = Scratch::new("scripts-repro-409");
    let home = scratch.path("");
    let home = home.trim_end_matches('/');
    // The blocking gate a release before v0.7.0 left on disk.
    let script_path = scratch.write(
        ".claude/hooks/cbm-code-discovery-gate",
        concat!(
            "#!/bin/bash\n",
            "# Gate hook: nudges Claude toward codebase-memory-mcp for code ",
            "discovery.\n",
            "# First Grep/Glob/Read per session -> block. Subsequent -> ",
            "allow.\n",
            "# PPID = Claude Code process PID, unique per session.\n",
            "GATE=/tmp/cbm-code-discovery-gate-$PPID\n",
            "if [ -f \"$GATE\" ]; then exit 0; fi\n",
            "touch \"$GATE\"\n",
            "echo 'BLOCKED: use codebase-memory-mcp' >&2\n",
            "exit 2\n",
        ),
    );
    let settings_path = scratch.write(
        ".claude/settings.json",
        "{\"hooks\":{\"PreToolUse\":[\
         {\"matcher\":\"Grep|Glob|Read\",\
         \"hooks\":[{\"type\":\"command\",\
         \"command\":\"~/.claude/hooks/cbm-code-discovery-gate\"}]}]}}",
    );

    assert_eq!(upsert_claude_hooks(&UNSET, &settings_path, None), Ok(()));
    install_claude_hook_script(&UNSET, ClaudeScript::Gate, home, BINARY);

    let script = read(&script_path);
    assert!(!script.contains("PPID"), "{script}");
    assert!(!script.contains("exit 2"), "{script}");
    assert!(script.contains("hook-augment"), "{script}");
    let settings = read(&settings_path);
    assert!(settings.contains("cbm-code-discovery-gate"), "{settings}");
    assert!(settings.contains("\"Grep|Glob\""), "{settings}");
    assert!(!settings.contains("Glob|Read"), "{settings}");
}

// C: cli_uninstall_removes_claude_hook_scripts,
// cli_uninstall_preserves_modified_claude_hook_script and
// cli_uninstall_preserves_hook_script_with_modified_binary (script half)
#[test]
fn removal_deletes_owned_bytes_only() {
    let scratch = Scratch::new("scripts-remove");
    let current = build_current_hook_script(ClaudeScript::Gate, BINARY).unwrap();
    let released = build_released_gate_script(BINARY).unwrap();

    for owned in [current.as_str(), released.as_str()] {
        let path = scratch.write("hooks/gate", owned);
        assert_eq!(
            remove_owned_hook_script(&path, &current, &[&released]),
            Ok(Ownership::Owned)
        );
        assert!(!std::path::Path::new(&path).exists());
    }
    let path = scratch.path("hooks/gate");
    assert_eq!(
        remove_owned_hook_script(&path, &current, &[&released]),
        Ok(Ownership::Owned)
    );

    let modified = format!("{current}# mine\n");
    scratch.write("hooks/gate", &modified);
    assert_eq!(
        remove_owned_hook_script(&path, &current, &[&released]),
        Ok(Ownership::Foreign)
    );
    assert_eq!(read(&path), modified);
    // The legacy twin cleanup treats a foreign file as success.
    assert_eq!(
        remove_owned_legacy_hook_script(
            &scratch.path("hooks"),
            "gate",
            &current,
            &[&released]
        ),
        Ok(())
    );
    assert_eq!(read(&path), modified);
}

// C: cli_augment_installs_session_context_and_subagent (script half)
#[test]
fn augment_scripts_install_with_their_parent_directory() {
    let scratch = Scratch::new("scripts-augment");
    let session = scratch.path("augment/hooks/codebase-memory-session.sh");
    let coverage = scratch.path("augment/hooks/codebase-memory-coverage.sh");
    assert!(install_augment_session_script(BINARY, &session));
    assert!(install_augment_coverage_script(BINARY, &coverage));
    assert_eq!(
        read(&session),
        build_augment_session_script(BINARY).unwrap()
    );
    assert_eq!(
        read(&coverage),
        build_augment_coverage_script(BINARY).unwrap()
    );
    assert_eq!(mode(&session), 0o755);

    fs::write(&session, "#!/bin/sh\necho mine\n").unwrap();
    assert!(!install_augment_session_script(BINARY, &session));
    assert_eq!(read(&session), "#!/bin/sh\necho mine\n");
    assert!(!install_augment_session_script(BINARY, ""));
    assert!(!install_augment_session_script("/bad\npath", &coverage));
}
