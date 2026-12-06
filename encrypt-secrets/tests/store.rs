use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::sync::{Arc, Barrier};

use encrypt_secrets::{Store, StoreError, MAX_SECRET_BYTES};

const SYNTHETIC: &[u8] = b"synthetic-test-credential";
const KEY: &str = "store.key";
const PRIMARY: &str = "5072696d617279.enc";
const SECONDARY: &str = "7365636f6e64617279.enc";

#[test]
fn round_trip_reopens_the_original_key_and_replaces_one_entry() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("nested/store");
    let store = Store::new(&path);
    assert!(matches!(
        store.read("Primary"),
        Err(StoreError::EntryMissing)
    ));
    assert_eq!(store.names().unwrap(), Vec::<String>::new());
    assert!(!path.exists());

    store.write("Primary", SYNTHETIC).unwrap();
    assert_eq!(&*Store::new(&path).read("Primary").unwrap(), SYNTHETIC);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for file in [KEY, PRIMARY] {
        assert_eq!(
            fs::metadata(path.join(file)).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!fs::read(path.join(file))
            .unwrap()
            .windows(SYNTHETIC.len())
            .any(|bytes| bytes == SYNTHETIC));
    }

    let old = fs::read(path.join(PRIMARY)).unwrap();
    store.write("Primary", SYNTHETIC).unwrap();
    assert_ne!(old, fs::read(path.join(PRIMARY)).unwrap());

    store.write("primary", b"case-distinct").unwrap();
    store.write("Primary", b"replacement").unwrap();
    assert_eq!(&*store.read("Primary").unwrap(), b"replacement");
    assert_eq!(&*store.read("primary").unwrap(), b"case-distinct");
    assert_eq!(store.names().unwrap(), ["Primary", "primary"]);
}

#[test]
fn missing_or_replaced_key_cannot_overwrite_existing_data() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("store");
    let store = Store::new(&path);
    store.write("Primary", SYNTHETIC).unwrap();
    let key_path = path.join(KEY);
    let entry_path = path.join(PRIMARY);
    let original_entry = fs::read(&entry_path).unwrap();
    let key_backup = root.path().join("key-backup");

    fs::rename(&key_path, &key_backup).unwrap();
    assert!(matches!(store.read("Primary"), Err(StoreError::KeyMissing)));
    assert!(matches!(
        store.write("Primary", b"x"),
        Err(StoreError::KeyMissing)
    ));
    assert!(matches!(
        store.write("secondary", b"x"),
        Err(StoreError::KeyMissing)
    ));
    assert!(!key_path.exists());

    let donor = root.path().join("donor");
    Store::new(&donor).write("Primary", b"other store").unwrap();
    fs::copy(donor.join(KEY), &key_path).unwrap();
    assert!(matches!(
        store.read("Primary"),
        Err(StoreError::InvalidEntry)
    ));
    assert!(matches!(
        store.write("Primary", b"x"),
        Err(StoreError::InvalidEntry)
    ));
    assert!(matches!(
        store.write("secondary", b"x"),
        Err(StoreError::InvalidEntry)
    ));
    assert_eq!(fs::read(&entry_path).unwrap(), original_entry);
    assert!(!path.join(SECONDARY).exists());

    fs::rename(&key_backup, &key_path).unwrap();
    assert_eq!(&*Store::new(&path).read("Primary").unwrap(), SYNTHETIC);
    fs::write(&key_path, b"too short").unwrap();
    assert!(matches!(store.read("Primary"), Err(StoreError::InvalidKey)));
    assert!(matches!(
        store.write("Primary", b"x"),
        Err(StoreError::InvalidKey)
    ));
    assert_eq!(fs::read(&entry_path).unwrap(), original_entry);
}

#[test]
fn authentication_detects_tampering_and_entry_swaps() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("store");
    let store = Store::new(&path);
    store.write("Primary", SYNTHETIC).unwrap();
    store.write("secondary", b"second").unwrap();

    let target = path.join(SECONDARY);
    fs::copy(path.join(PRIMARY), &target).unwrap();
    assert!(matches!(
        store.read("secondary"),
        Err(StoreError::InvalidEntry)
    ));
    let mut entry = fs::read(path.join(PRIMARY)).unwrap();
    let last = entry.len() - 1;
    entry[last] ^= 1;
    fs::write(path.join(PRIMARY), entry).unwrap();
    assert!(matches!(
        store.read("Primary"),
        Err(StoreError::InvalidEntry)
    ));
}

#[test]
fn rejects_unsafe_paths_permissions_and_oversized_input() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("store");
    let store = Store::new(&path);
    assert!(matches!(
        store.write("../other", SYNTHETIC),
        Err(StoreError::InvalidName)
    ));
    assert!(matches!(
        store.write("Primary", &vec![0; MAX_SECRET_BYTES + 1]),
        Err(StoreError::SecretTooLarge)
    ));
    assert!(!path.exists());
    store.write("Primary", SYNTHETIC).unwrap();
    assert!(matches!(
        store.write("Primary", &vec![0; MAX_SECRET_BYTES + 1]),
        Err(StoreError::SecretTooLarge)
    ));
    assert_eq!(&*store.read("Primary").unwrap(), SYNTHETIC);

    let original = path.join(PRIMARY);
    let other_file = root.path().join("outside");
    fs::rename(&original, &other_file).unwrap();
    let outside = fs::read(&other_file).unwrap();
    symlink(&other_file, &original).unwrap();
    assert!(matches!(store.read("Primary"), Err(StoreError::UnsafeFile)));
    assert!(matches!(
        store.write("Primary", b"x"),
        Err(StoreError::UnsafeFile)
    ));
    assert_eq!(fs::read(&other_file).unwrap(), outside);
    fs::remove_file(&original).unwrap();
    fs::rename(&other_file, &original).unwrap();

    fs::set_permissions(&original, Permissions::from_mode(0o640)).unwrap();
    assert!(matches!(store.read("Primary"), Err(StoreError::UnsafeFile)));
    fs::set_permissions(&original, Permissions::from_mode(0o600)).unwrap();
    let alias = root.path().join("link");
    symlink(&path, &alias).unwrap();
    assert!(matches!(
        Store::new(alias.join("")).read("Primary"),
        Err(StoreError::UnsafeDirectory)
    ));
    fs::set_permissions(&path, Permissions::from_mode(0o750)).unwrap();
    assert!(matches!(
        store.read("Primary"),
        Err(StoreError::UnsafeDirectory)
    ));
}

#[test]
fn concurrent_first_writes_share_one_key() {
    const WRITERS: usize = 12;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("store");
    let barrier = Arc::new(Barrier::new(WRITERS));
    std::thread::scope(|scope| {
        for id in 0..WRITERS {
            let barrier = barrier.clone();
            let path = &path;
            scope.spawn(move || {
                barrier.wait();
                Store::new(path)
                    .write(&format!("entry-{id}"), &id.to_le_bytes())
                    .unwrap();
            });
        }
    });
    let store = Store::new(&path);
    for id in 0..WRITERS {
        assert_eq!(
            &*store.read(&format!("entry-{id}")).unwrap(),
            &id.to_le_bytes()
        );
    }
    assert_eq!(fs::read_dir(path).unwrap().count(), WRITERS + 1);
}
#[test]
fn create_preserves_an_existing_entry() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().join("secrets"));
    store.create("profile", b"first").unwrap();
    assert!(matches!(
        store.create("profile", b"second"),
        Err(StoreError::EntryExists)
    ));
    assert_eq!(store.read("profile").unwrap().as_slice(), b"first");
}
