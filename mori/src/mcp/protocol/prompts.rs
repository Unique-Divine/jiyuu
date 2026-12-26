//! Prompt catalog and parameter validation.
use super::{Value, text};

pub(super) const LIST: &str = r##"{"prompts":[{"name":"explore_codebase","title":"Explore codebase","description":"Explore a codebase with graph-first structural discovery.","arguments":[{"name":"project","title":"Project","description":"Indexed project name from list_projects.","required":true},{"name":"question","title":"Question","description":"Architecture or implementation question to investigate.","required":true}]},{"name":"review_change_impact","title":"Review change impact","description":"Review affected callers, tests, boundaries, and risks.","arguments":[{"name":"project","title":"Project","description":"Indexed project name from list_projects.","required":true},{"name":"change","title":"Change","description":"Change, symbol, or area whose impact should be reviewed.","required":true},{"name":"base_branch","title":"Base branch","description":"Git branch or ref for detect_changes; defaults to main.","required":false}]}]}"##;

pub(super) fn get(params: Option<&Value>) -> Result<Vec<u8>, &'static str> {
    let unknown = "Invalid prompt name";
    let missing = "Missing required prompt arguments";
    let params = params.ok_or(unknown)?;
    let explore = match params.get("name").and_then(text) {
        Some("explore_codebase") => true,
        Some("review_change_impact") => false,
        _ => return Err(unknown),
    };
    let args = params.get("arguments").ok_or(missing)?;
    let arg = |key: &str| args.get(key).and_then(text).filter(|s| !s.is_empty());
    let project = arg("project").ok_or(missing)?;
    let request =
        arg(if explore { "question" } else { "change" }).ok_or(missing)?;
    let (description, body) = if explore {
        (
            "Graph-first codebase exploration",
            format!(
                r##"Explore project "{project}" to answer: {request}

Use graph tools first: search_graph to find relevant symbols, get_code_snippet for exact source, and trace_path(direction="both") for callers and callees. Use get_architecture for broad orientation and query_graph only for multi-hop patterns. Check has_more and paginate. Fall back to search_code or grep only for literal or non-code text, or where graph coverage is incomplete."##
            ),
        )
    } else {
        let branch = if args.get("base_branch").is_some() {
            arg("base_branch").ok_or("Invalid prompt arguments")?
        } else {
            "main"
        };
        (
            "Graph-first change-impact review",
            format!(
                r##"Review change impact in project "{project}" for: {request}

Use detect_changes with base_branch "{branch}", then trace_path(direction="both", include_tests=true) for affected callers, callees, and tests. Read exact definitions with get_code_snippet and use query_graph for cross-boundary patterns. Report affected callers, tests, boundaries, and risks; do not modify files."##
            ),
        )
    };
    let mut result=format!(r#"{{"description":"{description}","messages":[{{"role":"user","content":{{"type":"text","text":"#).into_bytes();
    super::json::write_str(&mut result, body.as_bytes());
    result.extend_from_slice(b"}}]}");
    Ok(result)
}
