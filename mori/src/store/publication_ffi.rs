//! Shared checkpoints stay passive. Publication and replacement operate
//! on exclusive handles and must finish their WAL work before switching modes.
use crate::{
    ffi_output::c_str, store_publication as publication, store_rows::Text,
    store_statement_cache::Store,
};
use rusqlite::{Connection, ffi::*};
use std::{
    ffi::{CStr, CString, c_char},
    ptr::{null, null_mut},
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
fn prepare(db: &Connection) -> i32 {
    let (rc, log, done) = checkpoint(db, SQLITE_CHECKPOINT_TRUNCATE);
    if rc != SQLITE_OK || (log >= 0 && done != log) {
        return -1;
    }
    if db
        .query_row("PRAGMA journal_mode=DELETE;", [], |r| r.get::<_, String>(0))
        .is_ok_and(|s| s == "delete")
    {
        0
    } else {
        -1
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_prepare_for_publish(s: Store) -> i32 {
    // SAFETY: The caller supplies the exclusive publishing connection.
    unsafe { borrowed(s) }.as_ref().map_or(-1, prepare)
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
) -> i32 {
    // SAFETY: The path is borrowed until normalization completes.
    let Some(api) = (unsafe { normalize(path) }) else {
        return -1;
    };
    let Ok(db) = open(&api, SQLITE_OPEN_READWRITE, true) else {
        return -1;
    };
    let rc = prepare(&db);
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
