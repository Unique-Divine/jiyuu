use std::cell::Cell;

use super::*;
use crate::settings::store::KEYS as REAL_KEYS;
use crate::settings::test_dir::TestDir;

const KEYS: &[Key] = &[
    Key {
        name: c"auto_watch",
        default: c"true",
        help: c"Enable watching",
    },
    Key {
        name: c"ui_port",
        default: c"9749",
        help: c"UI port",
    },
];

type Writes = Vec<(Vec<u8>, Option<Vec<u8>>)>;

#[derive(Default)]
struct FakeConfig {
    writes: Writes,
    reject: bool,
}

impl Config for &mut FakeConfig {
    fn read(&mut self, key: &Key) -> Vec<u8> {
        key.default.to_bytes().to_vec()
    }

    fn write(
        &mut self,
        key: &Key,
        value: Option<&CStr>,
        _err: &mut dyn Write,
    ) -> Result<bool, ()> {
        if self.reject {
            return Err(());
        }
        self.writes.push((
            key.name.to_bytes().to_vec(),
            value.map(|value| value.to_bytes().to_vec()),
        ));
        Ok(key.name == c"ui_port")
    }
}

fn invoke<B: Config>(
    args: &[&CStr],
    open: impl FnOnce() -> Result<B, OpenError>,
) -> (i32, Vec<u8>, Vec<u8>) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = match parsed(args) {
        Ok(command) => run(&command, KEYS, open, &mut out, &mut err).unwrap(),
        Err(error) => return refused(error),
    };
    (status, out, err)
}

/// Bytes that are not UTF-8. A Windows argument is text, so there the
/// tests use a letter outside ASCII instead.
const RAW: &CStr = if cfg!(unix) { c"\xff" } else { c"\u{e9}" };

/// `mori config <args>` through the command line parser.
fn parsed(args: &[&CStr]) -> Result<Command, clap::Error> {
    let args: Vec<&[u8]> = [b"config".as_slice()]
        .into_iter()
        .chain(args.iter().map(|arg| arg.to_bytes()))
        .collect();
    match crate::args::parse_bytes(&args)? {
        crate::args::Parsed::Config(command) => Ok(command),
        other => panic!("{other:?}"),
    }
}

/// The exit status and output of help or a usage error.
fn refused(error: clap::Error) -> (i32, Vec<u8>, Vec<u8>) {
    let text = error.to_string().into_bytes();
    if error.use_stderr() {
        (error.exit_code(), vec![], text)
    } else {
        (error.exit_code(), text, vec![])
    }
}

#[test]
fn help_does_not_open_settings() {
    for args in [&[][..], &[c"--help"], &[c"get", c"-h"]] {
        let (status, out, err) =
            invoke(args, || -> Result<&mut FakeConfig, OpenError> {
                panic!("help opened settings");
            });
        assert_eq!(status, 0);
        assert!(err.is_empty());
        assert!(
            out.starts_with(b"Get a config value")
                || out.starts_with(b"Read and change")
        );
    }
    assert_eq!(
        key_table(KEYS),
        "Config keys:\n\
         \x20 auto_watch                 default=true        Enable watching\n\
         \x20 ui_port                    default=9749        UI port",
    );
}

#[test]
fn list_alias_and_get_use_the_same_backend() {
    let mut cfg = FakeConfig::default();
    for command in [c"list", c"ls"] {
        let (status, out, err) = invoke(&[command], || Ok(&mut cfg));
        assert_eq!(status, 0);
        assert!(err.is_empty());
        assert_eq!(
            out,
            b"Configuration:\n\x20 auto_watch                = true      \n\x20 ui_port                   = 9749      \n"
        );
    }
    assert_eq!(
        invoke(&[c"get", c"auto_watch"], || Ok(&mut cfg)),
        (0, b"true\n".to_vec(), vec![]),
    );
}

