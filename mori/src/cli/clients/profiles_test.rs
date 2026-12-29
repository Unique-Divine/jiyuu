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
    let handoff = render_graph_profile(
        GraphDialect::Codex,
        GraphTier::Verify,
        GraphAccess::Handoff,
        None,
    )
    .unwrap();
    assert!(!handoff.contains("[mcp_servers."));
    let rc1 = render_graph_profile_codex_rc1(GraphTier::Verify).unwrap();
    assert!(
        rc1.contains("[mcp_servers.codebase-memory-mcp]\nenabled_tools = [")
    );
    assert!(!rc1.contains("command = "));
}

use GraphAccess::*;
use GraphDialect::*;
use GraphTier::*;

fn direct(dialect: GraphDialect, tier: GraphTier) -> String {
    render_graph_profile(dialect, tier, Direct, Some("/opt/codebase memory/cbm"))
        .unwrap()
}

fn has_mutator(value: &str) -> bool {
    [
        "index_repository",
        "delete_project",
        "manage_adr",
        "ingest_traces",
    ]
    .iter()
    .any(|word| value.contains(word))
}

#[test]
fn agent_profiles_direct_dialects_are_coverage_aware_and_read_only() {
    for (dialect, syntax, read, grep) in [
        (Claude, "permissionMode: plan", "  - Read\n", "  - Grep\n"),
        (Codex, "sandbox_mode = \"read-only\"", "read", "grep"),
        (
            Gemini,
            "kind: local",
            "  - read_file\n",
            "  - grep_search\n",
        ),
        (
            Qwen,
            "approvalMode: plan",
            "  - read_file\n",
            "  - grep_search\n",
        ),
        (
            Copilot,
            "mori-graph/check_index_coverage",
            "  - read\n",
            "source read/grep fallback",
        ),
        (Opencode, "  \"*\": deny", "  read: allow", "  grep: allow"),
        (Kilo, "mode: subagent", "  read: allow", "  grep: allow"),
        (Kiro, "\"includeMcpJson\": false", "\"read\"", "\"grep\""),
        (
            Junie,
            "mcpServers: [\"codebase-memory-",
            "\"Read\"",
            "\"Grep\"",
        ),
        (
            Qoder,
            "mcp__mori-graph__check_index_coverage",
            "tools: Read,Grep,Glob,mcp__mori-graph__",
            "Read,Grep",
        ),
        (
            Codebuddy,
            "permissionMode: plan",
            "tools: Read,Grep,Glob,",
            "Read,Grep",
        ),
        (
            Factory,
            "mcp__mori-graph__check_index_coverage",
            "tools: [\"Read\", \"LS\", \"Grep\", \"Glob\"",
            "source read/grep fallback",
        ),
        (
            Vibe,
            "agent_type = \"subagent\"",
            "\"read_file\"",
            "\"grep_search\"",
        ),
        (Omp, "read-summarize: false", "  - read\n", "  - grep\n"),
        (Grok, "mcpInheritance:", "read_file", "grep"),
    ] {
        for tier in [Scout, Verify, Audit] {
            let output = direct(dialect, tier);
            for expected in [
                "mori-graph",
                "check_index_coverage",
                syntax,
                read,
                grep,
                "source read/grep fallback",
            ] {
                assert!(
                    output.contains(expected),
                    "{dialect:?} {tier:?}: {expected}"
                );
            }
            assert!(!has_mutator(&output));
        }
    }
}

#[test]
fn agent_profiles_tiers_encode_distinct_evidence_budgets() {
    let scout = direct(Claude, Scout);
    let verify = direct(Claude, Verify);
    let audit = direct(Claude, Audit);
    for expected in [
        "3-4 narrow graph calls",
        "positive, provisional",
        "all/none claims",
    ] {
        assert!(scout.contains(expected));
    }
    for expected in [
        "mcp__mori-graph__query_graph",
        "mcp__mori-graph__detect_changes",
    ] {
        assert!(!scout.contains(expected));
        assert!(verify.contains(expected) && audit.contains(expected));
    }
    for expected in [
        "default tier",
        "task-directed evidence",
        "scope coverage before negative claims",
    ] {
        assert!(verify.contains(expected));
    }
    for expected in [
        "bounded scope",
        "current graph generation",
        "complete relevant pagination",
        "scope coverage",
        "source fallback",
    ] {
        assert!(audit.contains(expected));
    }
}

#[test]
fn agent_profiles_handoff_requires_parent_evidence_without_child_mcp() {
    for dialect in 0..19 {
        for tier in [Scout, Verify, Audit] {
            let output = render_graph_profile(
                GraphDialect::try_from(dialect).unwrap(),
                tier,
                Handoff,
                None,
            )
            .unwrap();
            for expected in [
                "parent agent must supply",
                "coverage evidence",
                "must not call or claim access to MCP",
            ] {
                assert!(output.contains(expected));
            }
            for forbidden in [
                "mcpServers",
                "mcp__mori-graph__",
                "mcp_mori-graph_",
                "@mori-graph/",
                "mori-graph/",
            ] {
                assert!(!output.contains(forbidden));
            }
        }
    }
}

