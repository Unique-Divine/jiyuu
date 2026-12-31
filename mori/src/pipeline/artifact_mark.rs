//! A local note that the shared index in the checkout describes the index of
//! this machine. It lies beside the index as `<index>.shared` and has three
//! lines: the index file, the decision record and the two shared files.
//! Without a readable note that fits, Mori exports.

use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

fn hash<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    format!("{:x}", hash.finalize())
}

fn beside(database: &Path, suffix: &str) -> PathBuf {
    let mut path = OsString::from(database);
    path.push(suffix);
    path.into()
}

/// Every write changes the time of the index, also one from the link step of
/// another repository. A run that finds nothing to do does not write. While
/// something reads the index, SQLite can keep a write in the `-wal` file, and
/// then the time says nothing.
fn index(database: &Path) -> Option<String> {
    if fs::metadata(beside(database, "-wal")).is_ok_and(|log| log.len() > 0) {
        return None;
    }
    let file = fs::metadata(database).ok()?;
    let time = file.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!("{} {}", file.len(), time.as_nanos()))
}

/// The first two lines. `record` is empty if there is no decision record.
fn local(database: &Path, record: &[&[u8]]) -> Option<String> {
    let record = hash(record.iter().copied());
    Some(format!("{}\n{record}\n", index(database)?))
}

fn shared(files: [&Path; 2]) -> Option<String> {
    let [graph, description] = files.map(|file| fs::read(file).ok());
    Some(hash([graph?.as_slice(), description?.as_slice()]))
}

fn note(database: &Path) -> PathBuf {
    beside(database, ".shared")
}

fn matches(database: &Path, record: &[&[u8]], files: [&Path; 2]) -> bool {
    let Ok(stored) = fs::read_to_string(note(database)) else {
        return false;
    };
    // The shared files can be large, so they come last.
    local(database, record)
        .and_then(|local| stored.strip_prefix(&local))
        .is_some_and(|rest| shared(files).as_deref() == Some(rest))
}

/// `local` is from before the export, so a later change is not missed.
fn write(database: &Path, local: &str, files: [&Path; 2]) {
    if let Some(shared) = shared(files) {
        let _ = fs::write(note(database), format!("{local}{shared}"));
    }
}

/// The index file was replaced, and the shared files still describe it. The
/// other lines stay, so a decision record that changed meanwhile is seen.
fn index_moved(database: &Path) {
    let note = note(database);
    let stored = fs::read_to_string(&note).ok();
    let rest = stored.as_deref().and_then(|text| text.split_once('\n'));
    if let (Some((_, rest)), Some(index)) = (rest, index(database)) {
        let _ = fs::write(note, format!("{index}\n{rest}"));
    }
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use crate::settings::ffi::path;
    use std::ffi::{CStr, CString, c_char};
    use std::path::Path;
    use std::ptr::null_mut;

    type Text = *const c_char;

    #[repr(C)]
    struct Shared {
        database: Text,
        graph: Text,
        description: Text,
        /// The text and the two times of the decision record, or null.
        record: [Text; 3],
    }

    /// Runs `with` on the paths and the decision record.
    ///
    /// # Safety
    /// `shared` and its texts are live, and the paths are not null.
    unsafe fn with<T>(
        shared: *const Shared,
        with: impl FnOnce(&Path, &[&[u8]], [&Path; 2]) -> T,
    ) -> Option<T> {
        // SAFETY: the caller upholds it.
        unsafe {
            let shared = &*shared;
            let text = |text| CStr::from_ptr(text);
            let record: Vec<_> = shared
                .record
                .iter()
                .filter(|field| !field.is_null())
                .map(|field| text(*field).to_bytes())
                .collect();
            Some(with(
                path(text(shared.database))?,
                &record,
                [path(text(shared.graph))?, path(text(shared.description))?],
            ))
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_shared_matches(shared: *const Shared) -> bool {
        // SAFETY: C lends the texts for this call.
        unsafe { with(shared, super::matches) }.unwrap_or(false)
    }

    /// The state of the index, for `cbm_rust_shared_write`, which frees it.
    /// Null if the index cannot be read.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_shared_local(
        shared: *const Shared,
    ) -> *mut c_char {
        // SAFETY: C lends the texts for this call.
        unsafe {
            with(shared, |database, record, _| super::local(database, record))
        }
        .flatten()
        .and_then(|local| CString::new(local).ok())
        .map_or(null_mut(), CString::into_raw)
    }

    /// Notes that the shared files describe the state `local`, unless `done`
    /// is false. `local` can be null.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_shared_write(
        shared: *const Shared,
        local: *mut c_char,
        done: bool,
    ) {
        if local.is_null() {
            return;
        }
        // SAFETY: `local` is from `cbm_rust_shared_local`, and C lends the
        // texts for this call.
        unsafe {
            let local = CString::from_raw(local);
            if let (true, Ok(local)) = (done, local.to_str()) {
                with(shared, |database, _, files| {
                    super::write(database, local, files)
                });
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_shared_index_moved(database: Text) {
        // SAFETY: C lends the terminated path for this call.
        if let Some(database) = path(unsafe { CStr::from_ptr(database) }) {
            super::index_moved(database);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_fits_until_a_part_changes() {
        let name = format!("mori-artifact-mark-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let [db, graph, about] =
            ["x.db", "graph", "about"].map(|name| folder.join(name));
        for file in [&db, &graph, &about] {
            fs::write(file, "one").unwrap();
        }
        let files = [graph.as_path(), about.as_path()];
        let record: &[&[u8]] = &[b"text", b"then", b"now"];
        let fits = |record| matches(&db, record, files);
        let mark = || write(&db, &local(&db, record).unwrap(), files);

        assert!(!fits(record), "there is no note yet");
        mark();
        assert!(fits(record));
        assert!(!fits(&[]));
        assert!(!fits(&[b"text", b"then", b"later"]));

        // Each shared file, also if both have swapped what they hold.
        for file in files {
            fs::write(file, "two").unwrap();
            assert!(!fits(record));
            fs::write(file, "one").unwrap();
            assert!(fits(record));
        }

        // A write that is still in the log of the index.
        let log = beside(&db, "-wal");
        fs::write(&log, "").unwrap();
        assert!(fits(record));
        fs::write(&log, "links").unwrap();
        assert!(!fits(record));
        assert!(local(&db, record).is_none());
        fs::remove_file(log).unwrap();
        assert!(fits(record));

        // A write to the index after its state was taken.
        let before = local(&db, record).unwrap();
        fs::write(&db, "longer").unwrap();
        write(&db, &before, files);
        assert!(!fits(record));
        // The index moved, and the decision record too: only one is accepted.
        index_moved(&db);
        assert!(fits(record));
        assert!(!fits(&[b"new", b"then", b"now"]));

        for broken in ["", "\n", "1 2\n"] {
            fs::write(note(&db), broken).unwrap();
            assert!(!fits(record));
            index_moved(&db);
            assert!(!fits(record));
        }
        mark();
        fs::remove_file(&about).unwrap();
        assert!(!fits(record));
        fs::remove_dir_all(folder).unwrap();
    }
}
