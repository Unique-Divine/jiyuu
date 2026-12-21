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

/// Every regular file under `dir`, with its text, sorted by path.
#[cfg(unix)]
fn tree(dir: &std::path::Path) -> Vec<(std::path::PathBuf, String)> {
    let mut files = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            files.extend(tree(&path));
        } else {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            files.push((path, text));
        }
    }
    files
}

// VS Code and Copilot CLI share one durable configuration directory.
#[cfg(unix)]
#[test]
fn vscode_and_copilot_share_the_non_utf8_directory() {
    isolated(&[("COPILOT_HOME", "{home}/cop\u{fffd}")], |home| {
        let binary = &format!("{home}/.local/bin/codebase-memory-mcp");
        let vscode = if cfg!(target_os = "macos") {
            format!("{home}/Library/Application Support/Code/User")
        } else {
            format!("{home}/.config/Code/User")
        };
        std::fs::create_dir_all(&vscode).unwrap();
        let copilot =
            std::path::PathBuf::from(std::env::var_os("COPILOT_HOME").unwrap());
        std::fs::create_dir_all(&copilot).unwrap();
        std::fs::write(copilot.join("mcp-config.json"), b"{}").unwrap();
        assert!(crate::clients::detect_agents(home).copilot_cli);
        std::fs::create_dir_all(format!("{home}/.cursor")).unwrap();
        let root_paths = ["/hooks", "/skills", "/agents"];
        let in_root = || root_paths.map(|path| std::fs::metadata(path).is_ok());
        let root_before = in_root();
        let plan = plan_json(home, binary).unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&plan).unwrap();
        assert!(
            receipt["agents_detected"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("copilot-cli"))
        );
        for path in root_paths {
            assert!(!plan.contains(&format!("\"{path}")), "{plan}");
        }
        let before = tree(std::path::Path::new(home));

        let dry = install(home, binary, false, true);
        assert!(dry.ok, "{}", dry.err);
        assert_eq!(tree(std::path::Path::new(home)), before);

        let pass = install(home, binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert_eq!(pass.errors, 0, "{}", pass.err);
        assert!(
            std::fs::read_to_string(copilot.join("mcp-config.json"))
                .unwrap()
                .contains(binary)
        );
        assert!(copilot.join("hooks/codebase-memory-mcp.json").is_file());
        for path in root_paths {
            assert!(!pass.out.contains(&format!(" {path}/")), "{}", pass.out);
        }
        assert_eq!(in_root(), root_before);
        // The other detected agents are still served.
        assert!(read(&format!("{vscode}/mcp.json")).contains(binary));
        assert!(read(&format!("{home}/.cursor/mcp.json")).contains(binary));

        let pass = uninstall(home, binary, false);
        assert_eq!(pass.errors, 0, "{}", pass.err);
        assert!(
            !std::fs::read_to_string(copilot.join("mcp-config.json"))
                .unwrap()
                .contains(binary)
        );
        assert!(!copilot.join("hooks/codebase-memory-mcp.json").exists());
        for path in root_paths {
            assert!(!pass.out.contains(&format!(" {path}/")), "{}", pass.out);
        }
        assert_eq!(in_root(), root_before);
        assert!(!read(&format!("{vscode}/mcp.json")).contains(binary));
        assert!(!read(&format!("{home}/.cursor/mcp.json")).contains(binary));
    });
}

