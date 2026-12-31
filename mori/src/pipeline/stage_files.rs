//! Name, lock, create and sweep the private stage files beside a database.
//!
//! A stage is owned through an exclusive kernel lock on "<stage>.lock", held
//! from before the stage is visible until it is discarded or renamed into
//! place. The kernel releases the lock when its writer dies, so a sweep that
//! can take the lock has found an orphan. The lock sits on a sidecar because
//! flock on macOS conflicts with SQLite's byte locks on the same file.

const MARKER: &[u8] = b".stage.";
const RANDOM_LEN: usize = 6;
const LOCK: &[u8] = b".lock";
const TAILS: [&[u8]; 5] = [b"", b"-wal", b"-shm", b"-journal", LOCK];

fn is_separator(byte: u8) -> bool {
    byte == b'/' || cfg!(windows) && byte == b'\\'
}

/// Length of a stage's marker and random characters at the start of `tail`.
fn suffix_length(tail: &[u8]) -> Option<usize> {
    let random = tail.strip_prefix(MARKER)?.get(..RANDOM_LEN)?;
    random
        .iter()
        .all(u8::is_ascii_alphanumeric)
        .then_some(MARKER.len() + RANDOM_LEN)
}

/// The database a path was staged for, or the path itself.
///
/// Publication redirects a run's database to its stage, so an inner stage
/// would otherwise be named after the outer one.
fn root(path: &[u8]) -> &[u8] {
    let Some(split) = path.len().checked_sub(MARKER.len() + RANDOM_LEN) else {
        return path;
    };
    let (root, tail) = path.split_at(split);
    if root.is_empty() || suffix_length(tail).is_none() {
        path
    } else {
        root
    }
}

/// The stage that a directory entry belongs to, for any project's database.
fn entry_stage(name: &[u8]) -> Option<&[u8]> {
    let marker = name.windows(MARKER.len()).position(|part| part == MARKER)?;
    let end = marker + suffix_length(&name[marker..])?;
    TAILS.contains(&&name[end..]).then(|| &name[..end])
}

/// Split a path after its last separator.
fn split_directory(path: &[u8]) -> (&[u8], &[u8]) {
    let base = path
        .iter()
        .rposition(|&byte| is_separator(byte))
        .map_or(0, |separator| separator + 1);
    path.split_at(base)
}

#[cfg(feature = "native-engine-abi")]
mod native {
    use super::{
        LOCK, MARKER, RANDOM_LEN, TAILS, entry_stage, root, split_directory,
    };
    use crate::ffi_output;
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::ptr;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    const ABSENT: c_int = -2;
    const FAILED: c_int = -1;
    const INFO: c_int = 1;
    const WARN: c_int = 2;