#[test]
fn mutations_preserve_bytes_and_only_set_prints_the_restart_notice() {
    let mut cfg = FakeConfig::default();
    for (args, expected) in [
        (
            &[c"set", c"auto_watch", RAW][..],
            &[b"auto_watch = ", RAW.to_bytes(), b"\n"].concat()[..],
        ),
        (
            &[c"set", c"ui_port", c"08080"],
            b"ui_port = 08080\n  (restart the daemon for this to take effect)\n",
        ),
        (&[c"reset", c"ui_port"], b"ui_port reset to default\n"),
    ] {
        assert_eq!(
            invoke(args, || Ok(&mut cfg)),
            (0, expected.to_vec(), vec![])
        );
    }
    assert_eq!(
        cfg.writes,
        [
            (b"auto_watch".to_vec(), Some(RAW.to_bytes().to_vec())),
            (b"ui_port".to_vec(), Some(b"08080".to_vec())),
            (b"ui_port".to_vec(), None),
        ]
    );
    cfg.reject = true;
    assert_eq!(
        invoke(&[c"set", c"ui_port", c"0"], || Ok(&mut cfg)),
        (1, vec![], vec![]),
    );
}

#[test]
fn errors_preserve_diagnostic_order() {
    let mut cfg = FakeConfig::default();
    // Usage errors stop in the parser, before settings open.
    for args in [
        &[c"get"][..],
        &[c"set", c"bad"],
        &[c"reset"],
        &[c"get", c"auto_watch", c"extra"],
        &[c"bad"],
    ] {
        let (status, out, err) = invoke(args, || Ok(&mut cfg));
        assert_eq!((status, out), (2, vec![]), "{args:?}");
        assert!(err.starts_with(b"error: "), "{args:?}");
    }
    assert_eq!(
        invoke(&[c"get", RAW], || Ok(&mut cfg)),
        (
            1,
            vec![],
            [
                b"error: unknown config key: ",
                RAW.to_bytes(),
                b"\nKnown keys: auto_watch ui_port\n"
            ]
            .concat()
        )
    );
    for (error, expected) in [
        (
            OpenError::MissingHome,
            &b"error: HOME not set (use USERPROFILE on Windows)\n"[..],
        ),
        (OpenError::Database, b"error: cannot open config database\n"),
    ] {
        assert_eq!(
            invoke(&[c"list"], || Err::<&mut FakeConfig, _>(error)),
            (1, vec![], expected.to_vec()),
        );
    }
    assert!(cfg.writes.is_empty());
}

struct FakeNative {
    ui: Cell<UiConfig>,
    save_fails: bool,
}

impl Native for &FakeNative {
    fn ui(&self) -> UiConfig {
        self.ui.get()
    }

    fn save_ui(&self, config: UiConfig) -> bool {
        if !self.save_fails {
            self.ui.set(config);
        }
        !self.save_fails
    }

    fn check_index_policy(
        &self,
        key: &CStr,
        value: &CStr,
    ) -> Option<Result<(), Vec<u8>>> {
        (key == c"index_max_files").then(|| {
            if value == c"off" {
                Ok(())
            } else {
                Err(b"index_max_files is out of range".to_vec())
            }
        })
    }
}

fn fake_native() -> FakeNative {
    FakeNative {
        ui: Cell::new(UiConfig {
            enabled: false,
            port: 9749,
        }),
        save_fails: false,
    }
}

/// Runs one command against the real store in `cache` with the real keys.
fn command(
    cache: &TestDir,
    native: &FakeNative,
    args: &[&CStr],
) -> (i32, Vec<u8>, Vec<u8>) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let open = || {
        let store =
            ConfigStore::open(cache.path()).ok_or(OpenError::Database)?;
        Ok(Settings { store, native })
    };
    let status = match parsed(args) {
        Ok(command) => {
            run(&command, &REAL_KEYS, open, &mut out, &mut err).unwrap()
        }
        Err(error) => return refused(error),
    };
    (status, out, err)
}