// Codex uses the configured byte path and leaves the fallback directory alone.
#[cfg(unix)]
#[test]
fn codex_home_is_edited_and_reported_with_non_utf8_bytes() {
    use std::os::unix::ffi::OsStringExt;

    isolated(&[("CODEX_HOME", "{home}/cod\u{fffd}x")], |home| {
        let binary = &format!("{home}/.local/bin/codebase-memory-mcp");
        let codex = [home.as_bytes(), b"/cod\xffx"].concat();
        let codex = std::ffi::OsString::from_vec(codex);
        std::fs::create_dir(&codex).unwrap();
        write(&format!("{home}/.codex/config.toml"), "# mine\n");
        std::fs::create_dir_all(format!("{home}/.cursor")).unwrap();
        assert!(crate::clients::detect_agents(home).codex);
        let fallback = format!("{home}/.codex");
        let before = tree(std::path::Path::new(&fallback));
        let config = std::path::Path::new(&codex).join("config.toml");

        let plan = plan_json(home, binary).unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&plan).unwrap();
        assert!(
            receipt["agents_detected"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("codex"))
        );
        let pass = install(home, binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(std::fs::read_to_string(&config).unwrap().contains(binary));
        assert!(std::path::Path::new(&codex).join("AGENTS.md").is_file());
        assert!(read(&format!("{home}/.cursor/mcp.json")).contains(binary));
        assert_eq!(tree(std::path::Path::new(&fallback)), before);

        let pass = uninstall(home, binary, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(!std::fs::read_to_string(&config).unwrap().contains(binary));
        assert!(!read(&format!("{home}/.cursor/mcp.json")).contains(binary));
        assert_eq!(tree(std::path::Path::new(&fallback)), before);
    });
}

#[cfg(unix)]
#[test]
fn non_utf8_config_overrides_do_not_skip_client_files() {
    use std::path::PathBuf;

    isolated(
        &[
            ("CLINE_DATA_DIR", "{home}/cline-\u{fffd}"),
            ("OPENCODE_CONFIG", "{home}/open-\u{fffd}.json"),
            ("CRUSH_GLOBAL_CONFIG", "{home}/crush-\u{fffd}.json"),
        ],
        |home| {
            let cline =
                PathBuf::from(std::env::var_os("CLINE_DATA_DIR").unwrap());
            let opencode =
                PathBuf::from(std::env::var_os("OPENCODE_CONFIG").unwrap());
            let crush =
                PathBuf::from(std::env::var_os("CRUSH_GLOBAL_CONFIG").unwrap());
            std::fs::create_dir_all(&cline).unwrap();
            std::fs::write(&opencode, b"{}").unwrap();
            std::fs::write(&crush, b"{}").unwrap();
            std::fs::create_dir_all(format!("{home}/.config/crush")).unwrap();
            let binary = &format!("{home}/.local/bin/codebase-memory-mcp");
            let files = [
                cline.join("settings/cline_mcp_settings.json"),
                opencode,
                crush,
                PathBuf::from(format!("{home}/.cline/mcp.json")),
            ];
            let pass = install(home, binary, false, false);
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            for path in &files {
                assert!(
                    std::fs::read_to_string(path).unwrap().contains(binary),
                    "{path:?}"
                );
            }
            for path in [
                ".cline/rules/codebase-memory-mcp.md",
                ".config/opencode/AGENTS.md",
                ".config/crush/codebase-memory.md",
            ] {
                assert!(
                    std::path::Path::new(home).join(path).is_file(),
                    "{path}"
                );
            }
            let pass = uninstall(home, binary, false);
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            for path in &files {
                assert!(
                    !std::fs::read_to_string(path).unwrap().contains(binary),
                    "{path:?}"
                );
            }
        },
    );
}

#[cfg(unix)]
#[test]
fn mori_install_registers_non_utf8_client_directories() {
    use crate::install::commands::{System, install as command_install};
    use std::path::PathBuf;

    isolated(
        &[
            ("CLAUDE_CONFIG_DIR", "{home}/claude-\u{fffd}"),
            ("CODEX_HOME", "{home}/codex-\u{fffd}"),
            ("XDG_CONFIG_HOME", "{home}/xdg-\u{fffd}"),
        ],
        |home| {
            let claude =
                PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap());
            let codex = PathBuf::from(std::env::var_os("CODEX_HOME").unwrap());
            std::fs::create_dir(&claude).unwrap();
            std::fs::create_dir(&codex).unwrap();
            std::fs::write(claude.join("settings.json"), b"{}").unwrap();
            let xdg = crate::install::engine::env(
                "XDG_CONFIG_HOME",
                crate::install::engine::BUF_1K,
            )
            .unwrap();
            assert_eq!(xdg, std::env::var_os("XDG_CONFIG_HOME").unwrap());
            assert!(xdg.as_encoded_bytes().contains(&0xff));
            let mut out = Vec::new();
            let mut err = Vec::new();
            assert_eq!(
                command_install(&[], &mut System, &mut out, &mut err).unwrap(),
                0
            );
            assert!(err.is_empty(), "{:?}", String::from_utf8_lossy(&err));
            for config in
                [claude.join(".claude.json"), codex.join("config.toml")]
            {
                assert!(
                    std::fs::read_to_string(config)
                        .unwrap()
                        .contains("mori-graph")
                );
            }
            assert!(!std::path::Path::new(home).join(".claude.json").exists());
            assert!(!std::path::Path::new(home).join(".codex").exists());
        },
    );
}

