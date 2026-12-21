use serde::Serialize;

#[derive(Default)]
pub(super) struct Plan {
    entries: Vec<Entry>,
}

struct Entry {
    agent: String,
    kind: String,
    /// The path as `shown` writes it. A byte that is not UTF-8 is NUL and
    /// two hex digits, `\u0000ff` in the receipt: JSON must be UTF-8, no
    /// path holds NUL, and so the escape is no other path's text. The C
    /// receipt failed to serialize for such a path.
    path: String,
}

#[derive(Serialize)]
struct Hook<'a> {
    agent: &'a str,
    path: &'a str,
}

#[derive(Serialize)]
struct Cleanup<'a> {
    agent: &'a str,
    kind: &'static str,
    operation: &'static str,
    path: &'a str,
}

#[derive(Serialize)]
struct Receipt<'a> {
    #[serde(rename = "type")]
    receipt_type: &'static str,
    agents_detected: &'a [&'a str],
    config_files_planned: Vec<&'a str>,
    instruction_files_planned: Vec<&'a str>,
    skill_files_planned: Vec<&'a str>,
    agent_files_planned: Vec<&'a str>,
    prompt_files_planned: Vec<&'a str>,
    hooks_planned: Vec<Hook<'a>>,
    cleanup_actions_planned: Vec<Cleanup<'a>>,
    writes_started: bool,
    network_after_install: bool,
    next_safe_command: &'static str,
}

impl Plan {
    pub(super) fn record(
        &mut self,
        hooks: bool,
        agent: &str,
        kind: &str,
        path: &(impl AsRef<std::path::Path> + ?Sized),
    ) {
        let path = path.as_ref();
        if path.as_os_str().is_empty() || (!hooks && kind == "hook") {
            return;
        }
        self.entries.push(Entry {
            agent: truncate(agent, 31),
            kind: truncate(kind, 31),
            path: match path.to_str() {
                Some(path) => truncate(path, 1023),
                None => crate::config_text_edit::shown_within(path, 1023),
            },
        });
    }

    pub(super) fn json(&self, agents: &[&str]) -> serde_json::Result<String> {
        let mut receipt = Receipt {
            receipt_type: "agent.install.plan.v1",
            agents_detected: agents,
            config_files_planned: Vec::new(),
            instruction_files_planned: Vec::new(),
            skill_files_planned: Vec::new(),
            agent_files_planned: Vec::new(),
            prompt_files_planned: Vec::new(),
            hooks_planned: Vec::new(),
            cleanup_actions_planned: Vec::new(),
            writes_started: false,
            network_after_install: false,
            next_safe_command: "codebase-memory-mcp install -y",
        };
        for entry in &self.entries {
            let path = entry.path.as_str();
            match entry.kind.as_str() {
                "mcp_config" => receipt.config_files_planned.push(path),
                "hook" => receipt.hooks_planned.push(Hook {
                    agent: &entry.agent,
                    path,
                }),
                "cleanup_skill" => {
                    receipt.cleanup_actions_planned.push(Cleanup {
                        agent: &entry.agent,
                        kind: "skill",
                        operation: "remove_owned_legacy_copy_if_migrated",
                        path,
                    })
                }
                kind => {
                    match kind {
                        "skill" | "skills" => {
                            receipt.skill_files_planned.push(path)
                        }
                        "agent" => receipt.agent_files_planned.push(path),
                        "prompt" => receipt.prompt_files_planned.push(path),
                        _ => {}
                    }
                    receipt.instruction_files_planned.push(path);
                }
            }
        }
        // yyjson, which wrote the receipt in C, indents by four spaces.
        let mut json = Vec::new();
        let format = serde_json::ser::PrettyFormatter::with_indent(b"    ");
        serde::Serialize::serialize(
            &receipt,
            &mut serde_json::Serializer::with_formatter(&mut json, format),
        )?;
        Ok(String::from_utf8(json).unwrap_or_default())
    }
}

fn truncate(value: &str, max: usize) -> String {
    let bytes = value.as_bytes();
    String::from_utf8_lossy(&bytes[..bytes.len().min(max)]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_groups_actions_and_skips_disabled_hooks() {
        let mut plan = Plan::default();
        plan.record(false, "Cursor", "mcp_config", ".cursor/mcp.json");
        plan.record(false, "Codex", "mcp_config", ".codex/config.toml");
        plan.record(false, "Codex", "hook", "disabled");
        plan.record(true, "Codex", "hook", "enabled");
        plan.record(true, "Codex", "cleanup_skill", "legacy");
        plan.record(true, "Codex", "skill", "skill");
        let value: serde_json::Value =
            serde_json::from_str(&plan.json(&["cursor", "codex"]).unwrap())
                .unwrap();
        assert_eq!(value["type"], "agent.install.plan.v1");
        assert_eq!(value["writes_started"], false);
        assert_eq!(value["next_safe_command"], "codebase-memory-mcp install -y");
        assert_eq!(
            value["config_files_planned"],
            serde_json::json!([".cursor/mcp.json", ".codex/config.toml"])
        );
        assert_eq!(
            value["instruction_files_planned"],
            serde_json::json!(["skill"])
        );
        assert_eq!(
            value["hooks_planned"],
            serde_json::json!([{"agent":"Codex","path":"enabled"}])
        );
        assert_eq!(value["cleanup_actions_planned"][0]["path"], "legacy");
    }

    #[test]
    fn a_path_byte_that_is_not_utf8_has_its_own_escape() {
        let mut plan = Plan::default();
        #[cfg(unix)]
        let odd = {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(b"/h/cod\xffx/config.toml")
        };
        #[cfg(not(unix))]
        let odd = "/h/cod\0ffx/config.toml";
        plan.record(false, "Codex", "mcp_config", odd);
        plan.record(false, "Codex", "mcp_config", "/h/cod\u{fffd}x/config.toml");
        let json = plan.json(&[]).unwrap();
        assert!(json.contains(r#""/h/cod\u0000ffx/config.toml""#), "{json}");
        assert!(json.contains("\"/h/cod\u{fffd}x/config.toml\""), "{json}");
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value["config_files_planned"],
            serde_json::json!([
                "/h/cod\0ffx/config.toml",
                "/h/cod\u{fffd}x/config.toml"
            ])
        );
    }

    // The receipt keeps 1023 bytes of a path. A mark is three bytes of
    // text for one path byte, and the cut must count the path byte.
    #[cfg(unix)]
    #[test]
    fn a_long_path_that_is_not_utf8_is_cut_by_its_own_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let mut bytes = vec![b'/'];
        bytes.extend(std::iter::repeat_n(0xff, 1021));
        bytes.extend(b"name.toml");
        let mut plan = Plan::default();
        plan.record(
            false,
            "Codex",
            "mcp_config",
            std::ffi::OsStr::from_bytes(&bytes),
        );
        let path = &plan.entries[0].path;
        assert_eq!(*path, format!("/{}n", "\0ff".repeat(1021)));
        assert_eq!(
            &*crate::config_text_edit::marked_bytes(path),
            &bytes[..1023]
        );

        // A UTF-8 path is cut as before.
        let mut plan = Plan::default();
        plan.record(false, "Codex", "mcp_config", &"p".repeat(2000));
        assert_eq!(plan.entries[0].path, "p".repeat(1023));
    }
}
