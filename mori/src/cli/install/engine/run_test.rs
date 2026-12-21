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

#[cfg(unix)]
const NOT_UTF8: &str = "reason=path_not_utf8";

// The Copilot durable context also runs for VS Code. With no Copilot
// directory it has to stop: a path built from "" would be `/hooks/...`,
// `/skills` and `/agents/...` under the file system root.
#[cfg(unix)]
#[test]
fn vscode_with_an_unaddressable_copilot_home_stays_out_of_the_root() {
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
            !receipt["agents_detected"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("copilot-cli"))
        );
        for path in root_paths {
            assert!(!plan.contains(&format!("\"{path}")), "{plan}");
        }
        let before = tree(std::path::Path::new(home));

        let dry = install(home, binary, false, true);
        assert!(dry.err.contains(NOT_UTF8), "{}", dry.err);
        assert_eq!(tree(std::path::Path::new(home)), before);

        let pass = install(home, binary, false, false);
        assert!(!pass.ok);
        assert_eq!(pass.errors, 1, "{}", pass.err);
        assert_eq!(
            pass.err,
            "error: agent_config agent=Copilot op=resolve_path path= \
             reason=path_not_utf8\n"
        );
        for path in root_paths {
            assert!(!pass.out.contains(&format!(" {path}/")), "{}", pass.out);
        }
        assert_eq!(in_root(), root_before);
        // The other detected agents are still served.
        assert!(read(&format!("{vscode}/mcp.json")).contains(binary));
        assert!(read(&format!("{home}/.cursor/mcp.json")).contains(binary));

        let pass = uninstall(home, binary, false);
        assert_eq!(pass.errors, 1, "{}", pass.err);
        assert!(
            pass.err.contains("agent=Copilot op=resolve_path")
                && pass.err.contains(NOT_UTF8),
            "{}",
            pass.err
        );
        for path in root_paths {
            assert!(!pass.out.contains(&format!(" {path}/")), "{}", pass.out);
        }
        assert_eq!(in_root(), root_before);
        assert!(!read(&format!("{vscode}/mcp.json")).contains(binary));
        assert!(!read(&format!("{home}/.cursor/mcp.json")).contains(binary));
    });
}

// Codex CLI is skipped before any block runs: it is not listed as detected,
// it is reported once, and the fallback `~/.codex` is left alone.
#[cfg(unix)]
#[test]
fn an_unaddressable_codex_home_is_skipped_and_reported() {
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
        let untouched = || {
            tree(std::path::Path::new(&fallback)) == before
                && std::fs::read_dir(&codex).unwrap().count() == 0
        };
        let error = "error: agent_config agent=Codex CLI op=resolve_path \
                     path= reason=path_not_utf8\n";

        let plan = plan_json(home, binary).unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&plan).unwrap();
        assert!(
            !receipt["agents_detected"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("codex"))
        );
        let pass = install(home, binary, false, false);
        assert!(!pass.ok);
        assert_eq!(pass.err, error);
        assert!(
            pass.out.starts_with("Detected agents: Cursor\n"),
            "{}",
            pass.out
        );
        assert!(read(&format!("{home}/.cursor/mcp.json")).contains(binary));
        assert!(untouched());

        let pass = uninstall(home, binary, false);
        assert_eq!(pass.errors, 1);
        assert_eq!(pass.err, error);
        assert!(!read(&format!("{home}/.cursor/mcp.json")).contains(binary));
        assert!(untouched());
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
