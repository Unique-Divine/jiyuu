use super::*;
use ProcessRole::*;

fn check(args: &[&str], role: ProcessRole, needs_client: bool) {
    let argv = std::iter::once(b"codebase-memory-mcp".as_slice())
        .chain(args.iter().map(|s| s.as_bytes()));
    let actual = process_role(argv) as c_int;
    assert_eq!(actual, role as c_int, "{args:?}");
    assert_eq!(
        crate::daemon_bootstrap::cbm_daemon_process_role_requires_client(actual),
        needs_client
    );
}

#[test]
fn default_and_ui_clients() {
    check(&[], McpClient, true);
    check(&["--ui=true", "--port=9750"], McpClient, true);
}

#[test]
fn stateless_commands() {
    for args in [
        &["--version"][..],
        &["--profile", "--help"],
        &["install", "--dry-run"],
        &["uninstall"],
        &["update", "-n"],
    ] {
        check(args, Stateless, false);
    }
}

#[test]
fn coordinated_config() {
    check(&["config", "list"], LocalCli, false);
    check(&["config", "set", "auto_watch", "false"], LocalCli, false);
    check(&["config", "--help"], Stateless, false);
}

#[test]
fn tool_help_and_calls() {
    check(&["cli", "search_graph", "--help"], Stateless, false);
    check(&["cli", "search_graph", "{}"], LocalCli, false);
}

#[test]
fn opaque_queries() {
    for value in ["install", "--version"] {
        check(&["cli", "search_code", "--query", value], LocalCli, false);
    }
}

const INTERNAL: &str = "--cbm-daemon-internal";
const PERMANENT: &str = "--cbm-daemon-permanent";

#[test]
fn internal_roles() {
    check(&[INTERNAL], Daemon, false);
    check(
        &[
            "cli",
            "--index-worker",
            "--index-worker-build",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "index_repository",
            "{}",
            "--response-out",
            "/tmp/response",
        ],
        Worker,
        false,
    );
    check(
        &["cli", "--index-worker", "index_repository", "{}"],
        Invalid,
        false,
    );
    check(
        &["cli", "search_code", "--query", "--index-worker"],
        Invalid,
        false,
    );
    check(&["hook-augment"], HookClient, true);
}

#[test]
fn ambiguous_internal_args() {
    assert_eq!(process_role(std::iter::empty()) as c_int, Invalid as c_int);
    check(&[INTERNAL, "cli"], Invalid, false);
}

#[test]
fn permanent_argv() {
    check(&[INTERNAL, PERMANENT], Daemon, false);
    check(&[PERMANENT, INTERNAL], Invalid, false);
    check(&[INTERNAL, INTERNAL], Invalid, false);
    check(&[INTERNAL, PERMANENT, "extra"], Invalid, false);
    check(&[INTERNAL, "--permanent"], Invalid, false);
}

#[test]
fn daemon_control_after_cli() {
    for command in ["start", "stop", "status"] {
        check(&["daemon", command], DaemonCtl, false);
    }
    check(&["daemon", "--help"], Stateless, false);
    check(&["cli", "search_code", "daemon", "start"], LocalCli, false);
}
