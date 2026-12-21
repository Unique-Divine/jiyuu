use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::{args, engine, mori_mcp, self_path};
use crate::clients;
use crate::config_text_edit::{marked_bytes, shown};

const INSTALL_USAGE: &str = concat!(
    "usage: mori install [--dry-run]\n\n",
    "Registers this binary as the mori-graph MCP server for Claude Code (~/.claude.json)\n",
    "and Codex (~/.codex/config.toml) when they are present. It downloads\n",
    "nothing and writes no agent skills, hooks, or agent profiles.\n",
    "The registration uses this binary's absolute path. To migrate a\n",
    "manual registration, edit its command in the client config. The default\n",
    "mise shim path is ~/.local/share/mise/shims/mori. It stays the same\n",
    "across Mori upgrades. Restore the previous codebase-memory-mcp path\n",
    "if you roll back across the executable rename.\n\n",
    "In Claude Code, also update the hook-augment command and its graph\n",
    "PostToolUse matcher to Read|mcp__.*(mori-graph|codebase-memory-mcp)__.*\n",
);

pub(super) trait Registration {
    fn home(&self) -> Option<PathBuf>;
    fn self_path(&self, home: &Path) -> Option<String>;
    fn follow_begin(&mut self, home: &Path);
    fn follow_clear(&mut self);
    fn claude_config(&self, home: &Path) -> Option<PathBuf>;
    fn codex_config(&self, home: &Path) -> Option<PathBuf>;
    fn register(&mut self, client: Client, config: &Path, binary: &str) -> bool;
}

#[derive(Clone, Copy)]
pub(super) enum Client {
    Claude,
    Codex,
}

pub(super) fn install(
    args: &[&[u8]],
    backend: &mut impl Registration,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    let dry_run = match args::install(args) {
        args::Install::Help => {
            out.write_all(INSTALL_USAGE.as_bytes())?;
            return Ok(0);
        }
        args::Install::Unknown(arg) => {
            err.write_all(b"error: unknown install option: ")?;
            err.write_all(arg)?;
            err.write_all(b"\n\n")?;
            err.write_all(INSTALL_USAGE.as_bytes())?;
            return Ok(1);
        }
        args::Install::Run { dry_run } => dry_run,
    };
    let Some(home) = backend.home() else {
        writeln!(err, "error: HOME not set (use USERPROFILE on Windows)")?;
        return Ok(1);
    };
    let Some(binary) = backend.self_path(&home).filter(|path| !path.is_empty())
    else {
        err.write_all(
            concat!(
                "error: cannot determine this binary's path; register the ",
                "server by hand:\n  claude mcp add --scope user mori-graph",
                " -- <path to mori>\n"
            )
            .as_bytes(),
        )?;
        return Ok(1);
    };
    // The path prints byte for byte, as the C `printf` wrote it.
    out.write_all(&marked_bytes(&format!(
        "Registering {binary} as the mori-graph MCP server.\n\n"
    )))?;
    backend.follow_begin(&home);
    let result = register_clients(backend, &home, &binary, dry_run, out, err);
    backend.follow_clear();
    let (any, ok) = result?;
    if !any {
        out.write_all(&marked_bytes(&format!(
            concat!(
                "No Claude Code or Codex setup found. Register the server by hand:\n",
                "  claude mcp add --scope user mori-graph -- {}\n",
                "  codex mcp add mori-graph -- {}\n"
            ),
            binary, binary
        )))?;
    }
    out.write_all(concat!(
        "\nAgent skills and hooks are not installed. Use the mori-graph agent skill from\n",
        "Jiyuu's ai-skills, and `mori update` for upgrade steps.\n"
    ).as_bytes())?;
    if dry_run {
        writeln!(out, "\n(dry-run — no files were modified)")?;
    }
    Ok(i32::from(!ok))
}

