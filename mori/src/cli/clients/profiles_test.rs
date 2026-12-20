use super::*;
use sha2::{Digest, Sha256};

#[test]
fn all_profile_renderings_match_c_reference() {
    let mut digest = Sha256::new();
    for dialect in 0..19 {
        for tier in 0..3 {
            for access in 0..2 {
                for legacy in [false, true] {
                    let rendered = render(
                        GraphDialect::try_from(dialect).unwrap(),
                        GraphTier::try_from(tier).unwrap(),
                        GraphAccess::try_from(access).unwrap(),
                        Some("/tmp/mori"),
                        legacy,
                        false,
                    )
                    .unwrap_or_default();
                    digest.update((rendered.len() as u64).to_le_bytes());
                    digest.update(rendered.as_bytes());
                }
            }
        }
    }
    assert_eq!(
        format!("{:x}", digest.finalize()),
        "ea6290bc8e424162d699a31d45387eb4692765761760aba8373e4fc75c4c8788"
    );
}

#[test]
fn agent_profiles_use_mori_graph_and_keep_legacy_render() {
    let current = render_graph_profile(
        GraphDialect::Claude,
        GraphTier::Verify,
        GraphAccess::Direct,
        None,
    )
    .unwrap();
    let legacy = render_graph_profile_legacy(
        GraphDialect::Claude,
        GraphTier::Verify,
        GraphAccess::Direct,
        None,
    )
    .unwrap();
    assert!(current.contains("  - mcp__mori-graph__search_graph\n"));
    assert!(current.contains("mcpServers: [mori-graph]\n"));
    assert!(current.contains("skills: [mori-graph]\n"));
    assert!(!current.contains("codebase-memory-mcp"));
    assert!(legacy.contains("  - mcp__codebase-memory-mcp__search_graph\n"));
    assert!(legacy.contains("mcpServers: [codebase-memory-mcp]\n"));
    assert!(legacy.contains("skills: [codebase-memory]\n"));
    assert!(!legacy.contains("mori-graph"));
    assert_ne!(
        render_graph_prompt(GraphTier::Verify, GraphAccess::Direct),
        render_graph_prompt_legacy(GraphTier::Verify, GraphAccess::Direct)
    );
}

#[test]
fn agent_profiles_stable_tier_identity() {
    assert_eq!(graph_tier_slug(GraphTier::Scout), "codebase-memory-scout");
    assert_eq!(graph_tier_slug(GraphTier::Verify), "codebase-memory");
    assert_eq!(graph_tier_slug(GraphTier::Audit), "codebase-memory-auditor");
    assert_eq!(
        graph_tier_display_name(GraphTier::Scout),
        "Mori Graph Scout"
    );
    assert_eq!(
        graph_tier_display_name(GraphTier::Verify),
        "Mori Graph Verify"
    );
    assert_eq!(
        graph_tier_display_name(GraphTier::Audit),
        "Mori Graph Auditor"
    );
    assert!(GraphTier::try_from(3).is_err());
    assert!(GraphDialect::try_from(19).is_err());
}

#[test]
fn agent_profiles_handoff_only_dialects_fail_closed_for_direct_access() {
    for dialect in [
        GraphDialect::Augment,
        GraphDialect::Cursor,
        GraphDialect::Rovo,
        GraphDialect::Pochi,
    ] {
        assert!(!graph_dialect_direct_capable(dialect));
        assert!(
            render_graph_profile(
                dialect,
                GraphTier::Verify,
                GraphAccess::Direct,
                Some("/opt/cbm")
            )
            .is_none()
        );
    }
}

#[test]
fn agent_profiles_kiro_is_valid_json_and_escapes_binary_path() {
    let binary = r#"/opt/cbm path/"quoted""#;
    let profile = render_graph_profile(
        GraphDialect::Kiro,
        GraphTier::Audit,
        GraphAccess::Direct,
        Some(binary),
    )
    .unwrap();
    let data: serde_json::Value = serde_json::from_str(&profile).unwrap();
    assert_eq!(data["mcpServers"]["mori-graph"]["command"], binary);
    assert_eq!(
        data["mcpServers"]["mori-graph"]["args"],
        serde_json::json!(["--tool-profile", "analysis"])
    );
    assert!(profile.contains("@mori-graph/check_index_coverage"));
}

#[test]
fn agent_profiles_codex_declares_transport_and_escapes_binary_path() {
    let binary = r"C:\cbm bin\codebase-memory-mcp.exe";
    for (tier, profile) in
        [(GraphTier::Scout, "scout"), (GraphTier::Verify, "analysis")]
    {
        let output = render_graph_profile(
            GraphDialect::Codex,
            tier,
            GraphAccess::Direct,
            Some(binary),
        )
        .unwrap();
        assert!(output.contains(&format!("[mcp_servers.mori-graph]\ncommand = {}\nargs = [\"--tool-profile={profile}\"]\n", quoted(binary))));
    }
    for binary in [None, Some("")] {
        assert!(
            render_graph_profile(
                GraphDialect::Codex,
                GraphTier::Verify,
                GraphAccess::Direct,
                binary
            )
            .is_none()
        );
    }
    let rc1 = render_graph_profile_codex_rc1(GraphTier::Verify).unwrap();
    assert!(
        rc1.contains("[mcp_servers.codebase-memory-mcp]\nenabled_tools = [")
    );
    assert!(!rc1.contains("command = "));
}
