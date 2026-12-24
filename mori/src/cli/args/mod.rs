//! The `mori` command line: one clap tree, and the plain values that entry
//! code matches on. Internal roles and `hook-augment` never reach it.

use std::ffi::{OsStr, OsString};

use clap::builder::ValueParser;
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};

/// One parsed command line.
#[derive(Debug, PartialEq, Eq)]
pub struct Invocation {
    /// `--profile`, before or after the command name.
    pub profile: bool,
    pub home: Option<OsString>,
    pub command: Parsed,
    /// Unknown options given to the server, which starts without them.
    pub ignored: Vec<OsString>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    /// Every `--ui=` and `--port=` value in order. The server folds them.
    Serve {
        ui: Vec<OsString>,
        port: Vec<OsString>,
    },
    /// The output flags and the tool with its arguments, as `run_cli`
    /// reads them.
    Cli(Vec<OsString>),
    Install {
        dry_run: bool,
    },
    Uninstall(Uninstall),
    Update {
        dry_run: bool,
    },
    Config(Config),
    Daemon {
        action: DaemonAction,
        open: bool,
        port: Option<u16>,
    },
    AllowRoot(AllowRoot),
    TestImpact(Vec<OsString>),
    Dev(Vec<OsString>),
    Ui(Vec<OsString>),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Uninstall {
    pub dry_run: bool,
    pub delete_indexes: bool,
    pub dir: Option<OsString>,
    /// The last of `--yes` and `--no`.
    pub answer: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Config {
    List,
    Get { key: OsString },
    Set { key: OsString, value: OsString },
    Reset { key: OsString },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonAction {
    Start,
    Stop,
    Status,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct AllowRoot {
    pub path: Option<OsString>,
    pub approve_sensitive: bool,
    pub approve_broad: bool,
    pub list: bool,
    pub approve_manifest: bool,
}

fn flag(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .action(ArgAction::SetTrue)
        .help(help)
}

fn os_value(name: &'static str) -> Arg {
    Arg::new(name).value_parser(ValueParser::os_string())
}

/// A command whose arguments its own code reads, `--help` included.
fn raw(name: &'static str, about: &'static str) -> Command {
    Command::new(name)
        .about(about)
        .disable_help_flag(true)
        .arg(tail())
}

fn tail() -> Arg {
    os_value("args")
        .num_args(0..)
        .trailing_var_arg(true)
        .allow_hyphen_values(true)
}

const CLI_FLAGS: [&str; 4] = ["quiet", "progress", "verbose", "json"];

/// The whole command tree. `tools` is the MCP tool list that top-level
/// help ends with, and `config_keys` the key table of `config --help`.
pub fn command(
    version: &'static str,
    tools: Option<String>,
    config_keys: Option<String>,
) -> Command {
    let answer = |name: &'static str, short, other: &'static str, help| {
        flag(name, help).short(short).overrides_with(other)
    };
    let key = || {
        os_value("key")
            .value_name("KEY")
            .required(true)
            .help("A key from the table below `mori config --help`")
    };
    Command::new("mori")
        .version(version)
        .about("Run the mori-graph MCP server on stdio, or one command")
        .args_override_self(true)
        .after_help(tools.unwrap_or_default())
        .arg(
            os_value("ui")
                .long("ui")
                .value_name("true|false")
                .num_args(0..=1)
                .require_equals(true)
                .action(ArgAction::Append)
                .help("Enable or disable the HTTP graph UI (persisted)"),
        )
        .arg(
            os_value("port")
                .long("port")
                .value_name("N")
                .num_args(0..=1)
                .require_equals(true)
                .action(ArgAction::Append)
                .help("Set the UI port (default 9749, persisted)"),
        )
        .arg(
            os_value("tool-profile")
                .long("tool-profile")
                .value_name("analysis|scout")
                .action(ArgAction::Append)
                .help("Expose a restricted set of inspection tools"),
        )
        .arg(
            os_value("home")
                .long("home")
                .global(true)
                .value_name("DIR")
                .help("Keep indexes in DIR and daemon files in DIR/runtime"),
        )
        .arg(
            flag("profile", "Record a runtime profile of this process")
                .global(true),
        )
        .subcommand(
            Command::new("cli")
                .about("Run one tool locally, then exit")
                .disable_help_flag(true)
                .after_help(
                    "--quiet cannot be combined with --progress or \
                     --verbose.\nRun `mori cli <tool> --help` for the \
                     flags of one tool.",
                )
                .args([
                    flag(
                        "quiet",
                        "Show errors only; disable automatic terminal \
                         progress",
                    ),
                    flag(
                        "progress",
                        "Show lifecycle progress even with redirected \
                         stderr",
                    ),
                    flag("verbose", "Include informational diagnostics"),
                    flag("json", "Print the raw MCP result envelope"),
                    tail()
                        .value_name("TOOL [ARGS]")
                        .help("An MCP tool and its arguments"),
                ]),
        )
        .subcommand(
            Command::new("install")
                .about(
                    "Register this binary as the mori-graph MCP server \
                     for Claude Code and Codex",
                )
                .after_help(INSTALL_NOTES)
                .args([
                    flag("dry-run", "Print the commands and change nothing"),
                    answer("yes", 'y', "no", "Accepted and ignored").hide(true),
                    answer("no", 'n', "yes", "Accepted and ignored").hide(true),
                ]),
        )
        .subcommand(
            Command::new("uninstall")
                .about("Remove configs written by older installs")
                .after_help(UNINSTALL_NOTES)
                .args([
                    flag(
                        "dry-run",
                        "Show what would be removed, change nothing",
                    ),
                    os_value("dir")
                        .long("dir")
                        .value_name("PATH")
                        .help("Uninstall from a custom install directory"),
                    flag(
                        "delete-indexes",
                        "Also delete every project index (overrides --no)",
                    ),
                    answer(
                        "yes",
                        'y',
                        "no",
                        "Do not prompt; indexes are kept unless \
                         explicitly deleted",
                    ),
                    answer(
                        "no",
                        'n',
                        "yes",
                        "Decline prompts; --delete-indexes still takes \
                         precedence",
                    ),
                ]),
        )
        .subcommand(
            Command::new("update")
                .about("Upgrade Mori through mise")
                .long_about(UPDATE_ABOUT)
                .arg(flag(
                    "dry-run",
                    "Run only the read-only `mise where` check, then \
                     print the commands an upgrade would run",
                )),
        )
        .subcommand(
            Command::new("config")
                .about("Read and change saved settings")
                .after_help(config_keys.unwrap_or_default())
                .subcommand(
                    Command::new("list")
                        .visible_alias("ls")
                        .about("Show all config values"),
                )
                .subcommand(
                    Command::new("get").about("Get a config value").arg(key()),
                )
                .subcommand(
                    Command::new("set")
                        .about("Set a config value")
                        .arg(key())
                        .arg(
                            os_value("value")
                                .value_name("VALUE")
                                .help("The value to save")
                                .required(true)
                                .allow_hyphen_values(true),
                        ),
                )
                .subcommand(
                    Command::new("reset")
                        .about("Reset a key to default")
                        .arg(key()),
                ),
        )
        .subcommand(
            Command::new("daemon")
                .about("Start, stop or inspect the warm daemon")
                .after_help(
                    "`start` keeps a daemon warm: CLI calls skip the \
                     per-command start-up,\nand hooks add graph context \
                     only while a daemon runs.",
                )
                .subcommand_required(true)
                .args([
                    flag("open", "Open the graph UI in the browser")
                        .global(true),
                    // Not "port": a global shares its id with the root.
                    Arg::new("daemon-port")
                        .long("port")
                        .value_name("N")
                        .value_parser(value_parser!(u16).range(1..))
                        .global(true)
                        .help("Serve the graph UI on this port"),
                ])
                .subcommands([
                    Command::new("start").about("Keep a daemon warm"),
                    Command::new("stop").about("Stop the daemon"),
                    Command::new("status").about("Report the daemon"),
                ]),
        )
        .subcommand(
            Command::new("allow-root")
                .about("Record a directory that indexing may read")
                .args([
                    os_value("path")
                        .value_name("PATH")
                        .help("The directory to record"),
                    flag("approve-sensitive", "Allow a sensitive directory"),
                    flag("approve-broad", "Allow a broad directory"),
                    flag(
                        "approve-manifest",
                        "Approve the .cbmpathwhitelist of the project \
                         at <path>",
                    ),
                    flag("list", "List the recorded roots"),
                ]),
        )
        .subcommand(
            raw("test-impact", "Publish or select test impact artifacts")
                .override_usage("mori test-impact <publish|select> [OPTIONS]"),
        )
        .subcommand(raw("dev", "Developer exports").hide(true))
        .subcommand(raw("ui", "Serve the graph UI without the daemon"))
}

const INSTALL_NOTES: &str = "\
Registers this binary for Claude Code (~/.claude.json) and Codex
(~/.codex/config.toml) when they are present. It downloads nothing and
writes no agent skills, hooks, or agent profiles.
The registration uses this binary's absolute path. To migrate a manual
registration, edit its command in the client config. The default mise shim
path is ~/.local/share/mise/shims/mori. It stays the same across Mori
upgrades. Restore the previous codebase-memory-mcp path if you roll back
across the executable rename.

In Claude Code, also update the hook-augment command and its graph
PostToolUse matcher to Read|mcp__.*(mori-graph|codebase-memory-mcp)__.*";

const UNINSTALL_NOTES: &str = "\
Removes what older codebase-memory-mcp installs wrote: the binary in
~/.local/bin and its agent configurations. The mori-graph entries that
`mori install` writes stay; remove them with `claude mcp remove mori-graph`
and `codex mcp remove mori-graph`.
THIS IS DESTRUCTIVE. Project indexes are kept by default. An interactive
terminal is asked separately; the default answer is to keep them.

Run with --dry-run first if you are unsure.";

const UPDATE_ABOUT: &str = "\
Upgrades Mori through mise when mise manages the running binary. It runs
`mise upgrade --no-prune github:Unique-Divine/jiyuu`, which installs the
newest version the pin in your mise config allows and leaves that config
alone. `--no-prune` keeps the old version on disk, so the old executable
can stop its daemon afterwards. The next call starts a daemon from the
new binary. A daemon that still has committed clients refuses to stop.
The command then prints the stop command to run later and exits 1.

A binary that mise does not manage gets the manual upgrade steps and
exit status 1.";

fn bare_word(arg: &OsStr) -> bool {
    !arg.is_empty() && !arg.as_encoded_bytes().starts_with(b"-")
}

/// Drop what the server does not know and return it. MCP clients start
/// the server with flags only, and an option from a newer or older Mori
/// must not stop it, nor may the value after one. `--ui true` is rewritten
/// as `--ui=true`. A leading word, or a word that names a command, leaves
/// every argument to clap.
fn drop_unknown_server_options(
    command: &Command,
    args: &mut Vec<OsString>,
) -> Vec<OsString> {
    let names_command = |arg: &OsString| {
        arg.to_str()
            .is_some_and(|word| command.find_subcommand(word).is_some())
    };
    if args.get(1).is_some_and(|arg| bare_word(arg))
        || args.iter().skip(1).any(names_command)
    {
        return Vec::new();
    }
    let mut kept: Vec<OsString> = args.drain(..1).collect();
    let mut unknown = Vec::new();
    let mut rest = std::mem::take(args).into_iter().peekable();
    while let Some(mut arg) = rest.next() {
        let text = arg.to_string_lossy().into_owned();
        let (name, inline_value) = match text.split_once('=') {
            Some((name, _)) => (name, true),
            None => (&*text, false),
        };
        let known = command.get_arguments().find(|option| {
            option
                .get_long()
                .is_some_and(|long| name.strip_prefix("--") == Some(long))
        });
        let takes_value =
            known.is_some_and(|option| option.get_action().takes_values());
        let builtin = matches!(&*text, "-h" | "--help" | "-V" | "--version");
        if !builtin && (known.is_none() || (inline_value && !takes_value)) {
            unknown.push(arg);
            continue;
        }
        if takes_value
            && !inline_value
            && let Some(value) = rest.next_if(|next| bare_word(next))
        {
            arg.push("=");
            arg.push(value);
        }
        kept.push(arg);
    }
    *args = kept;
    unknown
}

fn strings(matches: &ArgMatches, name: &str) -> Vec<OsString> {
    matches
        .get_many::<OsString>(name)
        .into_iter()
        .flatten()
        .cloned()
        .collect()
}

fn string(matches: &ArgMatches, name: &str) -> OsString {
    matches
        .get_one::<OsString>(name)
        .cloned()
        .unwrap_or_default()
}

/// Parse a whole argv, program name first. Help, `--version` and usage
/// errors come back as the clap error that prints them.
pub fn parse(
    mut command: Command,
    args: impl IntoIterator<Item = OsString>,
) -> Result<Invocation, clap::Error> {
    let mut args: Vec<OsString> = args.into_iter().collect();
    let ignored = drop_unknown_server_options(&command, &mut args);
    let matches = command.try_get_matches_from_mut(&args)?;
    // Clap replaces repeated global values, including across subcommands.
    // Leave opaque tool arguments out of the duplicate check.
    let tail = match matches.subcommand() {
        Some(("cli" | "test-impact" | "dev" | "ui", sub)) => sub
            .get_many::<OsString>("args")
            .map_or(0, |args| args.len()),
        _ => 0,
    };
    if args[..args.len() - tail]
        .iter()
        .skip(1)
        .filter(|arg| {
            *arg == "--home" || arg.as_encoded_bytes().starts_with(b"--home=")
        })
        .nth(1)
        .is_some()
    {
        return Err(command.error(
            clap::error::ErrorKind::ArgumentConflict,
            "use --home only once",
        ));
    }
    let on = |matches: &ArgMatches, name: &str| matches.get_flag(name);
    let server_option = ["ui", "port", "tool-profile"]
        .into_iter()
        .find(|name| matches.contains_id(name));
    if let (Some(option), Some((name, _))) =
        (server_option, matches.subcommand())
    {
        // A stray option must never let `update` or `uninstall` run.
        return Err(command.error(
            clap::error::ErrorKind::ArgumentConflict,
            format!(
                "--{option} is a server option and cannot be used with `{name}`"
            ),
        ));
    }
    let parsed = match matches.subcommand() {
        None => Parsed::Serve {
            ui: strings(&matches, "ui"),
            port: strings(&matches, "port"),
        },
        Some(("cli", sub)) => Parsed::Cli(
            CLI_FLAGS
                .iter()
                .filter(|name| on(sub, name))
                .map(|name| format!("--{name}").into())
                .chain(strings(sub, "args"))
                .collect(),
        ),
        Some(("install", sub)) => Parsed::Install {
            dry_run: on(sub, "dry-run"),
        },
        Some(("uninstall", sub)) => Parsed::Uninstall(Uninstall {
            dry_run: on(sub, "dry-run"),
            delete_indexes: on(sub, "delete-indexes"),
            dir: sub.get_one::<OsString>("dir").cloned(),
            answer: match (on(sub, "yes"), on(sub, "no")) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            },
        }),
        Some(("update", sub)) => Parsed::Update {
            dry_run: on(sub, "dry-run"),
        },
        Some(("config", sub)) => Parsed::Config(match sub.subcommand() {
            Some(("list", _)) => Config::List,
            Some(("get", sub)) => Config::Get {
                key: string(sub, "key"),
            },
            Some(("set", sub)) => Config::Set {
                key: string(sub, "key"),
                value: string(sub, "value"),
            },
            Some(("reset", sub)) => Config::Reset {
                key: string(sub, "key"),
            },
            // A bare `mori config` prints its help and succeeds.
            _ => {
                return Err(command
                    .try_get_matches_from_mut(["mori", "config", "--help"])
                    .expect_err("--help always stops the parse"));
            }
        }),
        Some(("daemon", sub)) => {
            let (action, sub) = match sub.subcommand() {
                Some(("start", sub)) => (DaemonAction::Start, sub),
                Some(("stop", sub)) => (DaemonAction::Stop, sub),
                Some((_, sub)) => (DaemonAction::Status, sub),
                None => unreachable!("clap requires a daemon action"),
            };
            Parsed::Daemon {
                action,
                open: on(sub, "open"),
                port: sub.get_one::<u16>("daemon-port").copied(),
            }
        }
        Some(("allow-root", sub)) => Parsed::AllowRoot(AllowRoot {
            path: sub.get_one::<OsString>("path").cloned(),
            approve_sensitive: on(sub, "approve-sensitive"),
            approve_broad: on(sub, "approve-broad"),
            list: on(sub, "list"),
            approve_manifest: on(sub, "approve-manifest"),
        }),
        Some(("test-impact", sub)) => Parsed::TestImpact(strings(sub, "args")),
        Some(("dev", sub)) => Parsed::Dev(strings(sub, "args")),
        Some(("ui", sub)) => Parsed::Ui(strings(sub, "args")),
        Some((name, _)) => unreachable!("clap accepted command {name}"),
    };
    Ok(Invocation {
        profile: matches.get_flag("profile"),
        home: matches.get_one::<OsString>("home").cloned(),
        command: parsed,
        ignored,
    })
}

/// `mori <args>` for the tests of the commands.
#[cfg(test)]
pub(crate) fn parse_bytes(args: &[&[u8]]) -> Result<Parsed, clap::Error> {
    let args = [b"mori".as_slice()].into_iter().chain(args.iter().copied());
    parse(command("test", None, None), crate::startup::os_args(args))
        .map(|invocation| invocation.command)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
