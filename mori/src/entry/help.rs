use std::io::Write;

const USAGE: &str = r#"Usage:
  mori              Run the mori-graph MCP server on stdio
  mori cli [--quiet] [--progress] [--verbose] [--json] <tool> [args]
                                      Run one tool locally, then exit
  mori install [--dry-run]
                                      Register this binary as the mori-graph
                                      MCP server for Claude Code and Codex
  mori uninstall [-y|-n] [--dry-run] [--delete-indexes]
                                      Remove configs written by older installs
  mori update [--dry-run]
                                      Upgrade Mori through mise
  mori config <list|get|set|reset>
  mori daemon <start|stop|status>
                                      start keeps a daemon warm: CLI calls skip
                                      the per-command start-up, and hooks add
                                      graph context only while a daemon runs
  mori --version    Print version
  mori --help       Print this help

CLI output options:
  --quiet       Show errors only; disable automatic terminal progress
  --progress    Show lifecycle progress even with redirected stderr
  --verbose     Include informational diagnostics
  --json        Print the raw MCP result envelope
  --quiet cannot be combined with --progress or outer --verbose.

UI options:
  --ui=true    Enable HTTP graph visualization (persisted)
  --ui=false   Disable HTTP graph visualization (persisted)
  --port=N     Set UI port (default 9749, persisted)
  --tool-profile=analysis|scout  Expose a restricted inspection surface
"#;

pub(super) fn print_help(
    mut out: impl Write,
    version: &[u8],
    tools: Option<&[u8]>,
) {
    let _ = out.write_all(b"mori ");
    let _ = out.write_all(version);
    let _ = out.write_all(b"\n\n");
    let _ = out.write_all(USAGE.as_bytes());
    if let Some(tools) = tools {
        let _ = out.write_all(b"\n");
        let _ = out.write_all(tools);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_includes_version_and_registry() {
        let mut output = Vec::new();
        print_help(&mut output, b"dev", Some(b"Tools: tool\n"));
        assert!(
            output.starts_with(b"mori dev\n\nUsage:\n  mori              Run")
        );
        assert!(output.ends_with(b"\n\nTools: tool\n"));
        let mut without_registry = Vec::new();
        print_help(&mut without_registry, b"dev", None);
        assert_eq!(without_registry, &output[..output.len() - 13]);
    }
}
