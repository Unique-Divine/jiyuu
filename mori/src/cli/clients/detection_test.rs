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
            hermes_home_dir_for(fixture.home(), true),
            format!("{}/AppData/Local/hermes", fixture.home())
        );
        fixture.directory(".hermes");
        assert_eq!(
            hermes_home_dir_for(fixture.home(), true),
            format!("{}/.hermes", fixture.home())
        );
        fixture.directory("AppData/Local/hermes");
        assert_eq!(
            hermes_home_dir_for(fixture.home(), true),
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
                opencode_config_path(fixture.home()),
                format!("{}/.config/opencode/opencode.json", fixture.home())
            );
        },
    );
}