#[cfg(unix)]
#[test]
fn registry_env_paths_preserve_non_utf8_bytes_in_durable_context() {
    use std::path::PathBuf;
    isolated(
        &[
            ("KIMI_CODE_HOME", "{home}/kimi-\u{fffd}"),
            ("PI_CODING_AGENT_DIR", "{home}/omp-\u{fffd}"),
            ("XDG_CONFIG_HOME", "{home}/xdg-\u{fffd}"),
        ],
        |home| {
            let kimi =
                PathBuf::from(std::env::var_os("KIMI_CODE_HOME").unwrap());
            let omp =
                PathBuf::from(std::env::var_os("PI_CODING_AGENT_DIR").unwrap());
            let xdg =
                PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap());
            let gitlab = xdg.join("gitlab/duo");
            for dir in [&kimi, &omp, &gitlab] {
                std::fs::create_dir_all(dir).unwrap();
            }
            let binary = &format!("{home}/.local/bin/codebase-memory-mcp");
            let pass = install(home, binary, false, false);
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            let configs = [
                kimi.join("mcp.json"),
                omp.join("mcp.json"),
                gitlab.join("mcp.json"),
            ];
            for config in &configs {
                assert!(
                    std::fs::read_to_string(config).unwrap().contains(binary),
                    "{config:?}"
                );
            }
            for file in [
                kimi.join("AGENTS.md"),
                kimi.join("config.toml"),
                omp.join("agents/codebase-memory.md"),
            ] {
                assert!(file.is_file(), "{file:?}");
            }
            let pass = uninstall(home, binary, false);
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            for config in &configs {
                assert!(
                    !std::fs::read_to_string(config).unwrap().contains(binary),
                    "{config:?}"
                );
            }
            assert!(!std::path::Path::new(home).join(".kimi-code").exists());
        },
    );
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn remaining_text_clients_edit_non_utf8_config_directories() {
    use std::path::PathBuf;
    isolated(
        &[
            ("VIBE_HOME", "{home}/vibe-\u{fffd}"),
            ("GROK_HOME", "{home}/grok-\u{fffd}"),
            ("HERMES_HOME", "{home}/hermes-\u{fffd}"),
            ("KIRO_HOME", "{home}/kiro-\u{fffd}"),
            ("QWEN_HOME", "{home}/qwen-\u{fffd}"),
            ("XDG_CONFIG_HOME", "{home}/xdg-\u{fffd}"),
        ],
        |home| {
            let config_paths = [
                ("VIBE_HOME", "config.toml"),
                ("GROK_HOME", "config.toml"),
                ("HERMES_HOME", "config.yaml"),
                ("KIRO_HOME", "settings/mcp.json"),
                ("QWEN_HOME", "settings.json"),
                ("XDG_CONFIG_HOME", "zed/settings.json"),
            ]
            .map(|(name, suffix)| {
                let path =
                    PathBuf::from(std::env::var_os(name).unwrap()).join(suffix);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                path
            });
            let binary = &format!("{home}/.local/bin/codebase-memory-mcp");
            let pass = install(home, binary, false, false);
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            for config in &config_paths {
                assert!(
                    std::fs::read_to_string(config).unwrap().contains(binary),
                    "{config:?}"
                );
            }
            let pass = uninstall(home, binary, false);
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            for config in &config_paths {
                assert!(
                    !std::fs::read_to_string(config).unwrap().contains(binary),
                    "{config:?}"
                );
            }
        },
    );
}