    #[repr(C)]
    #[derive(Default)]
    struct PathInfo {
        regular: bool,
        directory: bool,
        symlink: bool,
        size: i64,
        mtime: i64,
    }

    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        fn cbm_lockfile_open(path: *const c_char, create: bool) -> c_int;
        fn cbm_lockfile_close(fd: c_int);
        fn cbm_stage_lock_probe(path: *const c_char, error: *mut c_int)
        -> c_int;
        fn cbm_stage_create_file(path: *const c_char) -> c_int;
        fn cbm_unlink(path: *const c_char) -> c_int;
        fn cbm_remove_db_sidecars(path: *const c_char) -> c_int;
        fn cbm_path_info_utf8(path: *const c_char, out: *mut PathInfo) -> c_int;
        fn cbm_secure_random(buffer: *mut c_void, length: usize) -> bool;
        fn cbm_opendir(path: *const c_char) -> *mut c_void;
        fn cbm_readdir(dir: *mut c_void) -> *const c_char;
        fn cbm_closedir(dir: *mut c_void);
        fn cbm_log(level: c_int, message: *const c_char, ...);
    }

    struct Owner {
        stage: CString,
        lock: c_int,
    }

    /// Locks held by this process, by stage path.
    static OWNERS: Mutex<Vec<Owner>> = Mutex::new(Vec::new());

    fn owners() -> MutexGuard<'static, Vec<Owner>> {
        OWNERS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with_tail(stage: &[u8], tail: &[u8]) -> CString {
        CString::new([stage, tail].concat())
            .expect("a C path holds no interior NUL")
    }

    fn status(ok: bool) -> c_int {
        if ok { 0 } else { FAILED }
    }

    fn path_info(path: &CStr) -> (c_int, PathInfo) {
        let mut info = PathInfo::default();
        // SAFETY: the path is terminated and info is writable.
        let rc = unsafe { cbm_path_info_utf8(path.as_ptr(), &mut info) };
        (rc, info)
    }

    fn hold(stage: &CStr) -> c_int {
        let sidecar = with_tail(stage.to_bytes(), LOCK);
        // SAFETY: the sidecar path is terminated.
        unsafe { cbm_lockfile_open(sidecar.as_ptr(), true) }
    }

    /// Release a lock and report whether its sidecar is gone.
    ///
    /// The unlink comes first. After the close, another process could lock
    /// the sidecar, and deleting it then would hide that process's lock.
    /// Windows cannot delete an open file, so there the close comes first and
    /// the delete fails if the sidecar has a new owner.
    fn drop_lock(stage: &CStr, lock: c_int) -> bool {
        let sidecar = with_tail(stage.to_bytes(), LOCK);
        // SAFETY: the path is terminated and this call consumes the lock.
        let unlink = || unsafe { cbm_unlink(sidecar.as_ptr()) };
        if cfg!(windows) {
            // SAFETY: as above.
            unsafe { cbm_lockfile_close(lock) };
            unlink();
            return path_info(&sidecar).0 == ABSENT;
        }
        let gone = unlink() == 0 || path_info(&sidecar).0 == ABSENT;
        // SAFETY: as above.
        unsafe { cbm_lockfile_close(lock) };
        gone
    }

    /// Release this process's lock. An unowned path is already released.
    fn release(stage: &CStr) -> bool {
        let owner = {
            let mut owners = owners();
            // The newest owner of a path is the one its caller created.
            owners
                .iter()
                .rposition(|owner| owner.stage.as_c_str() == stage)
                .map(|at| owners.remove(at))
        };
        owner.is_none_or(|owner| drop_lock(&owner.stage, owner.lock))
    }

    fn remove_files(stage: &CStr) -> bool {
        // SAFETY: the stage path is terminated.
        let removed = unsafe { cbm_unlink(stage.as_ptr()) } == 0
            || path_info(stage).0 == ABSENT;
        // SAFETY: as above. Sidecars go even when the stage could not.
        let sidecars = unsafe { cbm_remove_db_sidecars(stage.as_ptr()) } == 0;
        removed && sidecars
    }

    enum Attempt {
        Created(c_int),
        Collision,
        Stopped,
    }

    /// Create one candidate name. The lock comes before the visible file.
    fn attempt(
        stage: &CStr,
        frozen: bool,
        io_failed: &mut bool,
        after_created: Option<unsafe extern "C" fn()>,
    ) -> Attempt {
        let lock = hold(stage);
        if lock < 0 {
            *io_failed |= frozen;
            return if frozen {
                Attempt::Stopped
            } else {
                Attempt::Collision
            };
        }
        // SAFETY: the stage path is terminated.
        let created = unsafe { cbm_stage_create_file(stage.as_ptr()) };
        if created < 0 {
            let dropped = drop_lock(stage, lock);
            *io_failed |= frozen && !dropped;
            return if frozen && !dropped {
                Attempt::Stopped
            } else {
                Attempt::Collision
            };
        }
        if frozen && created > 0 {
            let removed = remove_files(stage);
            let dropped = drop_lock(stage, lock);
            *io_failed |= !(removed && dropped);
            return Attempt::Stopped;
        }
        if let Some(hook) = after_created {
            // SAFETY: the native test hook takes no arguments.
            unsafe { hook() };
        }
        Attempt::Created(lock)
    }

    const STAGE_CREATED: c_int = 0;
    const STAGE_STOPPED: c_int = 1;
    const STAGE_EXHAUSTED: c_int = 2;

    /// Create and lock a stage beside `final_path`. C frees `*stage`, which
    /// holds the last name tried after exhaustion.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_stage_create(
        final_path: *const c_char,
        frozen: bool,
        after_created: Option<unsafe extern "C" fn()>,
        io_failed: &mut bool,
        stage: &mut *mut c_char,
    ) -> c_int {
        const ALPHABET: &[u8] =
            b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        const WINDOWS_PATH_LIMIT: usize = 4096;

        // SAFETY: a non-null path is terminated for the duration of the call.
        let Some(path) = (unsafe { final_path.as_ref() })
            .map(|path| unsafe { CStr::from_ptr(path) }.to_bytes())
        else {
            return STAGE_STOPPED;
        };
        let mut name = [root(path), MARKER].concat();
        let random_at = name.len();
        if cfg!(windows) && random_at + RANDOM_LEN >= WINDOWS_PATH_LIMIT {
            return STAGE_STOPPED;
        }

        let mut result = STAGE_EXHAUSTED;
        for _ in 0..128 {
            let mut random = [0u8; RANDOM_LEN];
            // SAFETY: the buffer holds RANDOM_LEN writable bytes.
            if !unsafe {
                cbm_secure_random(random.as_mut_ptr().cast(), RANDOM_LEN)
            } {
                result = STAGE_STOPPED;
                break;
            }
            name.truncate(random_at);
            name.extend(
                random.map(|byte| ALPHABET[usize::from(byte) % ALPHABET.len()]),
            );
            let candidate = with_tail(&name, b"");
            match attempt(&candidate, frozen, io_failed, after_created) {
                Attempt::Created(lock) => {
                    owners().push(Owner {
                        stage: candidate,
                        lock,
                    });
                    result = STAGE_CREATED;
                    break;
                }
                Attempt::Collision => {}
                Attempt::Stopped => {
                    result = STAGE_STOPPED;
                    break;
                }
            }
        }
        if result != STAGE_STOPPED {
            // SAFETY: malloc returns room for the name and its terminator.
            unsafe {
                let out = libc::malloc(name.len() + 1).cast::<u8>();
                if out.is_null() {
                    std::alloc::handle_alloc_error(
                        std::alloc::Layout::array::<u8>(name.len() + 1)
                            .expect("path size"),
                    );
                }
                ptr::copy_nonoverlapping(name.as_ptr(), out, name.len());
                out.add(name.len()).write(0);
                ffi_output::written(out, name.len() + 1);
                *stage = out.cast();
            }
        }
        result
    }

    /// Borrow a nullable C path.
    unsafe fn stage_path<'a>(stage: *const c_char) -> Option<&'a CStr> {
        // SAFETY: the caller lends a terminated path or null.
        (!stage.is_null()).then(|| unsafe { CStr::from_ptr(stage) })
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_pipeline_stage_lock_hold(
        stage: *const c_char,
    ) -> c_int {
        // SAFETY: C lends a terminated path or null.
        unsafe { stage_path(stage) }.map_or(FAILED, hold)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_pipeline_stage_lock_drop(
        stage: *const c_char,
        lock: c_int,
    ) {
        // SAFETY: C lends a terminated path or null and gives up the lock.
        if let Some(stage) = unsafe { stage_path(stage) }
            && lock >= 0
        {
            drop_lock(stage, lock);
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_stage_root_length(
        path: *const c_char,
    ) -> usize {
        // SAFETY: C lends a terminated path.
        root(unsafe { CStr::from_ptr(path) }.to_bytes()).len()
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_stage_release(stage: *const c_char) -> c_int {
        // SAFETY: C lends a terminated path or null.
        status(unsafe { stage_path(stage) }.is_none_or(release))
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_stage_remove_files(
        stage: *const c_char,
    ) -> c_int {
        // SAFETY: C lends a terminated path or null.
        status(unsafe { stage_path(stage) }.is_none_or(remove_files))
    }

    /// Remove a stage's files, then release its lock.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_stage_discard(stage: *const c_char) -> c_int {
        // SAFETY: C lends a terminated path or null.
        status(unsafe { stage_path(stage) }.is_none_or(|stage| {
            let removed = remove_files(stage);
            release(stage) && removed
        }))
    }

    struct Directory(*mut c_void);

    impl Drop for Directory {
        fn drop(&mut self) {
            // SAFETY: this wrapper owns the open handle.
            unsafe { cbm_closedir(self.0) };
        }
    }

    /// A listed stage, and whether the listing showed more than its lock.
    struct Listed {
        name: Vec<u8>,
        has_data: bool,
    }

    /// List each stage in a directory once, however many files it has.
    fn stages_in(directory: &CStr) -> Vec<Listed> {
        // SAFETY: the directory path is terminated.
        let handle = unsafe { cbm_opendir(directory.as_ptr()) };
        if handle.is_null() {
            return Vec::new();
        }
        let directory = Directory(handle);
        let mut stages: Vec<Listed> = Vec::new();
        loop {
            // SAFETY: an entry starts with its terminated name, which lives
            // until the next read.
            let entry = unsafe { cbm_readdir(directory.0) };
            if entry.is_null() {
                return stages;
            }
            let name = unsafe { CStr::from_ptr(entry) }.to_bytes();
            let Some(stage) = entry_stage(name) else {
                continue;
            };
            let has_data = &name[stage.len()..] != LOCK;
            match stages.iter_mut().find(|known| known.name == stage) {
                Some(known) => known.has_data |= has_data,
                None => stages.push(Listed {
                    name: stage.to_vec(),
                    has_data,
                }),
            }
        }
    }

    fn sweep_stage(stage: &CStr, has_data: bool) {
        let sidecar = with_tail(stage.to_bytes(), LOCK);
        let mut error = 0;
        // SAFETY: the sidecar path is terminated and error is writable.
        let lock = unsafe { cbm_stage_lock_probe(sidecar.as_ptr(), &mut error) };
        if lock < 0 && error == libc::ENOENT && !has_data {
            // Another sweep removed the lock file listed here. Its writer may
            // be creating the stage under a new lock by now.
            return;
        }
        // A stage from before ownership has no lock file at all.
        if lock < 0 && error != libc::ENOENT {
            let live =
                [libc::EAGAIN, libc::EACCES, libc::EWOULDBLOCK].contains(&error);
            let errno = with_tail(error.to_string().as_bytes(), b"");
            // SAFETY: every logged value is terminated and the list ends in
            // null.
            unsafe {
                if live {
                    cbm_log(
                        INFO,
                        c"pipeline.stage".as_ptr(),
                        c"action".as_ptr(),
                        c"orphan_kept".as_ptr(),
                        c"reason".as_ptr(),
                        c"live_writer".as_ptr(),
                        c"path".as_ptr(),
                        stage.as_ptr(),
                        ptr::null::<c_char>(),
                    );
                } else {
                    cbm_log(
                        WARN,
                        c"pipeline.stage".as_ptr(),
                        c"action".as_ptr(),
                        c"orphan_kept".as_ptr(),
                        c"reason".as_ptr(),
                        c"lock_probe_failed".as_ptr(),
                        c"errno".as_ptr(),
                        errno.as_ptr(),
                        c"path".as_ptr(),
                        stage.as_ptr(),
                        ptr::null::<c_char>(),
                    );
                }
            }
            return;
        }
        let bytes: i64 = TAILS
            .iter()
            .filter(|&&tail| tail != LOCK)
            .map(|tail| path_info(&with_tail(stage.to_bytes(), tail)))
            .filter(|(rc, info)| *rc == 0 && info.regular)
            .map(|(_, info)| info.size)
            .sum();
        remove_files(stage);
        if lock >= 0 {
            drop_lock(stage, lock);
        }
        let bytes = with_tail(bytes.to_string().as_bytes(), b"");
        // SAFETY: every logged value is terminated and the list ends in null.
        unsafe {
            cbm_log(
                INFO,
                c"pipeline.stage".as_ptr(),
                c"action".as_ptr(),
                c"orphan_removed".as_ptr(),
                c"bytes".as_ptr(),
                bytes.as_ptr(),
                c"path".as_ptr(),
                stage.as_ptr(),
                ptr::null::<c_char>(),
            );
        }
    }

    /// Remove every dead writer's stage beside `final_path`.
    ///
    /// The directory can hold several projects. A killed run would otherwise
    /// keep its stage until its own project is indexed again.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_stage_sweep(final_path: *const c_char) {
        // SAFETY: C lends a terminated path.
        let path = unsafe { CStr::from_ptr(final_path) }.to_bytes();
        let (directory, base) = split_directory(path);
        if base.is_empty() {
            return;
        }
        let listed = if directory.is_empty() {
            b".".as_slice()
        } else {
            directory
        };
        for stage in stages_in(&with_tail(listed, b"")) {
            sweep_stage(&with_tail(directory, &stage.name), stage.has_data);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_are_named_after_the_live_database() {
        for (path, expected) in [
            ("/c/a.db", "/c/a.db"),
            ("/c/a.db.stage.aB3xyZ", "/c/a.db"),
            ("/c/a.db.stage.aB3xy", "/c/a.db.stage.aB3xy"),
            ("/c/a.db.stage.aB3xyZ0", "/c/a.db.stage.aB3xyZ0"),
            ("/c/a.db.stage.aB3x_Z", "/c/a.db.stage.aB3x_Z"),
            ("/c/a.db.stage.aB/xyZ", "/c/a.db.stage.aB/xyZ"),
            ("/c/x.stage.y.db", "/c/x.stage.y.db"),
            (r"/c/a.db.stage.aB\xyZ", r"/c/a.db.stage.aB\xyZ"),
            ("/c/a.db.stage.aB3xyZ.stage.aB3xyZ", "/c/a.db.stage.aB3xyZ"),
            ("a.db", "a.db"),
            (".stage.aB3xyZ", ".stage.aB3xyZ"),
            ("/.stage.aB3xyZ", "/"),
            ("", ""),
        ] {
            assert_eq!(root(path.as_bytes()), expected.as_bytes(), "{path}");
        }
        // Paths are bytes. A stray UTF-8 byte is not a stage character.
        let path = b"/c/\xc3\xa9.db.stage.aB3xy\xc3";
        assert_eq!(root(path), path);
    }

    #[test]
    fn sweeps_recognize_only_whole_stage_names() {
        for tail in ["", "-wal", "-shm", "-journal", ".lock"] {
            assert_eq!(
                entry_stage(format!("a.db.stage.aB3xyZ{tail}").as_bytes()),
                Some(b"a.db.stage.aB3xyZ".as_slice()),
                "{tail}"
            );
        }
        for name in [
            "a.db",
            "a.db-wal",
            "a.db.corrupt",
            "a.db.stage.aB3xy",
            "a.db.stage.aB3xyZ0",
            "a.db.stage.aB3x_Z",
            "a.db.stage.aB3xyZ.bak",
            "a.db.stage.aB3xyZ-wal2",
            "a.db.stage.12345.1",
            "x.stage.y.db.stage.aB3xyZ",
        ] {
            assert_eq!(entry_stage(name.as_bytes()), None, "{name}");
        }
    }

    #[test]
    fn directories_keep_their_separator() {
        let split = |path: &'static str| {
            let (directory, base) = split_directory(path.as_bytes());
            (directory, base)
        };
        assert_eq!(split("/c/a.db"), (&b"/c/"[..], &b"a.db"[..]));
        assert_eq!(split("a.db"), (&b""[..], &b"a.db"[..]));
        assert_eq!(split("/c/"), (&b"/c/"[..], &b""[..]));
    }
}
