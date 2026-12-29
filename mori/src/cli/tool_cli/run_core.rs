//! Argument removal and MCP output presentation.
use std::ffi::CStr;

pub(super) const USAGE: &[u8] = b"Usage: mori cli [--quiet] [--progress] [--verbose] [--json] <tool_name> [json_args]\n  --quiet     Show errors only; cannot combine with --progress or outer --verbose\n  --progress  Show lifecycle progress even when stderr is redirected\n  --verbose   Include informational logs (preserves CBM_LOG_LEVEL=debug)\n  --json      Print the raw MCP result envelope\n  Tools that accept format support --format tree|json (default: tree).\n  --format json prints payload JSON; outer --json prints the full MCP envelope.\n";

pub(super) fn strip(args: &mut Vec<&CStr>, flag: &[u8]) -> bool {
    if let Some(i) = args.iter().position(|a| a.to_bytes() == flag) {
        args.remove(i);
        true
    } else {
        false
    }
}
pub(super) fn strip_value<'a>(
    args: &mut Vec<&'a CStr>,
    flag: &[u8],
) -> Option<&'a CStr> {
    let i = args.iter().position(|a| a.to_bytes() == flag)?;
    args.remove(i);
    (i < args.len()).then(|| args.remove(i))
}
pub(super) fn result_text(result: &[u8]) -> (bool, Option<String>) {
    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(result) else {
        return (false, None);
    };
    let is_error = parsed
        .get("isError")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let text = parsed
        .get("content")
        .and_then(|content| content.get(0))
        .and_then(|item| item.get("text"))
        .and_then(serde_json::Value::as_str)
        .map(|text| text.split('\0').next().unwrap_or_default().to_owned());
    (is_error, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cli_usage_points_to_tool_format_json_issue2102() {
        let usage = std::str::from_utf8(USAGE).unwrap();
        assert!(usage.contains("--format tree|json"));
        assert!(usage.contains("payload JSON"));
        assert!(usage.contains("full MCP envelope"));
        assert!(usage.contains("--json      Print the raw MCP result envelope"));
        assert!(usage.contains(
            "cli [--quiet] [--progress] [--verbose] [--json] <tool_name>"
        ));
        assert!(!usage.contains("[--format"));
        assert!(!usage.contains("CBM_CLI_FORMAT"));
    }
    #[test]
    fn flag_stripping_removes_only_the_first_occurrence() {
        let mut args = vec![
            c"tool",
            c"--json",
            c"--json",
            c"--response-out",
            c"--index-worker",
        ];
        assert!(strip(&mut args, b"--json"));
        assert_eq!(
            strip_value(&mut args, b"--response-out"),
            Some(c"--index-worker")
        );
        assert!(!strip(&mut args, b"--index-worker"));
        assert_eq!(args, vec![c"tool", c"--json"]);
    }
    #[test]
    fn cli_result_prints_first_text_and_retains_error_status() {
        assert_eq!(result_text(br#"{"content":[{"text":"oops"},{"text":"ignored"}],"isError":true}"#),(true,Some("oops".into())));
        assert_eq!(
            result_text(br#"{"content":[],"isError":true}"#),
            (true, None)
        );
        assert_eq!(result_text(b"not-json"), (false, None));
        assert_eq!(result_text(br#"{"isError":"true"}"#), (false, None));
    }
}
