//! Shared checkpoints stay passive. Publication and replacement operate
//! on exclusive handles and must finish their WAL work before switching modes.
use crate::{
    ffi_output::c_str, store_publication as publication, store_rows::Text,
    store_statement_cache::Store,
};
use rusqlite::{Connection, ffi::*};
use std::{
    ffi::{CStr, CString, c_char, c_void},
    fs,
    ptr::{null, null_mut},
    thread::sleep,
    time::{Duration, Instant, SystemTime},
};
unsafe extern "C" {
    fn cbm_store_get_db(s: Store) -> *mut sqlite3;
    fn cbm_store_exec(s: Store, sql: Text) -> i32;
    fn store_set_error(s: Store, msg: Text);
    fn store_set_error_sqlite(s: Store, msg: Text);
    fn cbm_path_for_file_api(path: Text, out: *mut c_char, len: usize) -> bool;
    fn cbm_remove_db_sidecars(path: Text) -> i32;
    fn cbm_rename_replace(src: Text, dest: Text) -> i32;
    fn cbm_log(level: i32, msg: Text, ...);
}
unsafe fn borrowed(s: Store) -> Option<Connection> {
    // SAFETY: The handle outlives the wrapper, which never closes SQLite.
    unsafe {
        let db = cbm_store_get_db(s);
        if db.is_null() {
            return None;
        }
        Connection::from_handle(db).ok()
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_check_integrity(s: Store) -> bool {
    // SAFETY: The borrowed store remains live through the probes.
    unsafe { borrowed(s) }
        .is_some_and(|db| publication::integrity(&db, false, false).is_ok())
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_check_integrity_deep(s: Store) -> bool {
    // SAFETY: The borrowed store remains live through quick_check.
    unsafe { borrowed(s) }
        .is_some_and(|db| publication::integrity(&db, false, true).is_ok())
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_check_integrity_verdict(
    s: Store,
) -> i32 {
    // SAFETY: The borrowed store remains live through both checks.
    let Some(db) = (unsafe { borrowed(s) }) else {
        return publication::TRANSIENT;
    };
    publication::integrity(&db, true, true)
        .err()
        .unwrap_or_default()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_journal_size_limit(s: Store) -> i64 {
    // SAFETY: Read the per-connection setting on the supplied handle.
    unsafe { borrowed(s) }
        .and_then(|db| {
            db.query_row("PRAGMA journal_size_limit;", [], |r| r.get(0))
                .ok()
        })
        .unwrap_or(-1)
}
fn checkpoint(db: &Connection, mode: i32) -> (i32, i32, i32) {
    let (mut log, mut done) = (0, 0);
    // SAFETY: SQLite writes to the two stack counters, with no schema filter.
    let rc = unsafe {
        sqlite3_wal_checkpoint_v2(db.handle(), null(), mode, &mut log, &mut done)
    };
    (rc, log, done)
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_checkpoint(s: Store) -> i32 {
    // SAFETY: The caller retains the store. Log fields stay live for the call.
    unsafe {
        let Some(db) = borrowed(s) else { return -1 };
        let (rc, log, done) = checkpoint(&db, SQLITE_CHECKPOINT_PASSIVE);
        if rc != SQLITE_OK {
            store_set_error_sqlite(s, c_str(c"checkpoint"));
            return -1;
        }
        if log >= 262144 && done < log {
            let frames = CString::new(log.to_string()).unwrap_or_default();
            let copied = CString::new(done.to_string()).unwrap_or_default();
            cbm_log(2,c_str(c"store.wal.starving"),c_str(c"wal_frames"),c_str(&frames),c_str(c"checkpointed"),c_str(&copied),c_str(c"hint"),c_str(c"concurrent readers block the WAL reset — the -wal file keeps growing"),null::<c_char>());
        }
        cbm_store_exec(s, c_str(c"PRAGMA optimize;"))
    }
}
/// How long a publication waits for the readers of the index.
const READERS_WAIT: Duration = Duration::from_secs(10);

type Stamp = Option<(u64, SystemTime)>;

/// Size and time of the index and of its WAL. An empty WAL counts as none.
fn stamps(db: &Connection) -> [Stamp; 2] {
    let path = db.path().unwrap_or_default();
    [path.to_owned(), format!("{path}-wal")].map(|file| {
        let file = fs::metadata(file).ok().filter(|file| file.len() > 0)?;
        Some((file.len(), file.modified().ok()?))
    })
}

fn code(error: rusqlite::Error) -> i32 {
    error
        .sqlite_error()
        .map_or(SQLITE_ERROR, |e| e.extended_code & 0xff)
}

/// A number that changes if another connection writes. It also changes after a
/// failed switch of our own, so it says nothing from one attempt to the next.
fn data_version(db: &Connection) -> Result<i64, i32> {
    db.query_row("PRAGMA data_version;", [], |r| r.get(0))
        .map_err(code)
}

/// Whether another connection wrote between two attempts. A write changes the
/// WAL. The index also changes if a checkpoint copies the WAL, so it counts only
/// if there was nothing to copy. Our connection is open, so only another program
/// can empty the WAL, and it may have written before.
fn has_write(last: [Stamp; 2], now: [Stamp; 2]) -> bool {
    last[1] != now[1] || last[1].is_none() && last[0] != now[0]
}

/// Empty the WAL and leave WAL mode, or return SQLite's error code. A write by
/// another connection since the last attempt is an error, because the caller is
/// about to replace the file.
fn leave_wal(db: &Connection, last: &mut Option<[Stamp; 2]>) -> Result<(), i32> {
    let version = data_version(db)?;
    let now = stamps(db);
    if last.is_some_and(|last| has_write(last, now)) {
        return Err(SQLITE_ABORT);
    }
    #[cfg(test)]
    if let Some(step) = tests::BEFORE_CHECKPOINT.take() {
        step();
    }
    let (rc, log, done) = checkpoint(db, SQLITE_CHECKPOINT_TRUNCATE);
    *last = Some(stamps(db));
    if data_version(db)? != version {
        return Err(SQLITE_ABORT);
    }
    if rc != SQLITE_OK {
        return Err(rc);
    }
    if log >= 0 && done != log {
        return Err(SQLITE_ERROR);
    }
    let mode = db
        .query_row("PRAGMA journal_mode=DELETE;", [], |r| r.get::<_, String>(0))
        .map_err(code)?;
    if mode == "delete" {
        Ok(())
    } else {
        Err(SQLITE_ERROR)
    }
}

/// SQLite ignores the busy timeout for the switch out of WAL mode, and also
/// if a reader that closes the index runs a checkpoint of its own. So one
/// reader can refuse a single attempt. Try again every millisecond while
/// `wait` allows it.
fn prepare(db: &Connection, mut wait: impl FnMut() -> bool) -> i32 {
    let start = Instant::now();
    let mut last = None;
    loop {
        match leave_wal(db, &mut last) {
            Ok(()) => return 0,
            Err(SQLITE_BUSY) if start.elapsed() < READERS_WAIT && wait() => {
                sleep(Duration::from_millis(1));
            }
            Err(_) => return -1,
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_prepare_for_publish(s: Store) -> i32 {
    // SAFETY: The caller supplies the exclusive publishing connection.
    unsafe { borrowed(s) }
        .as_ref()
        .map_or(-1, |db| prepare(db, || false))
}
unsafe fn normalize(path: Text) -> Option<[c_char; 4096]> {
    let mut api = [0; 4096];
    // SAFETY: The path is terminated and the destination has the stated size.
    (!path.is_null()
        && unsafe { cbm_path_for_file_api(path, api.as_mut_ptr(), api.len()) })
    .then_some(api)
}
fn open(
    api: &[c_char; 4096],
    flags: i32,
    wait: bool,
) -> Result<Connection, i32> {
    let mut db = null_mut();
    // SAFETY: Only normalized paths reach here. A successful open transfers
    // ownership to rusqlite. Failed opens may still allocate a handle.
    unsafe {
        let rc = sqlite3_open_v2(api.as_ptr(), &mut db, flags, null());
        if rc != SQLITE_OK {
            sqlite3_close(db);
            return Err(rc);
        }
        if wait {
            sqlite3_busy_timeout(db, 10000);
        }
        Connection::from_handle_owned(db).map_err(|_| {
            sqlite3_close(db);
            SQLITE_ERROR
        })
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_prepare_path_for_replace(
    path: Text,
    stop: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    context: *mut c_void,
) -> i32 {
    // SAFETY: The path is borrowed until normalization completes.
    let Some(api) = (unsafe { normalize(path) }) else {
        return -1;
    };
    // With `stop`, all the waiting is in `prepare`, which asks it.
    let Ok(db) = open(&api, SQLITE_OPEN_READWRITE, stop.is_none()) else {
        return -1;
    };
    // SAFETY: The caller lends the context to `stop` for this call.
    let rc = prepare(&db, || stop.is_some_and(|stop| !unsafe { stop(context) }));
    if db.close().is_err() { -1 } else { rc }
}
fn backup(
    source: &Connection,
    dest: &Connection,
    check_finish: bool,
) -> Result<(), &'static CStr> {
    // SAFETY: Both handles remain live through the one-shot copy. Always finish
    // an initialized backup before closing either connection.
    unsafe {
        let main = c_str(c"main");
        let p = sqlite3_backup_init(dest.handle(), main, source.handle(), main);
        if p.is_null() {
            return Err(c"dump: backup init failed");
        }
        let step = sqlite3_backup_step(p, -1);
        let finish = sqlite3_backup_finish(p);
        if step != SQLITE_DONE || check_finish && finish != SQLITE_OK {
            return Err(c"dump: backup step failed");
        }
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_backup_path(
    source: Text,
    staging: Text,
) -> i32 {
    // SAFETY: The caller supplies two live path strings, with staging reserved
    // for this operation. Remove stale destination sidecars before opening.
    let (a, b) = unsafe {
        if source.is_null()
            || staging.is_null()
            || cbm_remove_db_sidecars(staging) != 0
        {
            return -1;
        }
        (normalize(source), normalize(staging))
    };
    let (Some(a), Some(b)) = (a, b) else {
        return -1;
    };
    let Ok(src) = open(&a, SQLITE_OPEN_READONLY, true) else {
        return -1;
    };
    let Ok(dst) = open(&b, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE, true)
    else {
        return -1;
    };
    let result = backup(&src, &dst, true);
    let closed = dst.close().is_ok() & src.close().is_ok();
    if closed && result.is_ok() { 0 } else { -1 }
}
fn seal(db: &Connection) -> Result<(), CString> {
    db.execute_batch("PRAGMA synchronous = FULL;")
        .map_err(|e| CString::new(format!("exec: {e}")).unwrap_or_default())?;
    let (rc, log, done) = checkpoint(db, SQLITE_CHECKPOINT_TRUNCATE);
    if rc != SQLITE_OK {
        // SAFETY: SQLite returns a static terminated description for every code.
        let msg =
            unsafe { CStr::from_ptr(sqlite3_errstr(rc)) }.to_string_lossy();
        return Err(CString::new(format!(
            "seal checkpoint: {msg} (log={log} checkpointed={done})"
        ))
        .unwrap_or_default());
    }
    publication::delete_mode(db).map_err(|op| {
        if op == c"seal journal_mode did not enter delete mode" {
            return op.to_owned();
        }
        // SAFETY: Copy SQLite's message before the connection can be reused.
        let msg = unsafe { CStr::from_ptr(sqlite3_errmsg(db.handle())) }
            .to_string_lossy();
        CString::new(format!("{}: {msg}", op.to_string_lossy()))
            .unwrap_or_default()
    })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_seal_for_atomic_publish(s: Store) -> i32 {
    // SAFETY: The handle owns the publishing connection and copies errors immediately.
    unsafe {
        let Some(db) = borrowed(s) else { return -1 };
        if let Err(msg) = seal(&db) {
            store_set_error(s, c_str(&msg));
            return -1;
        }
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_seal_existing_path_for_replace(
    path: Text,
) -> i32 {
    // SAFETY: Non-null path is terminated and remains live for normalization.
    let api = unsafe {
        if path.is_null() || *path == 0 {
            return -1;
        }
        normalize(path)
    };
    let Some(api) = api else { return -1 };
    let db = match open(&api, SQLITE_OPEN_READWRITE, true) {
        Ok(db) => db,
        Err(rc) => {
            return match rc & 255 {
                SQLITE_CORRUPT | SQLITE_NOTADB | SQLITE_FORMAT => -2,
                _ => -1,
            };
        }
    };
    if let Err(rc) = publication::quick(&db) {
        return rc;
    }
    if seal(&db).is_ok() { 0 } else { -1 }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_dump_to_file(s: Store, dest: Text) -> i32 {
    if s.is_null() || dest.is_null() {
        return -1;
    }
    // SAFETY: The caller retains the destination string and source handle.
    // Local paths are terminated and stay alive through close and rename.
    unsafe {
        let Some(src) = borrowed(s) else { return -1 };
        let bytes = CStr::from_ptr(dest).to_bytes();
        let mut tmp = bytes[..bytes.len().min(1023)].to_vec();
        if let Some(i) = tmp.iter().rposition(|b| *b == b'/') {
            let dir = CString::new(&tmp[..i]).unwrap_or_default();
            #[cfg(unix)]
            libc::mkdir(c_str(&dir), 0o755);
            #[cfg(windows)]
            libc::mkdir(c_str(&dir));
        }
        tmp.extend_from_slice(b".tmp");
        tmp.truncate(1023);
        let tmp = CString::new(tmp).unwrap_or_default();
        let tmp = c_str(&tmp);
        libc::unlink(tmp);
        let Some(api) = normalize(tmp) else {
            store_set_error(s, c_str(c"dump: cannot normalize temp file path"));
            return -1;
        };
        let Ok(dst) =
            open(&api, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE, false)
        else {
            store_set_error(s, c_str(c"dump: cannot open temp file"));
            return -1;
        };
        if let Err(msg) = backup(&src, &dst, false) {
            store_set_error(s, c_str(msg));
            drop(dst);
            libc::unlink(tmp);
            return -1;
        }
        let _ = dst.execute_batch("PRAGMA journal_mode = WAL;");
        drop(dst);
        cbm_remove_db_sidecars(dest);
        if cbm_rename_replace(tmp, dest) != 0 {
            store_set_error(s, c_str(c"dump: rename failed"));
            libc::unlink(tmp);
            return -1;
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, path::PathBuf};

    thread_local! {
        /// Runs once between the look at the files and the checkpoint.
        pub(super) static BEFORE_CHECKPOINT: Cell<Option<Box<dyn FnOnce()>>> =
            const { Cell::new(None) };
    }

    struct Index(PathBuf);
    impl Index {
        /// An index in WAL mode, as after a run that linked repositories.
        fn new(name: &str) -> Self {
            let name = format!("mori-readers-{name}-{}.db", std::process::id());
            let index = Self(std::env::temp_dir().join(name));
            index.remove();
            index
                .open()
                .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(a);")
                .unwrap();
            index
        }
        fn open(&self) -> Connection {
            Connection::open(&self.0).unwrap()
        }
        fn reader(&self) -> Connection {
            let db = self.open();
            db.query_row("SELECT count(*) FROM t", [], |_| Ok(()))
                .unwrap();
            db
        }
        fn state(&self) -> (String, i64) {
            let db = self.open();
            let one = |sql| db.query_row(sql, [], |r| r.get(0)).unwrap();
            let rows = db
                .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
                .unwrap();
            (one("PRAGMA journal_mode"), rows)
        }
        fn remove(&self) {
            for end in ["", "-wal", "-shm"] {
                let mut path = self.0.clone().into_os_string();
                path.push(end);
                let _ = fs::remove_file(path);
            }
        }
    }
    impl Drop for Index {
        fn drop(&mut self) {
            self.remove();
        }
    }

    #[test]
    fn a_publication_waits_until_the_reader_has_closed_the_index() {
        let index = Index::new("closes");
        let mut reader = Some(index.reader());
        let mut tries = 0;
        let rc = prepare(&index.open(), || {
            tries += 1;
            if tries == 5 {
                reader = None;
            }
            true
        });
        assert_eq!((rc, tries), (0, 5));
        assert_eq!(index.state(), ("delete".into(), 0));
    }

    #[test]
    fn a_write_during_the_wait_is_not_replaced() {
        // An open connection, and one in the middle of a read, which keeps an
        // earlier write in the WAL.
        for (read, earlier) in
            [("SELECT 1;", 0), ("BEGIN; SELECT count(*) FROM t;", 1)]
        {
            let index = Index::new("writes");
            let mut reader = Some(index.reader());
            reader.as_ref().unwrap().execute_batch(read).unwrap();
            let write = || {
                index
                    .open()
                    .execute("INSERT INTO t VALUES (1)", [])
                    .unwrap()
            };
            for _ in 0..earlier {
                write();
            }
            let db = index.open();
            db.busy_timeout(Duration::ZERO).unwrap();
            let mut tries = 0;
            let rc = prepare(&db, || {
                tries += 1;
                if tries == 3 {
                    write();
                    reader = None;
                }
                true
            });
            drop(db);
            assert_eq!((rc, tries), (-1, 3), "{read}");
            assert_eq!(index.state(), ("wal".into(), earlier + 1), "{read}");
        }
    }

    #[test]
    fn a_checkpoint_during_the_wait_is_not_a_write() {
        let index = Index::new("copied");
        let mut reader = Some(index.reader());
        let read = "BEGIN; SELECT count(*) FROM t;";
        reader.as_ref().unwrap().execute_batch(read).unwrap();
        let other = index.open();
        other.execute("INSERT INTO t VALUES (1)", []).unwrap();
        let db = index.open();
        db.busy_timeout(Duration::ZERO).unwrap();
        let old = stamps(&db);
        let mut tries = 0;
        let rc = prepare(&db, || {
            tries += 1;
            if tries == 3 {
                // Later than the time stamp of the new index.
                sleep(Duration::from_millis(20));
                reader = None;
                assert_eq!(checkpoint(&other, SQLITE_CHECKPOINT_PASSIVE).0, 0);
                assert_ne!(stamps(&db)[0], old[0]);
            }
            tries < 5
        });
        // The other connection is still open and refuses the switch.
        assert_eq!((rc, tries), (-1, 5));
        drop(other);
        assert_eq!(prepare(&db, || false), 0);
        drop(db);
        assert_eq!(index.state(), ("delete".into(), 1));
    }

    #[test]
    fn a_write_that_another_program_has_copied_is_not_replaced() {
        // With an earlier write in the WAL, only the WAL shows it. Without one,
        // only the index does.
        for earlier in [true, false] {
            let index = Index::new("truncated");
            let mut reader = Some(index.reader());
            let read = "BEGIN; SELECT count(*) FROM t;";
            reader.as_ref().unwrap().execute_batch(read).unwrap();
            let other = index.open();
            let write =
                || other.execute("INSERT INTO t VALUES (1)", []).unwrap();
            if earlier {
                write();
            }
            // The next write needs another file time.
            sleep(Duration::from_millis(20));
            let db = index.open();
            db.busy_timeout(Duration::ZERO).unwrap();
            let mut tries = 0;
            let rc = prepare(&db, || {
                tries += 1;
                if tries == 3 {
                    assert_eq!(stamps(&db)[1].is_some(), earlier);
                    reader = None;
                    write();
                    let mode = SQLITE_CHECKPOINT_TRUNCATE;
                    assert_eq!(checkpoint(&other, mode).0, 0);
                    assert_eq!(stamps(&db)[1], None);
                }
                tries < 5
            });
            assert_eq!((rc, tries), (-1, 3), "{earlier}");
        }
    }

    #[test]
    fn a_write_just_before_the_checkpoint_is_noticed() {
        // Without and with an earlier write in the WAL, and at the first and at
        // the second attempt.
        for (earlier, attempt) in [(false, 1), (true, 1), (false, 2), (true, 2)]
        {
            let index = Index::new("instant");
            let other = index.open();
            let write = "INSERT INTO t VALUES (1)";
            if earlier {
                other.execute(write, []).unwrap();
            } else {
                other.execute_batch("SELECT * FROM t").unwrap();
            }
            let db = index.open();
            db.busy_timeout(Duration::ZERO).unwrap();
            let mut last = None;
            if attempt == 2 {
                // The other connection is open and refuses the switch.
                assert_eq!(leave_wal(&db, &mut last), Err(SQLITE_BUSY));
            }
            BEFORE_CHECKPOINT.set(Some(Box::new(move || {
                other.execute(write, []).unwrap();
            })));
            let result = leave_wal(&db, &mut last);
            assert_eq!(result, Err(SQLITE_ABORT), "{earlier} {attempt}");
        }
    }

    unsafe extern "C" fn third(tries: *mut c_void) -> bool {
        // SAFETY: the test lends its counter.
        let tries = unsafe { &mut *tries.cast::<i32>() };
        *tries += 1;
        *tries == 3
    }

    #[test]
    fn the_wait_ends_when_the_run_is_cancelled() {
        let index = Index::new("cancelled");
        let path = CString::new(index.0.to_str().unwrap()).unwrap();
        let reader = index.reader();
        // An open connection, and then one in the middle of a read with a
        // later write in the WAL.
        for read in ["SELECT 1;", "BEGIN; SELECT count(*) FROM t;"] {
            reader.execute_batch(read).unwrap();
            index
                .open()
                .execute("INSERT INTO t VALUES (1)", [])
                .unwrap();
            let mut tries = 0;
            let start = Instant::now();
            // SAFETY: the path and the counter outlive the call.
            let rc = unsafe {
                cbm_store_prepare_path_for_replace(
                    c_str(&path),
                    Some(third),
                    (&raw mut tries).cast(),
                )
            };
            assert_eq!((rc, tries), (-1, 3));
            assert!(start.elapsed() < READERS_WAIT / 2);
        }
    }
}