#[cfg(unix)]
#[test]
fn openclaw_uses_non_utf8_config_and_workspace_paths() {
    use std::path::PathBuf;
    isolated(
        &[
            ("OPENCLAW_CONFIG_PATH", "{home}/openclaw-\u{fffd}.json"),
            ("OPENCLAW_WORKSPACE_DIR", "{home}/workspace-\u{fffd}"),
        ],
        |home| {
            let config =
                PathBuf::from(std::env::var_os("OPENCLAW_CONFIG_PATH").unwrap());
            let workspace = PathBuf::from(
                std::env::var_os("OPENCLAW_WORKSPACE_DIR").unwrap(),
            );
            std::fs::write(&config, b"{}").unwrap();
            let binary = &format!("{home}/.local/bin/codebase-memory-mcp");
            let pass = install(home, binary, false, false);
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            assert!(std::fs::read_to_string(&config).unwrap().contains(binary));
            assert!(workspace.join("AGENTS.md").is_file());
            assert!(workspace.join("TOOLS.md").is_file());
            let pass = uninstall(home, binary, false);
            assert!(pass.ok, "{}{}", pass.out, pass.err);
            assert!(!std::fs::read_to_string(&config).unwrap().contains(binary));
        },
    );
}

#[cfg(unix)]
#[test]
fn legacy_claude_edits_non_utf8_config_directory_and_hooks() {
    use std::path::PathBuf;
    isolated(&[("CLAUDE_CONFIG_DIR", "{home}/claude-\u{fffd}")], |home| {
        let config_dir =
            PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap());
        std::fs::create_dir(&config_dir).unwrap();
        std::fs::write(config_dir.join("settings.json"), b"{}").unwrap();
        let binary = &format!("{home}/.local/bin/codebase-memory-mcp");
        let pass = install(home, binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(
            std::fs::read_to_string(config_dir.join(".claude.json"))
                .unwrap()
                .contains(binary)
        );
        assert!(
            std::fs::read_to_string(config_dir.join("settings.json"))
                .unwrap()
                .contains(binary)
        );
        assert!(config_dir.join("agents/codebase-memory.md").is_file());
        let pass = uninstall(home, binary, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(
            !std::fs::read_to_string(config_dir.join(".claude.json"))
                .unwrap()
                .contains(binary)
        );
        assert!(
            !std::fs::read_to_string(config_dir.join("settings.json"))
                .unwrap()
                .contains(binary)
        );
        assert!(!std::path::Path::new(home).join(".claude.json").exists());
    });
}

// The engine takes home as a path. A home that is not UTF-8 is served like
// any other, and the scratch home beside it is left alone.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_home_that_is_not_utf8_installs_and_uninstalls() {
    use std::os::unix::ffi::OsStrExt;
    isolated(&[], |scratch| {
        let home = std::path::Path::new(scratch)
            .join(std::ffi::OsStr::from_bytes(b"home-\xff"));
        std::fs::create_dir_all(home.join(".qoder")).unwrap();
        // A server of the user's own, so cleanup has a file to restore.
        const SEED: &str = "{\n  \"mcpServers\": {\n    \"keep\": \
                            {\"command\": \"x\"}\n  }\n}\n";
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        std::fs::write(home.join(".cursor/mcp.json"), SEED).unwrap();
        let fallback = format!("{scratch}/.cursor");
        write(&format!("{fallback}/mcp.json"), "{}\n");
        let before = tree(std::path::Path::new(&fallback));
        // Uninstall owns what names the binary under the process home.
        let binary = &format!("{scratch}/.local/bin/codebase-memory-mcp");
        assert!(crate::clients::detect_agents(&home).cursor);
        let cursor = home.join(".cursor/mcp.json");
        let qoder = home.join(".qoder/settings.json");
        let text = |path: &std::path::Path| {
            std::fs::read_to_string(path).unwrap_or_default()
        };

        let plan = plan_json(&home, binary).unwrap();
        assert!(plan.contains(r"/home-\u0000ff/.cursor/mcp.json"), "{plan}");

        let pass = install(&home, binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(text(&cursor).contains(binary));
        assert!(text(&qoder).contains(binary));
        assert!(!pass.out.contains("unresolved"), "{}", pass.out);
        let qoder_installed = std::fs::read(&qoder).unwrap();

        // Qoder's cleanup looks for the binary under the home it was
        // given. No file can hold that path, so nothing in Qoder's file is
        // its own: the file stays byte for byte and no error is recorded.
        // The reference C recorded errors here and exited 1.
        let pass = uninstall(&home, binary, false);
        assert_eq!(pass.errors, 0, "{}{}", pass.out, pass.err);
        assert_eq!(pass.err, "", "{}", pass.out);
        assert_eq!(std::fs::read(&qoder).unwrap(), qoder_installed);
        assert_eq!(text(&cursor), SEED);
        assert_eq!(tree(std::path::Path::new(&fallback)), before);
    });
}

// The same home with nothing of ours in it: every client's cleanup finds
// nothing, changes nothing and records no error.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_home_that_is_not_utf8_with_nothing_of_ours_uninstalls_clean() {
    use std::os::unix::ffi::OsStrExt;
    isolated(&[], |scratch| {
        let home = std::path::Path::new(scratch)
            .join(std::ffi::OsStr::from_bytes(b"home-\xff"));
        for (file, text) in [
            (".claude/settings.json", "{}\n"),
            (
                ".claude/hooks/cbm-code-discovery-gate",
                "#!/bin/sh\n# mine\n",
            ),
            (".codex/config.toml", "model = \"x\"\n"),
            (".qoder/settings.json", "{}\n"),
        ] {
            let path = home.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let before = tree(&home);
        // What `mori uninstall` passes for a binary under such a home.
        let binary = crate::install::engine::UNOWNED_BINARY;

        let pass = uninstall(&home, binary, false);
        assert_eq!(pass.errors, 0, "{}{}", pass.out, pass.err);
        assert_eq!(pass.err, "", "{}", pass.out);
        assert_eq!(tree(&home), before);
    });
}

// A step's line is taken before the profile steps that follow it, so a
// profile that cannot be removed does not turn "removed" into "could not
// remove" for the config that was cleaned.
#[cfg(unix)]
#[test]
fn a_profile_that_cannot_be_removed_leaves_the_config_line_true() {
    isolated(&[], |home| {
        std::fs::create_dir_all(format!("{home}/.gemini")).unwrap();
        let binary = &format!("{home}/.local/bin/codebase-memory-mcp");
        let pass = install(home, binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        // The editors do not follow a link, so this profile stays.
        let agents = std::path::PathBuf::from(format!("{home}/.gemini/agents"));
        let profile = std::fs::read_dir(&agents)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .min()
            .unwrap();
        let target = format!("{home}/profile.md");
        std::fs::rename(&profile, &target).unwrap();
        std::os::unix::fs::symlink(&target, &profile).unwrap();

        let pass = uninstall(home, binary, false);
        assert_eq!(pass.errors, 1, "{}{}", pass.out, pass.err);
        assert!(pass.err.contains("op=agent_uninstall"), "{}", pass.err);
        assert!(
            pass.out.contains(
                "Gemini CLI: removed MCP config + hooks + instructions\n"
            ),
            "{}",
            pass.out
        );
    });
}

// VS Code's directory comes from XDG_CONFIG_HOME as bytes, and the default
// under ~/.config is left alone.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn an_xdg_config_home_that_is_not_utf8_holds_the_vscode_config() {
    isolated(&[("XDG_CONFIG_HOME", "{home}/xdg-\u{fffd}")], |home| {
        let xdg = std::path::PathBuf::from(
            std::env::var_os("XDG_CONFIG_HOME").unwrap(),
        );
        assert!(xdg.as_os_str().as_encoded_bytes().contains(&0xff));
        let user = xdg.join("Code/User");
        std::fs::create_dir_all(&user).unwrap();
        let fallback = format!("{home}/.config/Code/User");
        write(&format!("{fallback}/mcp.json"), "{}\n");
        let before = tree(std::path::Path::new(&fallback));
        let binary = &format!("{home}/.local/bin/codebase-memory-mcp");
        let config = user.join("mcp.json");

        let pass = install(home, binary, false, false);
        assert!(pass.ok, "{}{}", pass.out, pass.err);
        assert!(std::fs::read_to_string(&config).unwrap().contains(binary));
        assert_eq!(tree(std::path::Path::new(&fallback)), before);

        let pass = uninstall(home, binary, false);
        assert_eq!(pass.errors, 0, "{}{}", pass.out, pass.err);
        assert!(!std::fs::read_to_string(&config).unwrap().contains(binary));
        assert_eq!(tree(std::path::Path::new(&fallback)), before);
    });
}