// C test cli_config_cmd_get_prints_defaults_and_rejects_unknown_keys: `get`
// of an unset key prints that key's real default with exit 0; a stored value
// round-trips; an unknown key is an error with nothing on stdout.
#[test]
fn get_prints_defaults_and_unknown_keys_are_errors() {
    let cache = TestDir::new("config-cmd");
    let native = fake_native();
    let run = |args: &[&CStr]| command(&cache, &native, args);
    let stdout = |args: &[&CStr]| {
        let (status, out, _) = run(args);
        assert_eq!(status, 0);
        out
    };

    // Unset key: its real default.
    assert_eq!(stdout(&[c"get", c"auto_watch"]), b"true\n");
    assert_eq!(stdout(&[c"get", c"auto_index_limit"]), b"50000\n");
    let list = String::from_utf8(stdout(&[c"list"])).unwrap();
    assert!(!list.contains("install_hooks"));

    // A stored value round-trips.
    stdout(&[c"set", c"auto_watch", c"false"]);
    assert_eq!(stdout(&[c"get", c"auto_watch"]), b"false\n");

    // Reset returns the key to its default.
    stdout(&[c"reset", c"auto_watch"]);
    assert_eq!(stdout(&[c"get", c"auto_watch"]), b"true\n");

    // Unknown keys are errors on every subcommand, with clean stdout.
    for args in [
        &[c"get", c"totally_bogus_key"][..],
        &[c"get", c"install_hooks"],
        &[c"set", c"install_hooks", c"true"],
        &[c"reset", c"install_hooks"],
        &[c"set", c"totally_bogus_key", c"x"],
        &[c"reset", c"totally_bogus_key"],
    ] {
        let (status, out, _) = run(args);
        assert_ne!(status, 0);
        assert!(out.is_empty());
    }
}

#[test]
fn ui_keys_are_validated_and_saved_with_the_ui_settings() {
    let cache = TestDir::new("config-ui");
    let native = fake_native();
    let run = |args: &[&CStr]| command(&cache, &native, args);

    assert_eq!(run(&[c"get", c"ui_enabled"]).1, b"false\n");
    assert_eq!(run(&[c"get", c"ui_port"]).1, b"9749\n");
    assert_eq!(
        run(&[c"set", c"ui_enabled", c"yes"]),
        (
            1,
            vec![],
            b"error: ui_enabled must be true or false\n".to_vec()
        ),
    );
    for port in [c"0", c"65536", c"80x", c""] {
        assert_eq!(
            run(&[c"set", c"ui_port", port]),
            (
                1,
                vec![],
                b"error: ui_port must be a port between 1 and 65535\n".to_vec()
            ),
        );
    }
    assert_eq!(
        run(&[c"set", c"ui_enabled", c"true"]),
        (
            0,
            b"ui_enabled = true\n  (restart the daemon for this to take effect)\n"
                .to_vec(),
            vec![]
        ),
    );
    assert_eq!(run(&[c"set", c"ui_port", c"8222"]).0, 0);
    assert_eq!(
        native.ui.get(),
        UiConfig {
            enabled: true,
            port: 8222
        }
    );
    // Reset writes the default; the store's config table stays untouched.
    assert_eq!(run(&[c"reset", c"ui_port"]).0, 0);
    assert_eq!(native.ui.get().port, 9749);
    let store = ConfigStore::open(cache.path()).unwrap();
    assert_eq!(store.get(b"ui_port"), None);

    let failing = FakeNative {
        save_fails: true,
        ..fake_native()
    };
    assert_eq!(
        command(&cache, &failing, &[c"set", c"ui_port", c"8222"]),
        (
            1,
            vec![],
            b"error: could not write the UI configuration file\n".to_vec()
        ),
    );
}

#[test]
fn index_policy_values_are_validated_before_they_are_stored() {
    let cache = TestDir::new("config-policy");
    let native = fake_native();
    let run = |args: &[&CStr]| command(&cache, &native, args);

    assert_eq!(
        run(&[c"set", c"index_max_files", c"-1"]),
        (
            1,
            vec![],
            b"error: index_max_files is out of range\n".to_vec()
        ),
    );
    assert_eq!(run(&[c"get", c"index_max_files"]).1, b"off\n");
    assert_eq!(run(&[c"set", c"index_max_files", c"off"]).0, 0);
    let store = ConfigStore::open(cache.path()).unwrap();
    assert_eq!(store.get(b"index_max_files"), Some(b"off".to_vec()));
}
