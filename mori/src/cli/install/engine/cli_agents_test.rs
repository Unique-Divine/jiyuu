use super::*;
use crate::install::plan::Plan;

// The tests call the per-agent blocks: the entry points reach the Codex and
// OpenCode path resolvers, which need the C program to link.

#[test]
fn plan_records_antigravity_and_aider_targets() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.plan = Some(Plan::default());
    engine.install_antigravity_config("/h".as_ref(), "/bin/mori", false);
    engine.install_aider_config("/h".as_ref(), false);
    let json = engine.plan.take().unwrap().json(&[]).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        value["config_files_planned"],
        serde_json::json!(["/h/.gemini/config/mcp_config.json"])
    );
    assert_eq!(
        value["instruction_files_planned"],
        serde_json::json!([
            "/h/.gemini/GEMINI.md",
            "/h/CONVENTIONS.md",
            "/h/.aider.conf.yml"
        ])
    );
    assert!(out.is_empty() && err.is_empty());
}

#[test]
fn dry_run_install_prints_aider_targets() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.install_aider_config("/h".as_ref(), true);
    assert_eq!(engine.install_errors, 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "Aider:\n  instructions: /h/CONVENTIONS.md\n  loader: /h/.aider.conf.yml\n"
    );
    assert!(err.is_empty());
}

#[test]
fn dry_run_uninstall_prints_antigravity_and_aider_lines() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    engine.uninstall_antigravity_config("/h".as_ref(), true);
    engine.uninstall_aider_config("/h".as_ref(), true);
    assert_eq!(engine.uninstall_errors, 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        concat!(
            "Antigravity: no MCP config entry to remove\n",
            "  no instructions to remove\n",
            "Aider: no instructions + loader reference to remove\n",
        )
    );
    assert!(err.is_empty());
}
