use super::*;
use crate::clients::path_search::with_test_env;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "mori-agent-detection-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn home(&self) -> &str {
        self.0.to_str().unwrap()
    }
    fn directory(&self, name: &str) {
        fs::create_dir_all(self.0.join(name)).unwrap();
    }
    fn file(&self, name: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{}\n").unwrap();
    }
    fn scan(&self) -> DetectedAgents {
        with_test_env(&[], || detect_agents(self.home()))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_detect_agents_finds_claude() {
    let fixture = Fixture::new();
    fixture.file(".claude/settings.json");
    assert!(fixture.scan().claude_code);
}

#[test]
fn cli_detect_agents_finds_claude_via_env() {
    let fixture = Fixture::new();
    fixture.file("custom/settings.json");
    let custom = fixture.0.join("custom");
    with_test_env(&[(c"CLAUDE_CONFIG_DIR", custom.to_str().unwrap())], || {
        assert!(detect_agents(fixture.home()).claude_code);
    });
}

#[test]
fn cli_detect_claude_empty_dir_not_detected_issue1180() {
    let fixture = Fixture::new();
    fixture.directory(".claude");
    assert!(!fixture.scan().claude_code);
}

#[test]
fn cli_detect_claude_empty_config_dir_env_not_detected_issue1180() {
    let fixture = Fixture::new();
    fixture.directory("custom");
    let custom = fixture.0.join("custom");
    with_test_env(&[(c"CLAUDE_CONFIG_DIR", custom.to_str().unwrap())], || {
        assert!(!detect_agents(fixture.home()).claude_code);
    });
}

#[test]
fn cli_detect_claude_real_install_detected_issue1180() {
    let fixture = Fixture::new();
    fixture.file(".claude.json");
    assert!(fixture.scan().claude_code);
}

#[test]
fn cli_detect_opencode_desktop_storage_issue1180() {
    let fixture = Fixture::new();
    fixture.directory(".local/share/opencode");
    assert!(fixture.scan().opencode);
}

#[test]
fn cli_detect_hermes_desktop_home_issue1180() {
    let fixture = Fixture::new();
    with_test_env(&[], || {
        assert_eq!(
            hermes_home_dir_for(fixture.home(), true).unwrap(),
            format!("{}/AppData/Local/hermes", fixture.home())
        );
        fixture.directory(".hermes");
        assert_eq!(
            hermes_home_dir_for(fixture.home(), true).unwrap(),
            format!("{}/.hermes", fixture.home())
        );
        fixture.directory("AppData/Local/hermes");
        assert_eq!(
            hermes_home_dir_for(fixture.home(), true).unwrap(),
            format!("{}/AppData/Local/hermes", fixture.home())
        );
        assert!(detect_agents(fixture.home()).hermes);
    });
}

#[test]
fn cli_detect_agents_finds_codex() {
    let fixture = Fixture::new();
    fixture.directory(".codex");
    assert!(fixture.scan().codex);
}

#[test]
fn cli_detect_agents_finds_grok() {
    let fixture = Fixture::new();
    assert!(!fixture.scan().grok);
    fixture.directory(".grok");
    assert!(fixture.scan().grok);
}

#[test]
fn cli_detect_agents_finds_cursor_issue222() {
    let fixture = Fixture::new();
    fixture.directory(".cursor");
    assert!(fixture.scan().cursor);
}

#[test]
fn cli_detect_agents_finds_gemini() {
    let fixture = Fixture::new();
    fixture.file(".gemini/settings.json");
    assert!(fixture.scan().gemini);
}

#[test]
fn cli_detect_agents_finds_zed() {
    let fixture = Fixture::new();
    let config = if cfg!(target_os = "macos") {
        "Library/Application Support/Zed"
    } else if cfg!(windows) {
        "AppData/Roaming/Zed"
    } else {
        ".config/zed"
    };
    fixture.directory(config);
    assert!(fixture.scan().zed);
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn cli_detect_agents_finds_zed_via_xdg_config_home() {
    let fixture = Fixture::new();
    fixture.directory("xdg/zed");
    let xdg = fixture.0.join("xdg");
    with_test_env(&[(c"XDG_CONFIG_HOME", xdg.to_str().unwrap())], || {
        assert!(detect_agents(fixture.home()).zed);
    });
}

// C: cli_antigravity_does_not_imply_gemini
#[test]
fn cli_detect_agents_finds_antigravity() {
    let fixture = Fixture::new();
    fixture.directory(".gemini/antigravity-cli");
    let agents = fixture.scan();
    assert!(agents.antigravity && !agents.gemini);
}

#[test]
fn cli_detect_agents_finds_kilocode() {
    let fixture = Fixture::new();
    let root = if cfg!(target_os = "macos") {
        "Library/Application Support/Code/User"
    } else if cfg!(windows) {
        "AppData/Roaming/Code/User"
    } else {
        ".config/Code/User"
    };
    fixture.directory(&format!("{root}/globalStorage/kilocode.kilo-code"));
    assert!(fixture.scan().kilocode);
}

#[test]
fn cli_detect_agents_finds_modern_kilo() {
    let fixture = Fixture::new();
    fixture.directory(".config/kilo");
    assert!(fixture.scan().kilocode);
}

#[test]
fn cli_detect_agents_finds_kiro() {
    let fixture = Fixture::new();
    fixture.directory(".kiro");
    assert!(fixture.scan().kiro);
}

#[cfg(unix)]
#[test]
fn cli_detect_agents_finds_official_kiro_cli_executable() {
    let fixture = Fixture::new();
    fixture.file("kiro-cli");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        fixture.0.join("kiro-cli"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    with_test_env(&[(c"PATH", fixture.home())], || {
        assert!(detect_agents(fixture.home()).kiro);
    });
}

#[test]
fn cli_detect_agents_finds_junie_issue651() {
    let fixture = Fixture::new();
    fixture.directory(".junie");
    assert!(fixture.scan().junie);
}

#[test]
fn cli_detect_agents_none_found() {
    let fixture = Fixture::new();
    assert_eq!(fixture.scan(), DetectedAgents::default());
}

#[test]
fn cli_opencode_config_dir_detects_without_retargeting_global_json() {
    let fixture = Fixture::new();
    fixture.directory("alternate");
    let alternate = fixture.0.join("alternate");
    with_test_env(
        &[(c"OPENCODE_CONFIG_DIR", alternate.to_str().unwrap())],
        || {
            assert!(detect_agents(fixture.home()).opencode);
            assert_eq!(
                opencode_config_path(fixture.home()).unwrap(),
                format!("{}/.config/opencode/opencode.json", fixture.home())
            );
        },
    );
}

#[test]
fn cli_hermes_home_windows_localappdata_issue1180() {
    let fixture = Fixture::new();
    let home = fixture.home();
    let native = format!("{home}/AppData/Local/hermes");
    let legacy = format!("{home}/.hermes");
    with_test_env(&[], || {
        assert_eq!(hermes_home_dir_for(home, true).unwrap(), native);
        assert_eq!(hermes_home_dir_for(home, false).unwrap(), legacy);
        fixture.directory(".hermes");
        assert_eq!(hermes_home_dir_for(home, true).unwrap(), legacy);
        fixture.directory("AppData/Local/hermes");
        assert_eq!(hermes_home_dir_for(home, true).unwrap(), native);
        assert_eq!(hermes_home_dir_for(home, false).unwrap(), legacy);
    });
}

#[test]
fn cli_cline_data_dir_only_redirects_data_state() {
    let fixture = Fixture::new();
    fixture.directory(".cline");
    fixture.directory("custom-cline-data");
    let home = fixture.home();
    let data = format!("{home}/custom-cline-data");
    with_test_env(&[(c"CLINE_DATA_DIR", &data)], || {
        assert_eq!(
            cline_root_dir(home),
            std::path::PathBuf::from(format!("{home}/.cline"))
        );
        assert_eq!(cline_data_dir(home).unwrap(), data);
        assert!(detect_agents(home).cline);
    });
}

#[test]
fn cli_kiro_and_hermes_homes_are_honored() {
    let fixture = Fixture::new();
    fixture.directory("custom-kiro");
    fixture.directory("custom-hermes");
    let home = fixture.home();
    let kiro = format!("{home}/custom-kiro");
    let hermes = format!("{home}/custom-hermes");
    with_test_env(&[(c"KIRO_HOME", &kiro), (c"HERMES_HOME", &hermes)], || {
        assert_eq!(kiro_home_dir(home).unwrap(), kiro);
        assert_eq!(hermes_home_dir(home).unwrap(), hermes);
        let agents = detect_agents(home);
        assert!(agents.kiro && agents.hermes);
    });
}

#[test]
fn cli_relative_kiro_and_hermes_homes_never_target_root() {
    let fixture = Fixture::new();
    let home = fixture.home();
    with_test_env(
        &[
            (c"KIRO_HOME", "relative-kiro"),
            (c"HERMES_HOME", "relative-hermes"),
        ],
        || {
            assert_eq!(kiro_home_dir(home).unwrap(), format!("{home}/.kiro"));
            let suffix = if cfg!(windows) {
                "AppData/Local/hermes"
            } else {
                ".hermes"
            };
            assert_eq!(
                hermes_home_dir(home).unwrap(),
                format!("{home}/{suffix}")
            );
        },
    );
}

#[test]
fn cli_openclaw_profile_uses_profile_state_and_default_workspace() {
    let fixture = Fixture::new();
    fixture.file(".openclaw-work/openclaw.json");
    let home = fixture.home();
    with_test_env(&[(c"OPENCLAW_PROFILE", "work")], || {
        let config = openclaw_config_path(home).unwrap();
        assert_eq!(config, format!("{home}/.openclaw-work/openclaw.json"));
        assert!(detect_agents(home).openclaw);
        assert_eq!(
            openclaw_workspace_path(home, &config).unwrap(),
            format!("{home}/.openclaw/workspace-work")
        );
    });
}

#[test]
fn cli_openclaw_resolves_active_json5_workspace() {
    let fixture = Fixture::new();
    fixture.file(".openclaw/openclaw.json");
    let home = fixture.home();
    let config = fixture.0.join(".openclaw/openclaw.json");
    fs::write(
        &config,
        "{agents: {defaults: {workspace: '~/active-workspace',},},}\n",
    )
    .unwrap();
    with_test_env(&[], || {
        assert_eq!(
            openclaw_workspace_path(home, config.to_str().unwrap()).unwrap(),
            format!("{home}/active-workspace")
        );
    });
    fs::write(&config, "{\"$include\":\"other.json\"}\n").unwrap();
    with_test_env(&[], || {
        assert_eq!(
            openclaw_workspace_path(home, config.to_str().unwrap()),
            None
        );
    });
}

#[test]
fn cli_codex_respects_codex_home() {
    let fixture = Fixture::new();
    fixture.directory("custom-codex");
    let home = fixture.home();
    let codex = format!("{home}/custom-codex");
    with_test_env(&[(c"CODEX_HOME", &codex)], || {
        assert_eq!(codex_config_dir(home).unwrap(), codex);
        assert!(detect_agents(home).codex);
    });
}

#[test]
fn cli_grok_respects_grok_home() {
    let fixture = Fixture::new();
    fixture.directory("custom-grok");
    let home = fixture.home();
    let grok = format!("{home}/custom-grok");
    with_test_env(&[(c"GROK_HOME", &grok)], || {
        assert_eq!(grok_config_dir(home).unwrap(), grok);
        assert!(detect_agents(home).grok);
    });
}

/// The C used a variable's bytes as they were, so a Unix directory whose name
/// is not UTF-8 resolves and is detected; the `String` API cannot name it.
/// APFS refuses to create such a name, so macOS cannot stage the fixture.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn cli_non_utf8_env_directories_resolve_byte_for_byte() {
    use crate::clients::path_search::with_test_env_bytes;
    use std::os::unix::ffi::OsStrExt;

    use std::path::Path;

    let fixture = Fixture::new();
    let home = fixture.home();
    let codex = [home.as_bytes(), b"/cod\xe9x"].concat();
    let claude = [home.as_bytes(), b"/cl\xffaude"].concat();
    for dir in [&codex, &claude] {
        fs::create_dir(std::ffi::OsStr::from_bytes(dir)).unwrap();
    }
    fs::write(
        std::ffi::OsStr::from_bytes(&[&claude[..], b"/settings.json"].concat()),
        "{}",
    )
    .unwrap();
    with_test_env_bytes(
        &[
            (c"CODEX_HOME", &codex),
            (c"CLAUDE_CONFIG_DIR", &claude),
            (c"PATH", b"/nonexistent"),
        ],
        || {
            assert_eq!(raw::codex_config_dir(home.as_bytes()), codex);
            assert_eq!(raw::claude_config_dir(home.as_bytes()), claude);
            assert_eq!(raw::claude_user_root(home.as_bytes()), claude);
            let agents = detect_agents(home);
            assert!(agents.codex && agents.claude_code);
            assert_eq!(
                codex_user_path(Path::new(home))
                    .unwrap()
                    .as_os_str()
                    .as_bytes(),
                codex
            );
            assert_eq!(
                claude_config_path(Path::new(home))
                    .unwrap()
                    .as_os_str()
                    .as_bytes(),
                claude
            );
        },
    );
}

/// The engine edits OpenClaw's config path and workspace only, so a state
/// directory or home it cannot name does not take a valid pair away.
#[cfg(unix)]
#[test]
fn cli_openclaw_stays_addressable_when_only_unused_paths_are_not_utf8() {
    use crate::clients::path_search::with_test_env_bytes;

    let fixture = Fixture::new();
    let home = fixture.home();
    fixture.directory("oc/ws");
    let config = format!("{home}/oc/openclaw.json");
    fs::write(&config, "{}").unwrap();
    let workspace = format!("{home}/oc/ws");
    let bad = [home.as_bytes(), b"/st\xe9"].concat();
    let valid = [
        (c"OPENCLAW_CONFIG_PATH", config.as_bytes()),
        (c"OPENCLAW_WORKSPACE_DIR", workspace.as_bytes()),
        (c"PATH", &b"/nonexistent"[..]),
    ];
    for name in [c"OPENCLAW_STATE_DIR", c"OPENCLAW_HOME"] {
        let mut envs = valid.to_vec();
        envs.push((name, &bad));
        with_test_env_bytes(&envs, || {
            let agents = detect_agents(home);
            assert!(agents.openclaw, "{name:?}");
            assert_eq!(
                openclaw_config_file(home).unwrap(),
                std::path::Path::new(&config)
            );
        });
    }
    with_test_env_bytes(
        &[(c"OPENCLAW_CONFIG_PATH", &bad), (c"PATH", b"/nonexistent")],
        || {
            use std::os::unix::ffi::OsStrExt;
            assert_eq!(
                openclaw_config_file(home).unwrap().as_os_str().as_bytes(),
                bad
            );
        },
    );
}

#[cfg(windows)]
#[test]
fn cli_detect_agents_finds_zed_in_roaming_appdata() {
    let fixture = Fixture::new();
    fixture.directory("AppData/Roaming/Zed");
    assert!(fixture.scan().zed);
}

#[cfg(windows)]
#[test]
fn cli_detect_agents_handles_non_ascii_windows_profile() {
    let fixture = Fixture::new();
    let home = fixture.0.join("cbm-用户-profile");
    fs::create_dir_all(home.join(".cursor")).unwrap();
    with_test_env(&[], || {
        assert!(detect_agents(home.to_str().unwrap()).cursor)
    });
}

#[test]
fn cli_detect_client_non_install_control_issue1167_1180() {
    let fixture = Fixture::new();
    fixture.directory(".local/share/opencode-other");
    fixture.directory(".claude-other");
    fixture.file("claude.json");
    fixture.directory("AppData/Local/hermes-other");
    let clients = fixture.scan();
    assert!(!clients.claude_code && !clients.opencode && !clients.hermes);
}

#[cfg(unix)]
#[test]
fn openclaw_workspace_lookup_reads_raw_config_bytes() {
    use crate::clients::path_search::with_test_env_bytes;
    use std::os::unix::ffi::OsStrExt;

    let fixture = Fixture::new();
    let home = fixture.home();
    let config = fixture.0.join("openclaw.json");
    fs::write(&config, b"{// comment \xff\n agents: {defaults: {workspace: '~/workspace-\xff'}}}").unwrap();
    with_test_env_bytes(&[], || {
        let workspace = openclaw_workspace_dir(home, &config).unwrap();
        assert_eq!(
            workspace.as_os_str().as_bytes(),
            [home.as_bytes(), b"/workspace-\xff"].concat()
        );
    });
    // Configuration mutation still requires a valid UTF-8 JSON document.
    assert_eq!(
        crate::client_config::install_openclaw_mcp_path("/bin/mori", &config),
        crate::clients::AgentEdit::Error
    );
}

// Detection reads the home as bytes. The directory beside it, which a
// lossy name could reach, holds no client.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn detect_agents_reads_a_home_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let fixture = Fixture::new();
    let home = fixture.0.join(std::ffi::OsStr::from_bytes(b"home-\xff"));
    fs::create_dir_all(home.join(".cursor")).unwrap();
    assert!(with_test_env(&[], || detect_agents(&home)).cursor);
    assert!(!fixture.scan().cursor);
}
