use std::fs::{self, File, Permissions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

const SYNTHETIC: &[u8] = b"synthetic-test-credential";

fn command(binary: &Path, store: &Path) -> Command {
    let mut command = Command::new(binary);
    command.args(["--store"]).arg(store).env_clear();
    command
}

#[test]
fn captured_pipes_work_with_replacement_binary_and_no_environment() {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("state/store");
    let installed = root.path().join("encrypt-secrets");
    let binary = Path::new(env!("CARGO_BIN_EXE_encrypt-secrets"));
    fs::copy(binary, &installed).unwrap();
    fs::set_permissions(&installed, Permissions::from_mode(0o700)).unwrap();

    let mut writer = command(&installed, &store)
        .args(["put", "fixture"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writer.stdin.take().unwrap().write_all(SYNTHETIC).unwrap();
    let result = writer.wait_with_output().unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert!(result.stdout.is_empty());
    assert!(result.stderr.is_empty());

    fs::remove_file(&installed).unwrap();
    fs::copy(binary, &installed).unwrap();
    fs::set_permissions(&installed, Permissions::from_mode(0o700)).unwrap();
    let result = command(&installed, &store)
        .args(["get", "fixture"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(result.stdout, SYNTHETIC);
    assert!(result.stderr.is_empty());

    let log = root.path().join("output.log");
    let result = command(&installed, &store)
        .args(["get", "fixture"])
        .stdout(File::create(&log).unwrap())
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(fs::metadata(&log).unwrap().len(), 0);
    assert!(String::from_utf8(result.stderr)
        .unwrap()
        .contains("through a pipe"));

    fs::remove_file(store.join("store.key")).unwrap();
    let result = command(&installed, &store)
        .args(["get", "fixture"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8(result.stderr)
        .unwrap()
        .contains("store key is missing"));
}

#[test]
fn remove_is_idempotent_and_preserves_other_entries() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("store");
    let binary = Path::new(env!("CARGO_BIN_EXE_encrypt-secrets"));
    let store = encrypt_secrets::Store::new(directory.clone());
    store.write("default", SYNTHETIC).unwrap();
    store.write("other", SYNTHETIC).unwrap();

    for _ in 0..2 {
        let result = command(binary, &directory)
            .args(["remove", "default"])
            .output()
            .unwrap();
        assert!(result.status.success());
        assert!(result.stdout.is_empty());
        assert!(result.stderr.is_empty());
    }

    assert_eq!(store.names().unwrap(), ["other"]);
    assert_eq!(&*store.read("other").unwrap(), SYNTHETIC);
}

#[test]
fn malformed_arguments_do_not_echo_values_and_help_still_works() {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let binary = Path::new(env!("CARGO_BIN_EXE_encrypt-secrets"));
    let result = command(binary, &store)
        .args(["put", "fixture", "SYNTHETIC_ARG_CANARY"])
        .output()
        .unwrap();

    assert_eq!(result.status.code(), Some(2));
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        b"encrypt-secrets: invalid arguments. Run --help for usage\n"
    );
    assert!(!store.exists());

    let result = command(binary, &store).arg("--help").output().unwrap();
    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert!(String::from_utf8(result.stdout)
        .unwrap()
        .contains("Usage: encrypt-secrets"));
}

#[test]
fn writes_set_readable_private_modes_under_a_restrictive_umask() {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    fs::create_dir(&store).unwrap();
    fs::set_permissions(&store, Permissions::from_mode(0o700)).unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_encrypt-secrets"));

    let mut writer = Command::new("/bin/sh")
        .args(["-c", "umask 0400 && exec \"$@\"", "encrypt-secrets-test"])
        .arg(binary)
        .arg("--store")
        .arg(&store)
        .args(["put", "fixture"])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writer.stdin.take().unwrap().write_all(SYNTHETIC).unwrap();
    let result = writer.wait_with_output().unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);

    let paths = fs::read_dir(&store)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(paths.len(), 2);
    for path in paths {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let result = command(binary, &store)
        .args(["get", "fixture"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(result.stdout, SYNTHETIC);
}

#[test]
fn migrates_the_default_directory_without_decrypting_or_overwriting() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("local-secret-store");
    let new = root.path().join("encrypt-secrets");
    let binary = Path::new(env!("CARGO_BIN_EXE_encrypt-secrets"));
    let store = encrypt_secrets::Store::new(old.clone());
    store.write("fixture", SYNTHETIC).unwrap();
    let key_before = fs::read(old.join("store.key")).unwrap();
    let run = |argument: &str| {
        Command::new(binary)
            .env_clear()
            .env("XDG_STATE_HOME", root.path())
            .arg(argument)
            .output()
            .unwrap()
    };

    assert_eq!(run("list").stdout, b"fixture\n");
    fs::create_dir(&new).unwrap();
    assert!(!run("list").status.success());
    assert!(!run("migrate-default").status.success());
    assert!(old.exists());
    fs::remove_dir(&new).unwrap();

    assert!(run("migrate-default").status.success());
    assert!(run("migrate-default").status.success());
    assert!(!old.exists());
    assert_eq!(fs::read(new.join("store.key")).unwrap(), key_before);
    assert_eq!(run("list").stdout, b"fixture\n");
    assert_eq!(
        &*encrypt_secrets::Store::new(new).read("fixture").unwrap(),
        SYNTHETIC
    );
}

#[test]
fn put_if_absent_preserves_an_existing_entry() {
    let root = tempfile::tempdir().unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_encrypt-secrets"));
    let directory = root.path().join("store");
    let store = encrypt_secrets::Store::new(directory.clone());
    for (bytes, success) in [(SYNTHETIC, true), (b"other".as_slice(), false)] {
        let mut child = command(binary, &directory)
            .args(["put", "--if-absent", "default"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(bytes).unwrap();
        let result = child.wait_with_output().unwrap();
        assert_eq!(result.status.success(), success);
        if !success {
            assert_eq!(
                result.stderr,
                b"encrypt-secrets: encrypted entry already exists\n"
            );
        }
    }
    assert_eq!(store.read("default").unwrap().as_slice(), SYNTHETIC);
}
