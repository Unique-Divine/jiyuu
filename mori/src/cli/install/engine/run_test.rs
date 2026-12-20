use crate::install::engine::sandbox::{
    install, isolated, plan_json, read, uninstall, write,
};

#[test]
fn the_sandbox_hides_the_real_home_and_path() {
    isolated(&[("CODEX_HOME", "{home}/codex")], |home| {
        assert_eq!(std::env::var("HOME").unwrap(), home);
        assert_eq!(
            std::env::var("CODEX_HOME").unwrap(),
            format!("{home}/codex")
        );
        assert_eq!(std::env::var("PATH").unwrap(), format!("{home}/bin"));
        assert!(std::env::var_os("CLAUDE_CONFIG_DIR").is_none());
    });
}

#[test]
fn a_home_without_clients_installs_nothing() {
    isolated(&[], |home| {
        let pass = install(home, "/opt/mori", false, false);
        assert!(pass.ok);
        assert_eq!(pass.errors, 0);
        assert!(
            pass.out.starts_with("Detected agents: (none)\n"),
            "{}",
            pass.out
        );
        assert_eq!(std::fs::read_dir(home).unwrap().count(), 1);
    });
}

#[test]
fn claude_code_installs_then_uninstalls_in_a_scratch_home() {
    isolated(&[], |home| {
        write(&format!("{home}/.claude/keep.txt"), "mine\n");
        write(&format!("{home}/.claude/settings.json"), "{}\n");
        let pass = install(home, "/opt/mori", false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(
            pass.out.contains("Detected agents: Claude-Code"),
            "{}",
            pass.out
        );
        assert!(read(&format!("{home}/.claude.json")).contains("/opt/mori"));
        assert!(plan_json(home, "/opt/mori").unwrap().contains("claude"));

        let pass = uninstall(home, "/opt/mori", false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(!read(&format!("{home}/.claude.json")).contains("/opt/mori"));
        assert_eq!(read(&format!("{home}/.claude/keep.txt")), "mine\n");
    });
}
