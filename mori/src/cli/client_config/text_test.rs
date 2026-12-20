use super::*;

// cli_skill_files_content
#[test]
fn skill_files_content() {
    assert_eq!(SKILL_COUNT, 1);
    assert_eq!(SKILLS[0].name, "codebase-memory");
    let content = SKILLS[0].content;
    for expected in [
        "search_graph",
        "get_graph_schema",
        "trace_path",
        "direction",
        "detect_changes",
        "max_degree=0",
        "exclude_entry_points",
        "query_graph",
        "Cypher",
        "15 MCP Tools",
        "Gotchas",
    ] {
        assert!(content.contains(expected), "{expected}");
    }
}

// cli_codex_instructions
#[test]
fn codex_instructions() {
    assert_eq!(
        CODEX_INSTRUCTIONS,
        "For structural codebase exploration, use the installed \
         `codebase-memory` skill.\n"
    );
    assert!(!CODEX_INSTRUCTIONS.contains("search_graph"));
    assert!(!CODEX_INSTRUCTIONS.contains("trace_path"));
}

// cli_aider_instructions_are_cli_form_issue1032
#[test]
fn aider_instructions_are_cli_form_issue1032() {
    let content = AIDER_INSTRUCTIONS;
    assert!(content.contains("codebase-memory-mcp cli search_graph"));
    assert!(content.contains("codebase-memory-mcp cli trace_path"));
    assert!(content.contains("codebase-memory-mcp cli index_repository"));
    assert!(!content.contains("search_graph(name_pattern"));
    assert!(content.contains("no MCP support"));
}

// cli_agent_instructions_content
#[test]
fn agent_instructions_content() {
    for expected in [
        "search_graph",
        "trace_path",
        "get_code_snippet",
        "Scout (Tier 1)",
        "Verify (Tier 2, default)",
        "Auditor (Tier 3)",
        "check_index_coverage",
        "missed-coverage range",
        "must not call or claim MCP access",
        "# Codebase Memory\n",
        "## Codebase Knowledge Graph (codebase-memory-mcp)\n",
    ] {
        assert!(AGENT_INSTRUCTIONS.contains(expected), "{expected}");
    }
}

fn names_project_by_root(text: &str) -> bool {
    [
        "root_path",
        "contains your working directory",
        "absolute directory",
        "never a repo or folder name",
    ]
    .iter()
    .all(|expected| text.contains(expected))
}

// cli_guidance_resolves_project_by_root_path_issue1690
#[test]
fn guidance_resolves_project_by_root_path_issue1690() {
    for skill in &SKILLS {
        assert!(names_project_by_root(skill.content), "{}", skill.name);
    }
    assert!(names_project_by_root(AGENT_INSTRUCTIONS));
    assert!(names_project_by_root(AIDER_INSTRUCTIONS));
}

// cli_installed_skill_limits_match_server_contract
#[test]
fn installed_skill_limits_match_server_contract() {
    let content = SKILLS[0].content;
    assert!(content.contains("100k row ceiling"));
    assert!(content.contains("default to 50"));
    assert!(!content.contains("200-row cap"));
    assert!(!content.contains("default to 10"));
}

// cli_skill_descriptions_directive
#[test]
fn skill_descriptions_directive() {
    for skill in &SKILLS {
        assert!(skill.content.contains("Triggers on:"));
        assert!(skill.content.contains("search_graph"));
    }
}

// cli_skill_frontmatter_scalars_with_colons_are_quoted_issue1554
#[test]
fn skill_frontmatter_scalars_with_colons_are_quoted_issue1554() {
    for skill in &SKILLS {
        let body = skill.content.strip_prefix("---\n").unwrap();
        let frontmatter = &body[..body.find("\n---\n").unwrap()];
        for line in frontmatter.lines() {
            let Some((_, value)) = line.split_once(": ") else {
                continue;
            };
            // A value that holds ": " must be quoted, or a strict parser
            // reads it as a nested mapping.
            if value.contains(": ") {
                assert!(value.starts_with(['"', '\'']), "{line}");
            }
        }
    }
}

// no C unit test
#[test]
fn released_skill_contents_are_four_distinct_older_payloads() {
    for (index, released) in RELEASED_SKILL_CONTENTS.iter().enumerate() {
        assert!(released.starts_with("---\nname: codebase-memory\n"));
        assert_ne!(*released, SKILLS[0].content);
        assert!(!RELEASED_SKILL_CONTENTS[..index].contains(released));
    }
    // Only the first release range has the unquoted 14-tool text.
    assert!(RELEASED_SKILL_CONTENTS[0].contains("## 14 MCP Tools"));
    assert!(RELEASED_SKILL_CONTENTS[3].contains("description: \"Use"));
}

// no C unit test
#[test]
fn legacy_profiles_share_the_guidance_the_c_macros_appended() {
    use LegacyVerifyAgent::*;
    let profile_guidance = "Use codebase-memory-mcp for read-only structural \
                            discovery. Start with search_graph,";
    for agent in [
        Claude, Codex, Qwen, Copilot, OpenCode, Junie, Qoder, Factory,
    ] {
        assert!(
            legacy_verify_agent_content(agent).contains(profile_guidance),
            "{agent:?}"
        );
    }
    assert!(legacy_verify_agent_content(Cursor).contains(
        "Analyze code structure from graph evidence supplied by the parent"
    ));
    assert!(
        legacy_verify_agent_content(Codex)
            .starts_with("name = \"codebase-memory\"\n")
    );
    assert!(legacy_verify_agent_content(Codex).ends_with("commands.\n\"\"\"\n"));
    assert!(
        legacy_verify_agent_content(Vibe)
            .starts_with("agent_type = \"subagent\"\n")
    );
    assert!(
        legacy_verify_agent_content(VibePrompt)
            .starts_with("Use the codebase-memory graph:")
    );
}

// no C unit test. The expected file is the output of the C function,
// compiled with yyjson, for the same path.
#[test]
fn legacy_kiro_profile_matches_the_c_output() {
    assert_eq!(
        legacy_kiro_verify_agent_content(
            "/opt/my \"tools\"/codebase-memory-mcp"
        )
        .as_deref(),
        Some(include_str!("testdata/legacy_kiro_verify_agent.json"))
    );
    assert_eq!(legacy_kiro_verify_agent_content(""), None);
}
