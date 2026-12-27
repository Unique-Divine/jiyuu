//! The opaque store owns one primary SQLite connection and an optional ADR
//! sidecar. Raw slots are private to the bindings that borrow them.
use crate::{
    ffi_output::{c_str, write},
    store_handle as core,
    store_rows::Text,
    store_scalar_ffi,
    store_statement_cache::Store,
};
use rusqlite::{Connection, ffi::*};
use std::{
    ffi::{CStr, CString, c_char},
    ptr::{self, null, null_mut},
};
type Cancel = unsafe extern "C" fn(Store) -> bool;
type Callback = unsafe extern "C" fn(Store) -> i32;
unsafe extern "C" {
    fn sqlite3_close_v2(db: *mut sqlite3) -> i32;
    fn cbm_resolve_cache_dir() -> Text;
    fn cbm_safe_getenv(
        name: Text,
        buf: *mut c_char,
        len: usize,
        fallback: Text,
    ) -> Text;
    fn cbm_validate_project_name(p: Text) -> bool;
    fn cbm_path_for_file_api(path: Text, out: *mut c_char, len: usize) -> bool;
    fn cbm_file_exists(path: Text) -> bool;
    fn cbm_now_ms() -> u64;
    fn cbm_log(level: i32, msg: Text, ...);
    fn store_drop_statement_cache(p: Store);
    fn mori_fts_write(
        s: Store,
        db: *mut sqlite3,
        project: Text,
        after: i64,
        closure: bool,
        report: unsafe extern "C" fn(Store, Text, Text),
    ) -> i32;
    fn cbm_graph_mem_release(g: Store);
    fn cbm_graph_mem_acquire(
        db: *mut sqlite3,
        path: Text,
        version: Text,
    ) -> Store;
    fn cbm_graph_mem_type_mask(g: Store, types: *const Text, n: i32) -> u64;
    fn cbm_graph_mem_degree(g: Store, id: i64, inbound: bool, mask: u64) -> i32;
    fn cbm_store_generation(s: Store, out: *mut c_char, n: usize) -> i32;
}
struct Handle {
    db: *mut sqlite3,
    path: Option<CString>,
    error: [u8; 512],
    progress: Store,
    batch: Option<u64>,
    query: bool,
    tried: bool,
    graph: Store,
    mask: u64,
    edge: *mut sqlite3_stmt,
    cache: Store,
    adr: *mut sqlite3,
}
fn handle(s: Store) -> *mut Handle {
    s.cast()
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_get_db(s: Store) -> *mut sqlite3 {
    // SAFETY: The caller retains the opaque store through this borrow.
    if s.is_null() {
        null_mut()
    } else {
        unsafe { (*handle(s)).db }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_db_path(s: Store) -> Text {
    // SAFETY: The path belongs to the store until close.
    if s.is_null() {
        return null();
    }
    unsafe { (*handle(s)).path.as_deref().map_or(null(), c_str) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_error(s: Store) -> Text {
    // SAFETY: The buffer is initialized with zeroes and always terminated.
    if s.is_null() {
        return c_str(c"null store");
    }
    unsafe { (&raw const (*handle(s)).error).cast() }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn store_set_error(s: Store, msg: Text) {
    if s.is_null() || msg.is_null() {
        return;
    }
    // SAFETY: Copy up to 511 bytes into the fixed buffer and terminate it.
    unsafe {
        let n = CStr::from_ptr(msg).to_bytes().len().min(511);
        let p = (&raw mut (*handle(s)).error).cast::<c_char>();
        ptr::copy(msg, p, n);
        write(p.add(n), 0)
    }
}
unsafe extern "C" fn report(s: Store, op: Text, msg: Text) {
    // SAFETY: The callback supplies terminated strings valid until return.
    unsafe {
        let mut v = CStr::from_ptr(op).to_bytes().to_vec();
        v.extend_from_slice(b": ");
        v.extend_from_slice(if msg.is_null() {
            b"unknown"
        } else {
            CStr::from_ptr(msg).to_bytes()
        });
        v.push(0);
        store_set_error(s, v.as_ptr().cast())
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn store_set_error_sqlite_on(
    s: Store,
    db: *mut sqlite3,
    op: Text,
) {
    // SAFETY: SQLite owns this message through the immediate copy.
    unsafe { report(s, op, sqlite3_errmsg(db)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn store_set_error_sqlite(s: Store, op: Text) {
    // SAFETY: The error belongs to the store's primary connection.
    unsafe { store_set_error_sqlite_on(s, cbm_store_get_db(s), op) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_exec(s: Store, sql: Text) -> i32 {
    // SAFETY: The statement text is borrowed. SQLite transfers any error
    // string to this call, which copies it before sqlite3_free.
    unsafe {
        let db = cbm_store_get_db(s);
        if db.is_null() {
            return -1;
        }
        let mut msg = null_mut();
        if sqlite3_exec(db, sql, None, null_mut(), &mut msg) != SQLITE_OK {
            report(s, c_str(c"exec"), msg);
            sqlite3_free(msg.cast());
            return -1;
        }
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn store_edge_slot(s: Store) -> *mut *mut sqlite3_stmt {
    // SAFETY: The store retains this slot until close.
    unsafe { &raw mut (*handle(s)).edge }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn store_statement_cache(s: Store) -> *mut Store {
    // SAFETY: The store retains this slot until close.
    unsafe { &raw mut (*handle(s)).cache }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn store_adr_slot(s: Store) -> *mut *mut sqlite3 {
    // SAFETY: The store retains this slot until close.
    unsafe { &raw mut (*handle(s)).adr }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn store_progress_owner(s: Store) -> Store {
    // SAFETY: The handle is live during the owner check.
    unsafe { (*handle(s)).progress }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn store_progress_acquire(
    s: Store,
    p: Store,
    n: i32,
    f: Callback,
    ctx: Store,
) -> bool {
    // SAFETY: The owner retains its callback and context until release.
    unsafe {
        let db = cbm_store_get_db(s);
        if db.is_null() || p.is_null() || !store_progress_owner(s).is_null() {
            return false;
        }
        (*handle(s)).progress = p;
        sqlite3_progress_handler(db, n, Some(f), ctx);
        true
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn store_progress_release(s: Store, p: Store) -> bool {
    // SAFETY: Only the registered owner can unregister the callback.
    unsafe {
        let db = cbm_store_get_db(s);
        if db.is_null() || store_progress_owner(s) != p {
            return false;
        }
        sqlite3_progress_handler(db, 0, None, null_mut());
        (*handle(s)).progress = null_mut();
        true
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_read_batch_begin(s: Store) -> bool {
    // SAFETY: The store owns this connection and its transaction state.
    unsafe {
        let db = cbm_store_get_db(s);
        if db.is_null()
            || (*handle(s)).batch.is_some()
            || sqlite3_get_autocommit(db) == 0
        {
            return false;
        }
        if sqlite3_exec(
            db,
            c_str(c"BEGIN DEFERRED;"),
            None,
            null_mut(),
            null_mut(),
        ) != SQLITE_OK
        {
            return false;
        }
        (*handle(s)).batch = Some(cbm_now_ms());
        true
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_read_batch_end(s: Store) {
    // SAFETY: Only close the batch begun by this handle.
    unsafe {
        if s.is_null() || (*handle(s)).batch.take().is_none() {
            return;
        }
        let db = cbm_store_get_db(s);
        if !db.is_null() && sqlite3_get_autocommit(db) == 0 {
            sqlite3_exec(db, c_str(c"COMMIT;"), None, null_mut(), null_mut());
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_read_batch_expire_for_test(s: Store) {
    // SAFETY: The test owns the store while adjusting its clock.
    unsafe {
        if !s.is_null() && (*handle(s)).batch.is_some() {
            (*handle(s)).batch = Some(cbm_now_ms().saturating_sub(100))
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn read_batch_renew(s: Store) {
    // SAFETY: The caller retains the store until the cached read finishes.
    unsafe {
        if (*handle(s))
            .batch
            .is_some_and(|t| cbm_now_ms().wrapping_sub(t) >= 100)
        {
            cbm_store_read_batch_end(s);
            cbm_store_read_batch_begin(s);
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_close(s: Store) {
    if s.is_null() {
        return;
    }
    // SAFETY: Consume the single allocation from open. Drop all cached
    // statements before closing SQLite, then release the layer and sidecar.
    unsafe {
        cbm_store_read_batch_end(s);
        let h = Box::from_raw(handle(s));
        let flush = |db| {
            sqlite3_wal_checkpoint_v2(
                db,
                null(),
                SQLITE_CHECKPOINT_PASSIVE,
                null_mut(),
                null_mut(),
            );
        };
        if h.path.is_some() {
            flush(h.db)
        }
        sqlite3_finalize(h.edge);
        store_drop_statement_cache(h.cache);
        sqlite3_close_v2(h.db);
        cbm_graph_mem_release(h.graph);
        if !h.adr.is_null() {
            flush(h.adr);
            sqlite3_close_v2(h.adr);
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_resolve_mmap_size() -> i64 {
    let mut buf = [0; 64];
    // SAFETY: Both APIs use a bounded, terminated local buffer.
    unsafe {
        if cbm_safe_getenv(
            c_str(c"CBM_SQLITE_MMAP_SIZE"),
            buf.as_mut_ptr(),
            buf.len(),
            null(),
        )
        .is_null()
        {
            return 67108864;
        }
        let mut end = null_mut();
        let n = libc::strtoll(buf.as_ptr(), &mut end, 10);
        if end == buf.as_mut_ptr() || *end != 0 {
            67108864
        } else {
            n.max(0)
        }
    }
}
fn configure(
    db: &Connection,
    memory: bool,
    query: bool,
    wait: bool,
) -> rusqlite::Result<()> {
    db.busy_timeout(std::time::Duration::from_secs(if wait && !memory {
        10
    } else {
        0
    }))?;
    db.execute_batch("PRAGMA foreign_keys = ON;")?;
    db.execute_batch("PRAGMA temp_store = MEMORY;")?;
    if memory {
        return db.execute_batch("PRAGMA synchronous = OFF;");
    }
    if !query {
        db.execute_batch("PRAGMA journal_mode = WAL;")?;
        let _ = db.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
        db.execute_batch("PRAGMA synchronous = NORMAL;")?;
        db.execute_batch("PRAGMA journal_size_limit = 268435456;")?;
        db.execute_batch("PRAGMA cache_size = -65536;")?;
    }
    // SAFETY: This getter reads the optional process configuration.
    let n = unsafe { cbm_store_resolve_mmap_size() };
    db.execute_batch(&format!("PRAGMA mmap_size = {n};"))
}
#[cfg(any(
    feature = "native-engine-test-seams",
    all(test, feature = "c-backend")
))]
mod seam {
    use super::*;
    use std::sync::Mutex;
    type Hook = unsafe extern "C" fn(Store);
    static FIRST: Mutex<Option<(Hook, usize)>> = Mutex::new(None);
    #[unsafe(no_mangle)]
    pub(super) extern "C" fn cbm_store_query_first_access_hook_for_testing(
        cb: Option<Hook>,
        p: Store,
    ) {
        *FIRST.lock().unwrap_or_else(|e| e.into_inner()) =
            cb.map(|f| (f, p as usize));
    }
    pub fn run() {
        let hook = *FIRST.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: The test retains the hook context until all opens return.
        if let Some((cb, p)) = hook {
            unsafe { cb(p as Store) }
        }
    }
}
unsafe fn open_raw(path: Text, flags: i32) -> *mut sqlite3 {
    // SAFETY: The path remains live throughout open. Close partial handles.
    unsafe {
        let mut db = null_mut();
        if sqlite3_open_v2(path, &mut db, flags, null()) != SQLITE_OK {
            sqlite3_close(db);
            return null_mut();
        }
        db
    }
}
unsafe fn first_access(path: &CStr, wait: bool) -> *mut sqlite3 {
    // SAFETY: The original path and normalized buffer live through both
    // attempts. Trigger the first schema read while holding the SQLite mutex.
    unsafe {
        let mut api = [0; 4096];
        if !cbm_path_for_file_api(c_str(path), api.as_mut_ptr(), api.len()) {
            return null_mut();
        }
        let db = open_raw(api.as_ptr(), SQLITE_OPEN_READONLY);
        if !db.is_null() {
            if sqlite3_exec(
                db,
                c_str(c"SELECT 1 FROM sqlite_master LIMIT 1;"),
                None,
                null_mut(),
                null_mut(),
            ) == SQLITE_OK
            {
                return db;
            }
            sqlite3_close(db);
        }
        if !wait || !cbm_file_exists(c_str(path)) {
            return null_mut();
        }
        let Some(uri) = core::immutable(path.to_bytes()) else {
            return null_mut();
        };
        open_raw(c_str(&uri), SQLITE_OPEN_READONLY | SQLITE_OPEN_URI)
    }
}
unsafe fn open(
    path: Text,
    memory: bool,
    create: bool,
    query: bool,
    wait: bool,
) -> Store {
    if path.is_null() {
        return null_mut();
    }
    // SAFETY: The caller supplies a terminated path. A successful raw open
    // transfers to the handle only once configuration has succeeded.
    unsafe {
        let name = CStr::from_ptr(path);
        let db = if query {
            let lock = sqlite3_mutex_alloc(SQLITE_MUTEX_STATIC_APP1);
            if wait {
                sqlite3_mutex_enter(lock)
            } else if sqlite3_mutex_try(lock) != SQLITE_OK {
                return null_mut();
            }
            let db = first_access(name, wait);
            #[cfg(any(
                feature = "native-engine-test-seams",
                all(test, feature = "c-backend")
            ))]
            seam::run();
            sqlite3_mutex_leave(lock);
            db
        } else {
            let mut api = [0; 4096];
            let mut flags = SQLITE_OPEN_READWRITE;
            if create {
                flags |= SQLITE_OPEN_CREATE
            }
            if memory {
                flags |= SQLITE_OPEN_MEMORY;
                open_raw(path, flags)
            } else if cbm_path_for_file_api(path, api.as_mut_ptr(), api.len()) {
                open_raw(api.as_ptr(), flags)
            } else {
                return null_mut();
            }
        };
        if db.is_null() {
            return null_mut();
        }
        store_scalar_ffi::register(db);
        let ready = Connection::from_handle(db).is_ok_and(|conn| {
            if configure(&conn, memory, query, wait).is_err() {
                return false;
            }
            if query {
                return true;
            }
            match core::schema(&conn) {
                Ok(()) => true,
                Err("incompatible") => {
                    cbm_log(
                        2,
                        c_str(c"store.schema"),
                        c_str(c"result"),
                        c_str(c"incompatible"),
                        c_str(c"missing"),
                        c_str(c"edges.local_name_gen"),
                        null::<c_char>(),
                    );
                    false
                }
                Err(_) => false,
            }
        });
        if !ready {
            sqlite3_close(db);
            return null_mut();
        }
        Box::into_raw(Box::new(Handle {
            db,
            path: (!memory).then(|| name.to_owned()),
            error: [0; 512],
            progress: null_mut(),
            batch: None,
            query,
            tried: false,
            graph: null_mut(),
            mask: 0,
            edge: null_mut(),
            cache: null_mut(),
            adr: null_mut(),
        }))
        .cast()
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_open_memory() -> Store {
    // SAFETY: The in-memory filename has static lifetime.
    unsafe { open(c_str(c":memory:"), true, true, false, true) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_open(project: Text) -> Store {
    // SAFETY: The project and native directory strings remain live through
    // concatenation. The handle retains its own copy of the resulting path.
    unsafe {
        if project.is_null() || !cbm_validate_project_name(project) {
            return null_mut();
        }
        let mut root = cbm_resolve_cache_dir();
        if root.is_null() {
            #[cfg(not(windows))]
            {
                root = c_str(c"/tmp");
            }
            #[cfg(windows)]
            {
                root = libc::getenv(c_str(c"TEMP"));
                if root.is_null() {
                    root = libc::getenv(c_str(c"TMP"))
                }
                if root.is_null() {
                    root = c_str(c".")
                }
            }
        }
        let mut path = CStr::from_ptr(root).to_bytes().to_vec();
        path.push(b'/');
        path.extend_from_slice(CStr::from_ptr(project).to_bytes());
        path.extend_from_slice(b".db");
        path.truncate(1023);
        path.push(0);
        open(path.as_ptr().cast(), false, true, false, true)
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_open_path(path: Text) -> Store {
    // SAFETY: The caller lends the path through open.
    unsafe { open(path, false, true, false, true) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_open_path_existing(path: Text) -> Store {
    // SAFETY: The caller lends the path through open.
    unsafe { open(path, false, false, false, true) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_open_path_existing_nowait(path: Text) -> Store {
    // SAFETY: The caller lends the path through open.
    unsafe { open(path, false, false, false, false) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_open_path_query(path: Text) -> Store {
    // SAFETY: The caller lends the path through open.
    unsafe { open(path, false, false, true, true) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_open_path_query_nowait(path: Text) -> Store {
    // SAFETY: The caller lends the path through open.
    unsafe { open(path, false, false, true, false) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_begin(s: Store) -> i32 {
    // SAFETY: The caller retains the store for this transaction command.
    unsafe { cbm_store_exec(s, c_str(c"BEGIN IMMEDIATE;")) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_commit(s: Store) -> i32 {
    // SAFETY: The caller retains the store for this transaction command.
    unsafe { cbm_store_exec(s, c_str(c"COMMIT;")) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_rollback(s: Store) -> i32 {
    // SAFETY: The caller retains the store for this transaction command.
    unsafe { cbm_store_exec(s, c_str(c"ROLLBACK;")) }
}
unsafe fn sql(s: Store, text: &str) -> i32 {
    let Ok(sql) = CString::new(text) else {
        return -1;
    };
    // SAFETY: The SQL remains terminated for the duration of exec.
    unsafe { cbm_store_exec(s, c_str(&sql)) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_begin_bulk(s: Store) -> i32 {
    // SAFETY: The caller owns the write connection throughout.
    unsafe {
        if cbm_store_exec(s, c_str(c"PRAGMA synchronous = OFF;")) != 0 {
            return -1;
        }
        cbm_store_exec(s, c_str(c"PRAGMA cache_size = -65536;"))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_end_bulk(s: Store) -> i32 {
    // SAFETY: The caller retains the connection through restoration.
    unsafe {
        if cbm_store_exec(s, c_str(c"PRAGMA synchronous = NORMAL;")) != 0 {
            return -1;
        }
        cbm_store_exec(s, c_str(c"PRAGMA cache_size = -65536;"))
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_drop_indexes(s: Store) -> i32 {
    // SAFETY: The caller owns the write connection.
    unsafe { sql(s, core::DROP_INDEXES) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_create_indexes(s: Store) -> i32 {
    // SAFETY: The caller owns the write connection.
    unsafe { sql(s, core::INDEXES) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_set_format_version(s: Store, v: i32) -> i32 {
    // SAFETY: The caller owns the write connection. PRAGMA takes a literal.
    unsafe { sql(s, &format!("PRAGMA user_version = {v};")) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_get_format_version(
    s: Store,
    out: *mut i32,
) -> i32 {
    if s.is_null() || out.is_null() {
        return -1;
    }
    // SAFETY: The caller retains the store and supplies a writable integer.
    unsafe {
        write(out, 0);
        let Ok(db) = Connection::from_handle(cbm_store_get_db(s)) else {
            return -1;
        };
        let Ok(mut stmt) = db.prepare("PRAGMA user_version;") else {
            return -1;
        };
        write(out, stmt.query_row([], |r| r.get(0)).unwrap_or_default());
        0
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_edges_schema_current(s: Store) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: The probe borrows the store only until its statement is finalized.
    unsafe { Connection::from_handle(cbm_store_get_db(s)) }
        .is_ok_and(|db| core::edges_current(&db))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn iso_now(buf: *mut c_char, len: usize) {
    if buf.is_null() || len == 0 {
        return;
    }
    // SAFETY: The clock writes a valid UTC tm into local storage. Copy only
    // the number of bytes the caller can hold, reserving space for NUL.
    unsafe {
        write(buf, 0);
        let now = libc::time(null_mut());
        let mut t: libc::tm = std::mem::zeroed();
        #[cfg(unix)]
        if libc::gmtime_r(&now, &mut t).is_null() {
            return;
        }
        #[cfg(windows)]
        if libc::gmtime_s(&mut t, &now) != 0 {
            return;
        }
        let stamp = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            t.tm_year + 1900,
            t.tm_mon + 1,
            t.tm_mday,
            t.tm_hour,
            t.tm_min,
            t.tm_sec
        );
        if stamp.len() < len {
            ptr::copy_nonoverlapping(stamp.as_ptr().cast(), buf, stamp.len());
            write(buf.add(stamp.len()), 0)
        }
    }
}
struct Poll {
    check: Cancel,
    context: Store,
}
unsafe extern "C" fn poll(p: Store) -> i32 {
    // SAFETY: The refresh call keeps the callback and context live until release.
    unsafe {
        let state = &*p.cast::<Poll>();
        i32::from((state.check)(state.context))
    }
}
unsafe fn rebuild(s: Store, project: Text, after: i64, closure: bool) -> i32 {
    // SAFETY: The writer uses the caller's connection and borrows the project.
    unsafe {
        let db = cbm_store_get_db(s);
        if db.is_null() {
            return -1;
        }
        let mode = if closure || !project.is_null() {
            c"closure"
        } else {
            c"full"
        };
        cbm_log(
            1,
            c_str(c"store.fts_rebuild"),
            c_str(c"implementation"),
            c_str(c"rust"),
            c_str(c"mode"),
            c_str(mode),
            null::<c_char>(),
        );
        mori_fts_write(s, db, project, after, closure, report)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_fts_rebuild(
    s: Store,
    project: Text,
    after: i64,
) -> i32 {
    // SAFETY: Forward the borrowed store and optional project.
    unsafe { rebuild(s, project, after, false) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_fts_refresh_closure(
    s: Store,
    cancel: Option<Cancel>,
    context: Store,
) -> i32 {
    // SAFETY: The progress token has a stable stack address until release.
    unsafe {
        let Some(check) = cancel else {
            return rebuild(s, null(), 0, true);
        };
        if check(context) {
            return -3;
        }
        let mut state = Poll { check, context };
        let p = (&raw mut state).cast();
        if !store_progress_acquire(s, p, 1000, poll, p) {
            return -1;
        }
        let rc = rebuild(s, null(), 0, true);
        store_progress_release(s, p);
        if check(context) { -3 } else { rc }
    }
}
// The header and generation must come from the same read transaction.
unsafe fn file_state(db: *mut sqlite3) -> Option<String> {
    // SAFETY: The borrowed VFS file remains open until the store closes.
    unsafe {
        let mut file: *mut sqlite3_file = null_mut();
        if sqlite3_file_control(
            db,
            c_str(c"main"),
            SQLITE_FCNTL_FILE_POINTER,
            (&raw mut file).cast(),
        ) != SQLITE_OK
        {
            return None;
        }
        let read = file.as_ref()?.pMethods.as_ref()?.xRead?;
        let mut h = [0u8; 100];
        if read(file, h.as_mut_ptr().cast(), 100, 0) != SQLITE_OK
            || h[18] != 1
            || h[19] != 1
        {
            return None;
        }
        let change = u32::from_be_bytes(h[24..28].try_into().ok()?);
        let pages = u32::from_be_bytes(h[28..32].try_into().ok()?);
        Some(format!("c{change}.p{pages}"))
    }
}
unsafe extern "C" fn degree(
    ctx: *mut sqlite3_context,
    _: i32,
    args: *mut *mut sqlite3_value,
) {
    // SAFETY: Registration supplies the store and exactly two arguments.
    unsafe {
        let h = handle(sqlite3_user_data(ctx));
        sqlite3_result_int(
            ctx,
            cbm_graph_mem_degree(
                (*h).graph,
                sqlite3_value_int64(*args),
                sqlite3_value_int(*args.add(1)) != 0,
                (*h).mask,
            ),
        );
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn store_graph_mem(s: Store) -> Store {
    if s.is_null() {
        return null_mut();
    }
    // SAFETY: A query store pins the layer until close. The first real read
    // acquires the shared lock required by file_state before adjacency is read.
    unsafe {
        let h = handle(s);
        if (*h).tried {
            return (*h).graph;
        }
        (*h).tried = true;
        let path = cbm_store_db_path(s);
        if !(*h).query || path.is_null() {
            return null_mut();
        }
        let db = (*h).db;
        let own = sqlite3_get_autocommit(db) != 0;
        if own
            && sqlite3_exec(
                db,
                c_str(c"BEGIN DEFERRED;"),
                None,
                null_mut(),
                null_mut(),
            ) != SQLITE_OK
        {
            return null_mut();
        }
        let mut token = [0; 128];
        if cbm_store_generation(s, token.as_mut_ptr(), token.len()) == 0 {
            let generation = CStr::from_ptr(token.as_ptr());
            if generation != c"legacy"
                && let Some(state) = file_state(db)
            {
                let version = CString::new(format!(
                    "{}/{state}",
                    generation.to_string_lossy()
                ))
                .unwrap_or_default();
                (*h).graph = cbm_graph_mem_acquire(db, path, c_str(&version));
            }
        }
        if own {
            sqlite3_exec(db, c_str(c"COMMIT;"), None, null_mut(), null_mut());
        }
        let graph = (*h).graph;
        if graph.is_null() {
            return null_mut();
        }
        if sqlite3_create_function_v2(
            db,
            c_str(c"cbm_adj_degree"),
            2,
            SQLITE_UTF8 | SQLITE_DETERMINISTIC | SQLITE_DIRECTONLY,
            s,
            Some(degree),
            None,
            None,
            None,
        ) != SQLITE_OK
        {
            cbm_graph_mem_release(graph);
            (*h).graph = null_mut();
            return null_mut();
        }
        let names = [
            c"CALLS",
            c"USAGE",
            c"CALL_REFERENCE",
            c"INHERITS",
            c"IMPLEMENTS",
        ]
        .map(c_str);
        (*h).mask =
            cbm_graph_mem_type_mask(graph, names.as_ptr(), names.len() as i32);
        graph
    }
}

#[cfg(all(test, feature = "c-backend"))]
#[path = "pragmas_test.rs"]
mod store_pragmas;

#[cfg(all(test, feature = "c-backend"))]
#[path = "bulk_test.rs"]
mod store_bulk;

#[cfg(all(test, feature = "c-backend"))]
#[path = "checkpoint_test.rs"]
mod store_checkpoint;

#[cfg(all(test, feature = "c-backend"))]
#[path = "dump_verify_io_test.rs"]
mod dump_verify_io;

#[cfg(all(test, feature = "c-backend"))]
#[path = "index_format_test.rs"]
mod index_format;