fn register_clients(
    backend: &mut impl Registration,
    home: &Path,
    binary: &str,
    dry_run: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<(bool, bool)> {
    let mut any = false;
    let mut ok = true;
    // Neither JSON nor TOML can hold a path that is not UTF-8, and the C
    // editors refused one. Its text carries a mark the JSON editor would
    // write, so registration stops here, in a dry run too.
    let holdable = !binary.contains('\0');
    for (client, label) in
        [(Client::Claude, "Claude Code"), (Client::Codex, "Codex")]
    {
        let config = match client {
            Client::Claude => backend.claude_config(home),
            Client::Codex => backend.codex_config(home),
        };
        let Some(config) = config else { continue };
        any = true;
        let display = config.display();
        if holdable && dry_run {
            writeln!(out, "  {label}: would register mori-graph in {display}")?;
        } else if holdable && backend.register(client, &config, binary) {
            writeln!(out, "  {label}: registered mori-graph in {display}")?;
        } else {
            ok = false;
            writeln!(
                err,
                "error: {label}: could not register mori-graph in {display}"
            )?;
            err.write_all(concat!(
                "If mori-graph is already configured, edit its command in that file and\n",
                "keep its arguments and environment. Use the installed Mori shim\n",
                "(default: ~/.local/share/mise/shims/mori, with ~ expanded) or\n",
                "the absolute path from `mise which mori`. Restart the client.\n"
            ).as_bytes())?;
        }
    }
    Ok((any, ok))
}

/// The manual upgrade steps, for a binary `mori update` cannot upgrade.
pub(super) fn update_fallback(err: &mut impl Write) -> io::Result<i32> {
    err.write_all(concat!(
        "mise does not manage this Mori binary, so `mori update` cannot upgrade it.\n\n",
        "Mori installs and upgrades through mise and the mori/v* releases of\n",
        "Unique-Divine/jiyuu. Bump the version in ~/.config/mise/config.toml:\n\n",
        "  \"github:Unique-Divine/jiyuu\" = { version = \"<x.y.z>\", version_prefix = \"mori/v\" }\n\n",
        "then run:\n\n",
        "  mise install\n",
        "  mori daemon stop   # the daemon restarts on the new binary\n\n",
        "If an MCP client points to a versioned binary, update its command path\n",
        "and restart the client.\n\n",
        "Releases: https://github.com/Unique-Divine/jiyuu/releases?q=mori%2Fv\n"
    ).as_bytes())?;
    Ok(1)
}

/// The clients and files of the machine `mori install` runs on.
pub(super) struct System;

impl Registration for System {
    fn home(&self) -> Option<PathBuf> {
        engine::home_path()
    }

    fn self_path(&self, home: &Path) -> Option<String> {
        #[cfg(feature = "native-engine-abi")]
        if let Some(path) = super::ffi::SELF_PATH_OVERRIDE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Some(path);
        }
        let (path, exact) = self_path::detect(home);
        exact.then(|| shown(&path).to_string())
    }

    fn follow_begin(&mut self, home: &Path) {
        engine::config_follow_begin(home);
    }

    fn follow_clear(&mut self) {
        clients::config_edit_path_follow_clear();
    }

    fn claude_config(&self, home: &Path) -> Option<PathBuf> {
        let root = clients::claude_user_path(home)?;
        if !clients::claude_user_detected(home) {
            return None;
        }
        let mut path = root.into_os_string();
        path.push("/.claude.json");
        Some(path.into())
    }

    fn codex_config(&self, home: &Path) -> Option<PathBuf> {
        let dir = clients::codex_user_path(home)?;
        if !clients::codex_user_detected(home) {
            return None;
        }
        let mut path = dir.into_os_string();
        path.push("/config.toml");
        Some(path.into())
    }

    fn register(&mut self, client: Client, config: &Path, binary: &str) -> bool {
        engine::prepare_config_parent_os(config.as_os_str())
            && match client {
                Client::Claude => mori_mcp::install_claude(binary, config),
                Client::Codex => mori_mcp::install_codex(binary, config),
            } == clients::AgentEdit::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Backend {
        writes: Vec<String>,
        follow: bool,
        binary: Option<String>,
    }

    impl Registration for Backend {
        fn home(&self) -> Option<PathBuf> {
            Some("/home/test".into())
        }
        fn self_path(&self, _: &Path) -> Option<String> {
            Some(self.binary.clone().unwrap_or("/bin/mori".into()))
        }
        fn follow_begin(&mut self, _: &Path) {
            self.follow = true;
        }
        fn follow_clear(&mut self) {
            self.follow = false;
        }
        fn claude_config(&self, home: &Path) -> Option<PathBuf> {
            Some(home.join(".claude.json"))
        }
        fn codex_config(&self, home: &Path) -> Option<PathBuf> {
            Some(home.join(".codex/config.toml"))
        }
        fn register(&mut self, client: Client, config: &Path, _: &str) -> bool {
            assert!(self.follow);
            self.writes.push(config.to_string_lossy().into_owned());
            matches!(client, Client::Codex)
        }
    }

    #[test]
    fn dry_run_does_not_write() {
        let mut backend = Backend::default();
        let mut out = Vec::new();
        assert_eq!(
            install(&[b"--dry-run"], &mut backend, &mut out, &mut Vec::new())
                .unwrap(),
            0
        );
        assert!(backend.writes.is_empty());
        assert!(!backend.follow);
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains("Codex: would register")
        );
    }

    #[test]
    fn failed_registration_still_attempts_both_clients() {
        let mut backend = Backend::default();
        let mut err = Vec::new();
        assert_eq!(
            install(&[], &mut backend, &mut Vec::new(), &mut err).unwrap(),
            1
        );
        let home = std::path::Path::new("/home/test");
        assert_eq!(
            backend.writes,
            [".claude.json", ".codex/config.toml"]
                .map(|leaf| home.join(leaf).to_string_lossy().into_owned())
        );
        assert!(!backend.follow);
        assert!(
            String::from_utf8(err)
                .unwrap()
                .contains("error: Claude Code: could not register")
        );
    }

    // C printed the path with `%s` and its editors refused it, since
    // neither JSON nor TOML can hold a path that is not UTF-8.
    #[cfg(unix)]
    #[test]
    fn a_binary_path_that_is_not_utf8_prints_as_bytes_and_is_not_registered() {
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/opt/\xff/mori"));
        let mut backend = Backend {
            binary: Some(shown(path).to_string()),
            ..Backend::default()
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(install(&[], &mut backend, &mut out, &mut err).unwrap(), 1);
        assert!(backend.writes.is_empty());
        assert!(out.starts_with(
            b"Registering /opt/\xff/mori as the mori-graph MCP server.\n\n"
        ));
        let err = String::from_utf8(err).unwrap();
        assert!(err.contains("error: Claude Code: could not register"));
        assert!(err.contains("error: Codex: could not register"));

        // A dry run says the same: it must not promise a registration the
        // real run refuses.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let dry = install(&[b"--dry-run"], &mut backend, &mut out, &mut err);
        assert_eq!(dry.unwrap(), 1);
        assert!(backend.writes.is_empty());
        let out = String::from_utf8_lossy(&out);
        assert!(!out.contains("would register"), "{out}");
        let err = String::from_utf8(err).unwrap();
        assert!(err.contains("error: Claude Code: could not register"));
        assert!(err.contains("error: Codex: could not register"));
    }

    #[test]
    fn update_reports_mise_and_fails() {
        let mut err = Vec::new();
        assert_eq!(update_fallback(&mut err).unwrap(), 1);
        let err = String::from_utf8(err).unwrap();
        assert!(
            err.starts_with("mise does not manage this Mori binary"),
            "{err}"
        );
        assert!(err.contains("mise install\n"));
    }
}
