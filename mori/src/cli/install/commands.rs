use std::io::{self, Write};

use super::{args, engine, mori_mcp, self_path};
use crate::clients;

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
    fn home(&self) -> Option<String>;
    fn self_path(&self, home: &str) -> Option<String>;
    fn follow_begin(&mut self, home: &str);
    fn follow_clear(&mut self);
    fn claude_config(&self, home: &str) -> Option<String>;
    fn codex_config(&self, home: &str) -> Option<String>;
    fn register(&mut self, client: Client, config: &str, binary: &str) -> bool;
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
    writeln!(out, "Registering {binary} as the mori-graph MCP server.\n")?;
    backend.follow_begin(&home);
    let result = register_clients(backend, &home, &binary, dry_run, out, err);
    backend.follow_clear();
    let (any, ok) = result?;
    if !any {
        writeln!(
            out,
            concat!(
                "No Claude Code or Codex setup found. Register the server by hand:\n",
                "  claude mcp add --scope user mori-graph -- {}\n",
                "  codex mcp add mori-graph -- {}"
            ),
            binary, binary
        )?;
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
    home: &str,
    binary: &str,
    dry_run: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<(bool, bool)> {
    let mut any = false;
    let mut ok = true;
    for (client, label) in
        [(Client::Claude, "Claude Code"), (Client::Codex, "Codex")]
    {
        let config = match client {
            Client::Claude => backend.claude_config(home),
            Client::Codex => backend.codex_config(home),
        };
        let Some(config) = config else { continue };
        any = true;
        if dry_run {
            writeln!(out, "  {label}: would register mori-graph in {config}")?;
        } else if backend.register(client, &config, binary) {
            writeln!(out, "  {label}: registered mori-graph in {config}")?;
        } else {
            ok = false;
            writeln!(
                err,
                "error: {label}: could not register mori-graph in {config}"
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
    fn home(&self) -> Option<String> {
        engine::home_dir()
    }

    fn self_path(&self, home: &str) -> Option<String> {
        #[cfg(feature = "native-engine-abi")]
        if let Some(path) = super::ffi::SELF_PATH_OVERRIDE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Some(path);
        }
        let (path, exact) = self_path::detect(home);
        exact.then_some(path)
    }

    fn follow_begin(&mut self, home: &str) {
        engine::config_follow_begin(home);
    }

    fn follow_clear(&mut self) {
        clients::config_edit_path_follow_clear();
    }

    fn claude_config(&self, home: &str) -> Option<String> {
        // No root is a config directory this build cannot address.
        let root = clients::claude_user_root(home)?;
        clients::claude_code_detected(home)
            .then(|| format!("{root}/.claude.json"))
    }

    fn codex_config(&self, home: &str) -> Option<String> {
        let dir = clients::codex_config_dir(home)?;
        (engine::dir_exists(&dir) || clients::agent_cli_exists("codex", home))
            .then(|| format!("{dir}/config.toml"))
    }

    fn register(&mut self, client: Client, config: &str, binary: &str) -> bool {
        let upsert = match client {
            Client::Claude => mori_mcp::install_claude,
            Client::Codex => mori_mcp::install_codex,
        };
        engine::prepare_config_parent(config)
            && upsert(binary, config) == clients::AgentEdit::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Backend {
        writes: Vec<String>,
        follow: bool,
    }

    impl Registration for Backend {
        fn home(&self) -> Option<String> {
            Some("/home/test".into())
        }
        fn self_path(&self, _: &str) -> Option<String> {
            Some("/bin/mori".into())
        }
        fn follow_begin(&mut self, _: &str) {
            self.follow = true;
        }
        fn follow_clear(&mut self) {
            self.follow = false;
        }
        fn claude_config(&self, home: &str) -> Option<String> {
            Some(format!("{home}/.claude.json"))
        }
        fn codex_config(&self, home: &str) -> Option<String> {
            Some(format!("{home}/.codex/config.toml"))
        }
        fn register(&mut self, client: Client, config: &str, _: &str) -> bool {
            assert!(self.follow);
            self.writes.push(config.into());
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
        assert_eq!(
            backend.writes,
            ["/home/test/.claude.json", "/home/test/.codex/config.toml"]
        );
        assert!(!backend.follow);
        assert!(
            String::from_utf8(err)
                .unwrap()
                .contains("error: Claude Code: could not register")
        );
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
