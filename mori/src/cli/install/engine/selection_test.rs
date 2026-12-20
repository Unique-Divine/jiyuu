use super::*;

fn all() -> DetectedAgents {
    let mut agents = DetectedAgents::default();
    for (_, field, _) in CLIENTS {
        *field(&mut agents) = true;
    }
    agents
}

fn apply(spec: &str) -> (bool, DetectedAgents, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut agents = all();
    let ok = Engine::new(&mut out, &mut err).apply_selection(spec, &mut agents);
    (ok, agents, String::from_utf8(err).unwrap())
}

#[test]
fn cli_clients_selector_vocabulary_is_complete_and_strict_issue1558() {
    let (ok, selected, _) = apply("claude,codex");
    assert!(ok && selected.claude_code && selected.codex);
    assert!(!selected.cursor && !selected.opencode);

    let (ok, spaced, _) = apply(" claude , zed ");
    assert!(ok && spaced.claude_code && spaced.zed && !spaced.codex);

    let (ok, _, err) = apply("claude,codx");
    assert!(!ok);
    assert!(err.starts_with(
        "error: unknown client: codx\n\nAvailable --clients tokens:\n  \
         claude           Claude Code\n"
    ));
    assert!(err.ends_with(
        "\nExample: --clients=claude,codex\n\
         Omit --clients to configure every detected client.\n"
    ));

    let (ok, registry, _) = apply("qoder");
    assert!(ok && !registry.claude_code && !registry.cursor);
    assert!(apply("agentty").0);

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut engine = Engine::new(&mut out, &mut err);
    let agentty = agent_client_by_stable_id("agentty").unwrap().id;
    assert!(!engine.selects_registry_client(agentty));
    engine.selection = Some("agentty".into());
    assert!(engine.selects_registry_client(agentty));
    engine.selection = Some("claude,codex".into());
    assert!(!engine.selects_registry_client(agentty));

    for (token, ..) in CLIENTS {
        assert!(apply(token).0, "{token}");
    }
}

#[test]
fn empty_pieces_between_commas_are_skipped() {
    let (ok, selected, err) = apply(",, codex ,,");
    assert!(ok && selected.codex && !selected.claude_code && err.is_empty());
    assert!(apply(" , ").0);
}

#[test]
fn c_string_tokens_match_the_table() {
    for ((token, ..), c_token) in CLIENTS.iter().zip(CLIENT_TOKENS) {
        assert_eq!(c_token.to_str(), Ok(*token));
    }
}
