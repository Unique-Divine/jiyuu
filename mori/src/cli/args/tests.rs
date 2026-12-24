use std::ffi::OsString;

use clap::error::ErrorKind;

use super::*;

fn parsed(args: &[&[u8]]) -> Result<Invocation, ErrorKind> {
    let args = [b"mori".as_slice()].into_iter().chain(args.iter().copied());
    parse(command("test", None, None), crate::startup::os_args(args))
        .map_err(|error| error.kind())
}

fn words(words: &[&str]) -> Vec<OsString> {
    words.iter().map(Into::into).collect()
}

fn serve(ui: &[&str], port: &[&str]) -> Parsed {
    Parsed::Serve {
        ui: words(ui),
        port: words(port),
    }
}

// Every way an MCP client starts the server, and the words and options
// that must not start it by accident.
#[test]
fn the_server_starts_from_flags_alone() {
    type Case<'a> = (&'a [&'a [u8]], Result<Parsed, ErrorKind>, &'a [&'a str]);
    let cases: &[Case] = &[
        (&[], Ok(serve(&[], &[])), &[]),
        (&[b"--tool-profile=scout"], Ok(serve(&[], &[])), &[]),
        (&[b"--tool-profile", b"scout"], Ok(serve(&[], &[])), &[]),
        (
            &[b"--ui=true", b"--port=9749"],
            Ok(serve(&["true"], &["9749"])),
            &[],
        ),
        (
            &[b"--ui=true", b"--ui=FALSE", b"--port=0", b"--port=+5"],
            Ok(serve(&["true", "FALSE"], &["0", "+5"])),
            &[],
        ),
        // A value is optional, and a bare flag changes nothing.
        (&[b"--ui", b"--port"], Ok(serve(&[], &[])), &[]),
        (&[b"--profile"], Ok(serve(&[], &[])), &[]),
        // Unknown options and an empty argument do not stop the server.
        (&[b"--bogus"], Ok(serve(&[], &[])), &["--bogus"]),
        (
            &[b"--ui=false", b"--port=9750", b"--future=1", b"-x"],
            Ok(serve(&["false"], &["9750"])),
            &["--future=1", "-x"],
        ),
        (&[b""], Ok(serve(&[], &[])), &[""]),
        // Neither does the value after one, or after `--ui` and `--port`.
        (
            &[b"--future", b"value"],
            Ok(serve(&[], &[])),
            &["--future", "value"],
        ),
        (
            &[b"--transport", b"stdio"],
            Ok(serve(&[], &[])),
            &["--transport", "stdio"],
        ),
        (&[b"--port", b"9749"], Ok(serve(&[], &["9749"])), &[]),
        (
            &[b"--ui=true", b"--port", b"9749"],
            Ok(serve(&["true"], &["9749"])),
            &[],
        ),
        (&[b"--ui", b"true"], Ok(serve(&["true"], &[])), &[]),
        (&[b"--ui", b"--port", b"1"], Ok(serve(&[], &["1"])), &[]),
        (&[b"--profile=1"], Ok(serve(&[], &[])), &["--profile=1"]),
        (
            &[b"--bogus", b"instal"],
            Ok(serve(&[], &[])),
            &["--bogus", "instal"],
        ),
        // A leading word that names no command.
        (&[b"instal"], Err(ErrorKind::InvalidSubcommand), &[]),
        (
            &[b"serve", b"--ui=true"],
            Err(ErrorKind::InvalidSubcommand),
            &[],
        ),
        (&[b"\xff"], Err(ErrorKind::InvalidSubcommand), &[]),
        (
            &[b"instal", b"install"],
            Err(ErrorKind::InvalidSubcommand),
            &[],
        ),
        (
            &[b"instal", b"--help"],
            Err(ErrorKind::InvalidSubcommand),
            &[],
        ),
        // An unknown option before a command is never dropped.
        (
            &[b"--bogus", b"install"],
            Err(ErrorKind::UnknownArgument),
            &[],
        ),
        (
            &[b"--dry-run", b"update"],
            Err(ErrorKind::UnknownArgument),
            &[],
        ),
        (
            &[b"--ui=true", b"update"],
            Err(ErrorKind::ArgumentConflict),
            &[],
        ),
        (
            &[b"--ui", b"true", b"update"],
            Err(ErrorKind::InvalidSubcommand),
            &[],
        ),
        (
            &[b"--future", b"value", b"uninstall"],
            Err(ErrorKind::UnknownArgument),
            &[],
        ),
    ];
    for (args, expected, ignored) in cases {
        let result = parsed(args);
        match (&result, expected) {
            (Ok(invocation), Ok(command)) => {
                assert_eq!(&invocation.command, command, "{args:?}");
                assert_eq!(invocation.ignored, words(ignored), "{args:?}");
            }
            (Err(kind), Err(expected)) => assert_eq!(kind, expected, "{args:?}"),
            _ => panic!("{args:?}: {result:?}"),
        }
    }
    assert!(parsed(&[b"--profile"]).unwrap().profile);
    assert!(parsed(&[b"--profile", b"update"]).unwrap().profile);
    assert!(parsed(&[b"update", b"--profile"]).unwrap().profile);
    assert!(!parsed(&[b"update"]).unwrap().profile);
}

#[test]
fn home_is_global_but_tool_values_stay_opaque() {
    for args in [
        &[b"--home".as_slice(), b"dir"][..],
        &[b"--home=dir", b"cli", b"list_projects"],
        &[b"daemon", b"start", b"--home", b"dir"],
        &[b"install", b"--home=dir"],
        &[b"--home", b"dir", b"update"],
    ] {
        assert_eq!(parsed(args).unwrap().home, Some("dir".into()));
    }
    let tool =
        parsed(&[b"cli", b"search_graph", b"--query", b"--home"]).unwrap();
    assert_eq!(tool.home, None);
    assert_eq!(
        tool.command,
        Parsed::Cli(words(&["search_graph", "--query", "--home"]))
    );
}

#[test]
fn commands_parse_to_plain_values() {
    let uninstall = |dry_run, delete_indexes, dir: Option<&str>, answer| {
        Parsed::Uninstall(Uninstall {
            dry_run,
            delete_indexes,
            dir: dir.map(Into::into),
            answer,
        })
    };
    let daemon = |action, open, port| Parsed::Daemon { action, open, port };
    let key = || OsString::from("auto_watch");
    let cases: &[(&[&[u8]], Parsed)] = &[
        (&[b"install"], Parsed::Install { dry_run: false }),
        (
            &[b"install", b"-y", b"--dry-run", b"--no"],
            Parsed::Install { dry_run: true },
        ),
        (&[b"uninstall"], uninstall(false, false, None, None)),
        (
            &[
                b"uninstall",
                b"--dir",
                b"a",
                b"--dir=b",
                b"-n",
                b"--delete-indexes",
                b"--dry-run",
            ],
            uninstall(true, true, Some("b"), Some(false)),
        ),
        // The last of --yes and --no wins.
        (
            &[b"uninstall", b"-n", b"--yes", b"-y"],
            uninstall(false, false, None, Some(true)),
        ),
        (
            &[b"uninstall", b"-y", b"--no"],
            uninstall(false, false, None, Some(false)),
        ),
        (
            &[b"uninstall", b"--dir="],
            uninstall(false, false, Some(""), None),
        ),
        (&[b"update"], Parsed::Update { dry_run: false }),
        (&[b"update", b"--dry-run"], Parsed::Update { dry_run: true }),
        (&[b"config", b"list"], Parsed::Config(Config::List)),
        (&[b"config", b"ls"], Parsed::Config(Config::List)),
        (
            &[b"config", b"get", b"auto_watch"],
            Parsed::Config(Config::Get { key: key() }),
        ),
        (
            &[b"config", b"set", b"auto_watch", b"-1"],
            Parsed::Config(Config::Set {
                key: key(),
                value: "-1".into(),
            }),
        ),
        (
            &[b"config", b"reset", b"auto_watch"],
            Parsed::Config(Config::Reset { key: key() }),
        ),
        (
            &[b"daemon", b"start"],
            daemon(DaemonAction::Start, false, None),
        ),
        (
            &[b"daemon", b"stop"],
            daemon(DaemonAction::Stop, false, None),
        ),
        (
            &[b"daemon", b"status"],
            daemon(DaemonAction::Status, false, None),
        ),
        (
            &[b"daemon", b"start", b"--open", b"--port=9750"],
            daemon(DaemonAction::Start, true, Some(9750)),
        ),
        (
            &[b"daemon", b"--port", b"65535", b"start"],
            daemon(DaemonAction::Start, false, Some(65535)),
        ),
        (&[b"allow-root"], Parsed::AllowRoot(AllowRoot::default())),
        (
            &[b"allow-root", b"--list"],
            Parsed::AllowRoot(AllowRoot {
                list: true,
                ..Default::default()
            }),
        ),
        (
            &[
                b"allow-root",
                b"path",
                b"--list",
                b"--approve-sensitive",
                b"--approve-broad",
                b"--approve-manifest",
            ],
            Parsed::AllowRoot(AllowRoot {
                path: Some("path".into()),
                approve_sensitive: true,
                approve_broad: true,
                list: true,
                approve_manifest: true,
            }),
        ),
        // These commands read their own arguments, help included.
        (
            &[b"test-impact", b"select", b"--repo", b".", b"--help"],
            Parsed::TestImpact(words(&["select", "--repo", ".", "--help"])),
        ),
        (
            &[b"dev", b"export", b"-h"],
            Parsed::Dev(words(&["export", "-h"])),
        ),
        (
            &[b"ui", b"--port=1", b"--help"],
            Parsed::Ui(words(&["--port=1", "--help"])),
        ),
        (&[b"cli"], Parsed::Cli(vec![])),
        (&[b"cli", b"--help"], Parsed::Cli(words(&["--help"]))),
        (
            &[b"cli", b"list_projects"],
            Parsed::Cli(words(&["list_projects"])),
        ),
        (
            &[b"cli", b"--json", b"--quiet", b"search_graph", b"--help"],
            Parsed::Cli(words(&["--quiet", "--json", "search_graph", "--help"])),
        ),
        // Everything from the tool name on is the tool's.
        (
            &[
                b"cli",
                b"--verbose",
                b"index_status",
                b"--verbose",
                b"--query",
                b"install",
                b"--version",
                b"--progress",
                b"--profile",
            ],
            Parsed::Cli(words(&[
                "--verbose",
                "index_status",
                "--verbose",
                "--query",
                "install",
                "--version",
                "--progress",
                "--profile",
            ])),
        ),
        (
            &[b"cli", b"search_graph", b"{\"a\":1}", b"\xff"],
            Parsed::Cli(vec![
                "search_graph".into(),
                "{\"a\":1}".into(),
                crate::startup::os_args([b"\xff".as_slice()].into_iter())
                    .remove(0),
            ]),
        ),
    ];
    for (args, expected) in cases {
        assert_eq!(
            parsed(args).map(|invocation| invocation.command).as_ref(),
            Ok(expected),
            "{args:?}"
        );
    }
}

#[test]
fn help_version_and_usage_errors_stop_the_parse() {
    use ErrorKind::*;
    let cases: &[(&[&[u8]], ErrorKind)] = &[
        (&[b"--help"], DisplayHelp),
        (&[b"-h"], DisplayHelp),
        (&[b"help"], DisplayHelp),
        (&[b"help", b"install"], DisplayHelp),
        (&[b"--profile", b"--help", b"cli"], DisplayHelp),
        (&[b"--bogus", b"--help"], DisplayHelp),
        (&[b"--version"], DisplayVersion),
        (&[b"--version", b"--help"], DisplayVersion),
        (&[b"install", b"--help"], DisplayHelp),
        (&[b"install", b"--dry-run", b"-h"], DisplayHelp),
        (&[b"uninstall", b"--dir=x", b"--help"], DisplayHelp),
        (&[b"update", b"-h"], DisplayHelp),
        (&[b"config"], DisplayHelp),
        (&[b"config", b"--help"], DisplayHelp),
        (&[b"config", b"set", b"--help"], DisplayHelp),
        (&[b"daemon", b"--help"], DisplayHelp),
        (&[b"daemon", b"start", b"--open", b"--help"], DisplayHelp),
        (&[b"allow-root", b"--help"], DisplayHelp),
        (&[b"install", b"--bad"], UnknownArgument),
        (&[b"install", b"--dir=/tmp/x"], UnknownArgument),
        (&[b"uninstall", b"--bad"], UnknownArgument),
        (&[b"uninstall", b"--dir"], InvalidValue),
        (&[b"uninstall", b"--dir", b"-y"], InvalidValue),
        (&[b"update", b"update"], UnknownArgument),
        (&[b"config", b"get"], MissingRequiredArgument),
        (&[b"config", b"set", b"k"], MissingRequiredArgument),
        (&[b"config", b"bad"], InvalidSubcommand),
        (&[b"daemon"], MissingSubcommand),
        (&[b"daemon", b"restart"], InvalidSubcommand),
        (&[b"daemon", b"start", b"--port=0"], ValueValidation),
        (&[b"daemon", b"start", b"--port=65536"], ValueValidation),
        (&[b"daemon", b"start", b"--bad"], UnknownArgument),
        (&[b"allow-root", b"one", b"two"], UnknownArgument),
        (&[b"allow-root", b"--bad"], UnknownArgument),
        (&[b"--tool-profile"], InvalidValue),
    ];
    for (args, expected) in cases {
        assert_eq!(parsed(args).err(), Some(*expected), "{args:?}");
    }
}

#[test]
fn top_level_help_ends_with_the_tool_list() {
    let help = |tools| {
        parse(command("1.2.3", tools, None), ["mori".into(), "-h".into()])
            .unwrap_err()
            .to_string()
    };
    assert!(help(None).contains("Usage: mori [OPTIONS] [COMMAND]"));
    assert!(help(Some("Tools:\n  one".into())).ends_with("\nTools:\n  one\n"));
    let version = parse(
        command("1.2.3", None, None),
        ["mori".into(), "--version".into()],
    );
    assert_eq!(version.unwrap_err().to_string(), "mori 1.2.3\n");
    let keys = Some("Config keys:\n  k".to_owned());
    let config = parse(
        command("1.2.3", None, keys),
        ["mori".into(), "config".into()],
    );
    assert!(
        config
            .unwrap_err()
            .to_string()
            .ends_with("\nConfig keys:\n  k\n")
    );
}