#[test]
fn agent_profiles_server_level_dialects_hard_enforce_read_only_tools() {
    let scout = direct(Junie, Scout);
    let junie = direct(Junie, Verify);
    let qoder = direct(Qoder, Verify);
    let factory = direct(Factory, Verify);
    assert!(scout.contains("mcpServers: [\"codebase-memory-scout\"]"));
    assert!(junie.contains("mcpServers: [\"codebase-memory-analysis\"]"));
    assert!(junie.contains("hard-enforces the analysis tool profile"));
    assert!(qoder.contains("mcp__mori-graph__check_index_coverage"));
    assert!(factory.contains("mcp__mori-graph__check_index_coverage"));
    assert!(qoder.contains("mcpServers:"));
    assert!(!factory.contains("mcpServers"));
    for profile in [junie, qoder, factory] {
        assert!(
            !profile.contains("instruction-enforced") && !has_mutator(&profile)
        );
    }
}

#[test]
fn agent_profiles_vibe_uses_matching_prompt_identifier_and_contract() {
    for tier in [Scout, Verify, Audit] {
        let profile = direct(Vibe, tier);
        let prompt = render_graph_prompt(tier, Direct);
        assert!(
            profile.contains(graph_tier_slug(tier))
                && profile.contains("system_prompt_id")
        );
        assert!(
            prompt.contains("check_index_coverage")
                && prompt.contains("source read/grep fallback")
        );
    }
}

#[test]
fn agent_profiles_grok_uses_dispatcher_ids_and_named_inheritance() {
    for tier in [Scout, Verify, Audit] {
        let profile = direct(Grok, tier);
        let handoff = render_graph_profile(Grok, tier, Handoff, None).unwrap();
        let name = format!("---\nname: {}\n", graph_tier_slug(tier));
        assert!(profile.contains(&name) && handoff.contains(&name));
        assert!(profile.contains(
            "tools: read_file, grep, list_dir, search_tool, use_tool\n"
        ));
        assert!(
            profile
                .contains("mcpInheritance:\n  named:\n    - mori-graph\n---\n")
        );
        assert!(
            profile.contains("mori-graph__search_graph")
                && profile.contains("mori-graph__check_index_coverage")
        );
        assert!(!profile.contains("mori-graph__*") && !has_mutator(&profile));
        assert_eq!(profile.contains("mori-graph__query_graph"), tier != Scout);
        assert!(
            handoff.contains("tools: read_file, grep, list_dir\n")
                && handoff.contains("mcpInheritance: none\n---\n")
        );
        assert!(
            !handoff.contains("use_tool") && !handoff.contains("mori-graph__")
        );
    }
}

#[test]
fn agent_profiles_render_deterministically_and_reject_invalid_inputs() {
    assert_eq!(direct(Qwen, Verify), direct(Qwen, Verify));
    assert!(GraphDialect::try_from(19).is_err());
    assert!(GraphTier::try_from(3).is_err());
    assert!(GraphAccess::try_from(2).is_err());
    assert!(render_graph_profile(Kiro, Verify, Direct, None).is_none());
}

#[test]
fn agent_profiles_omp_direct_has_prefixed_tools_and_handoff_excludes_mcp() {
    let output = direct(Omp, Verify);
    for expected in [
        "mcp__mori_graph_check_index_coverage",
        "mcp__mori_graph_search_graph",
        "read-summarize: false",
        "autoloadSkills: [mori-graph]",
    ] {
        assert!(output.contains(expected));
    }
    assert!(!output.contains("mcp__mori-graph__") && !has_mutator(&output));
    let handoff = render_graph_profile(Omp, Verify, Handoff, None).unwrap();
    assert!(
        !handoff.contains("mcp__mori_graph_")
            && !handoff.contains("mcp__mori-graph__")
    );
}

#[test]
fn agent_profiles_opencode_allows_tool_search_and_subagent_permissions() {
    let output = direct(Opencode, Verify);
    for expected in [
        "mode: subagent\n",
        "  \"*\": deny\n",
        "  read: allow\n",
        "  grep: allow\n",
        "  glob: allow\n",
        "  tool_search: allow\n",
        "  tool_search_regex: allow\n",
        "  \"mori-graph_search_graph\": allow\n",
        "  \"mori-graph_check_index_coverage\": allow\n",
    ] {
        assert!(output.contains(expected));
    }
    assert!(!output.contains("delete_project"));
}
