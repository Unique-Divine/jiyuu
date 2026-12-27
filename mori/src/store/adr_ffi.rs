//! C callers own the strings returned here and free them with libc.
use crate::{
    ffi_output::{c_str, lend, write, written},
    store_adr::*,
    store_adr_store as sidecar,
    store_param::Param,
};
use rusqlite::{
    Connection,
    ffi::{self, sqlite3},
};
use sidecar::Error;
use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::{self, null_mut},
};

type Text = *const c_char;
type Buffer = *mut c_char;
type Store = *mut c_void;
unsafe extern "C" {
    fn cbm_store_db_path(store: *const c_void) -> Text;
    fn cbm_store_get_db(store: Store) -> *mut sqlite3;
    fn store_adr_slot(store: Store) -> *mut *mut sqlite3;
    fn store_set_error(store: Store, msg: Text);
    fn store_set_error_sqlite_on(store: Store, db: *mut sqlite3, msg: Text);
    fn iso_now(buf: Buffer, len: usize);
    fn cbm_path_for_file_api(path: Text, out: Buffer, len: usize) -> bool;
    fn cbm_file_exists(path: Text) -> bool;
}

unsafe fn bytes<'a>(p: Text) -> Option<&'a [u8]> {
    // SAFETY: Non-null inputs are terminated strings borrowed for the call.
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p).to_bytes() })
}

fn duplicate(s: &[u8]) -> Buffer {
    // SAFETY: Allocate room for the terminator and copy from disjoint storage.
    unsafe {
        let p = libc::malloc(s.len() + 1).cast::<u8>();
        if !p.is_null() {
            ptr::copy_nonoverlapping(s.as_ptr(), p, s.len());
            p.add(s.len()).write(0);
            written(p, s.len() + 1)
        }
        p.cast()
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Sections {
    keys: [Buffer; 16],
    values: [Buffer; 16],
    count: i32,
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_adr_parse_sections(content: Text) -> Sections {
    let mut out = Sections::default();
    // SAFETY: Borrow the caller's document only while copying sections.
    let doc = unsafe { bytes(content) }.unwrap_or_default();
    for (i, (key, value)) in sections(doc).into_iter().enumerate() {
        out.keys[i] = duplicate(key);
        out.values[i] = duplicate(&value);
        out.count += 1;
    }
    out
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_adr_sections_free(s: *mut Sections) {
    // SAFETY: The caller returns the owned fields of a live sections value.
    unsafe {
        if let Some(s) = s.as_mut() {
            for i in 0..s.count as usize {
                libc::free(s.keys[i].cast());
                libc::free(s.values[i].cast())
            }
            write(s, Sections::default())
        }
    }
}

#[repr(C)]
struct NativeHeading {
    name: Text,
    len: i32,
    start: usize,
    body: usize,
    end: usize,
}
type Callback = unsafe extern "C" fn(*mut c_void, *const NativeHeading);
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_adr_scan_headings(
    content: Text,
    cb: Option<Callback>,
    ctx: *mut c_void,
) -> i32 {
    // SAFETY: The caller keeps content and ctx live for synchronous callbacks.
    unsafe {
        let Some(doc) = bytes(content) else { return 0 };
        let Some(cb) = cb else { return -1 };
        let Some(list) = headings(doc) else { return -1 };
        for h in list {
            cb(
                ctx,
                lend(&NativeHeading {
                    name: h.name.as_ptr().cast(),
                    len: h.name.len() as i32,
                    start: h.start,
                    body: h.body.start,
                    end: h.body.end,
                }),
            );
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_adr_splice_section(
    content: Text,
    name: Text,
    body: Text,
) -> Buffer {
    // SAFETY: All three strings are borrowed through the end of the splice.
    unsafe {
        let (Some(name), Some(body)) = (bytes(name), bytes(body)) else {
            return null_mut();
        };
        splice(bytes(content).unwrap_or_default(), name, body)
            .map_or(null_mut(), |v| duplicate(&v))
    }
}

unsafe fn report(out: Buffer, size: i32, msg: &[u8]) -> i32 {
    if size > 0 && !out.is_null() {
        let n = msg.len().min(size as usize - 1);
        // SAFETY: The caller supplies size writable bytes, including the trailing NUL.
        unsafe {
            ptr::copy_nonoverlapping(msg.as_ptr(), out.cast(), n);
            out.add(n).write(0);
            written(out, n + 1)
        }
    }
    -1
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_adr_check_structure(
    content: Text,
    out: Buffer,
    size: i32,
) -> i32 {
    // SAFETY: Caller supplies a borrowed document and a sized diagnostic buffer.
    unsafe {
        if headings(bytes(content).unwrap_or_default()).is_none() {
            report(out, size, sidecar::STRUCTURE.to_bytes())
        } else {
            0
        }
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_adr_validate_section_name(
    name: Text,
    out: Buffer,
    size: i32,
) -> i32 {
    // SAFETY: Caller supplies a borrowed name and a sized diagnostic buffer.
    unsafe {
        validate(bytes(name).unwrap_or_default())
            .map_or_else(|msg| report(out, size, &msg), |_| 0)
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_adr_validate_section_keys(
    keys: *const Text,
    count: i32,
    out: Buffer,
    size: i32,
) -> i32 {
    for i in 0..count {
        // SAFETY: keys has count borrowed names and out has size bytes.
        if keys.is_null()
            || unsafe {
                cbm_adr_validate_section_name(*keys.add(i as usize), out, size)
            } != 0
        {
            return -1;
        }
    }
    0
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct Adr {
    pub(crate) fields: [Buffer; 4],
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_adr_free(out: *mut Adr) {
    // SAFETY: The caller transfers ownership of all four allocations back.
    unsafe {
        if let Some(row) = out.as_mut() {
            for field in row.fields {
                libc::free(field.cast())
            }
            write(out, Adr::default());
        }
    }
}

fn now() -> CString {
    let mut buf = [0; 32];
    // SAFETY: iso_now writes a terminated timestamp within the given buffer.
    unsafe {
        iso_now(buf.as_mut_ptr(), buf.len());
        CStr::from_ptr(buf.as_ptr()).to_owned()
    }
}

unsafe fn status(s: Store, db: *mut sqlite3, err: Error) -> i32 {
    // SAFETY: The store copies the message before returning. The database
    // remains open until its SQLite diagnostic has been read.
    unsafe {
        match err {
            Error::Sql(op) => store_set_error_sqlite_on(s, db, c_str(op)),
            Error::Message(msg) => store_set_error(s, c_str(msg)),
            Error::Missing(msg) => {
                if let Some(msg) = msg {
                    store_set_error(s, c_str(msg))
                }
                return -2;
            }
            Error::TooLong(n) => {
                let msg = CString::new(format!(
                    "merged ADR exceeds 8000 chars ({n} chars)"
                ))
                .expect("decimal length");
                store_set_error(s, c_str(&msg));
            }
            Error::Failed => {}
        }
    }
    -1
}

unsafe fn path(s: Store, read: bool) -> Option<CString> {
    // SAFETY: The store owns db_path. Both path buffers are terminated
    // before handing them to the native file API.
    unsafe {
        let mut raw = bytes(cbm_store_db_path(s))?.to_vec();
        raw.extend(b".adr.db");
        if raw.len() >= 4096 {
            return None;
        }
        let raw = CString::new(raw).ok()?;
        let mut api = [0; 4096];
        if !cbm_path_for_file_api(c_str(&raw), api.as_mut_ptr(), api.len())
            || read && !cbm_file_exists(c_str(&raw))
        {
            return None;
        }
        Some(CStr::from_ptr(api.as_ptr()).to_owned())
    }
}

#[derive(PartialEq, Eq)]
enum Mode {
    Read,
    Write,
    Restore,
}

// No new graph connection. Disk reads without a cached writer open the
// sidecar read-only for this call and fall back until migration commits.
unsafe fn access(
    s: Store,
    mode: Mode,
    run: impl FnOnce(&Connection, &Connection) -> Result<(), Error>,
) -> i32 {
    // SAFETY: The store owns both cached handles. from_handle only borrows
    // them. A new sidecar is either closed here or transferred to adr_db.
    unsafe {
        let graph_ptr = cbm_store_get_db(s);
        if graph_ptr.is_null() {
            return -1;
        }
        let Ok(graph) = Connection::from_handle(graph_ptr) else {
            return -1;
        };
        let memory = cbm_store_db_path(s).is_null();
        if memory && mode == Mode::Restore {
            return 0;
        }
        let slot = store_adr_slot(s);
        let read = mode == Mode::Read;
        let mut db = if memory { graph_ptr } else { *slot };
        let mut temporary = null_mut();
        if db.is_null() {
            if let Some(api) = path(s, read) {
                let flags = if read {
                    ffi::SQLITE_OPEN_READONLY
                } else {
                    ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE
                };
                if ffi::sqlite3_open_v2(c_str(&api), &mut db, flags, ptr::null())
                    != ffi::SQLITE_OK
                {
                    let op = if read {
                        c"adr sidecar open (ro)"
                    } else {
                        c"adr sidecar open"
                    };
                    status(s, db, Error::Sql(op));
                    ffi::sqlite3_close(db);
                    return -1;
                }
                temporary = db;
            } else if read {
                db = graph_ptr
            } else {
                return status(
                    s,
                    db,
                    Error::Message(c"adr sidecar path too long"),
                );
            }
        }
        let result = (|| {
            let conn = Connection::from_handle(db).map_err(|_| Error::Failed)?;
            if !temporary.is_null() {
                let _ = conn.execute_batch("PRAGMA busy_timeout = 10000;");
                if read {
                    if !sidecar::migrated(&conn) {
                        db = graph_ptr;
                        return run(&graph, &graph);
                    }
                } else {
                    sidecar::initialize(&graph, &conn)?;
                    write(slot, db);
                    temporary = null_mut();
                }
            }
            run(&graph, &conn)
        })();
        let rc = result.map_or_else(|err| status(s, db, err), |_| 0);
        if !temporary.is_null() {
            ffi::sqlite3_close(temporary);
        }
        rc
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_adr_migrate_once(s: Store) -> i32 {
    // SAFETY: Caller retains the store while access initializes its sidecar.
    unsafe { access(s, Mode::Write, |_, _| Ok(())) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_adr_restore_from_graph_if_absent(
    s: Store,
) -> i32 {
    // SAFETY: Both handles belong to the live store for this operation.
    unsafe { access(s, Mode::Restore, sidecar::restore) }
}

unsafe fn param<'a>(s: Text) -> Param<'a> {
    // SAFETY: The call borrows terminated input strings until SQL completes.
    unsafe { bytes(s) }.map_or(Param::Null, Param::Text)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_adr_store(
    s: Store,
    project: Text,
    content: Text,
) -> i32 {
    // SAFETY: All inputs remain valid through the synchronous write.
    unsafe {
        access(s, Mode::Write, |_, db| {
            sidecar::save(db, param(project), param(content), now().as_bytes())
        })
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_adr_delete(
    s: Store,
    project: Text,
) -> i32 {
    // SAFETY: The project string and store outlive the statement.
    unsafe {
        access(s, Mode::Write, |_, db| sidecar::delete(db, param(project)))
    }
}

// Keep the copied row local until COMMIT succeeds. A failed allocation
// rolls back the write, and a failed COMMIT releases the pending copies.
struct OwnedAdr(Adr);
impl Drop for OwnedAdr {
    fn drop(&mut self) {
        // SAFETY: Until transfer, this guard owns all four allocations.
        unsafe { cbm_store_adr_free(&mut self.0) }
    }
}
fn copy(row: sidecar::Row) -> Result<OwnedAdr, Error> {
    let result = OwnedAdr(Adr {
        fields: row.map(|v| duplicate(v.as_bytes())),
    });
    if result.0.fields.contains(&null_mut()) {
        return Err(Error::Message(c"adr_get: failed to copy complete ADR"));
    }
    Ok(result)
}
unsafe fn output(out: *mut Adr, mut row: OwnedAdr) -> Result<(), Error> {
    // SAFETY: Transfer all fields to the caller's writable output slot.
    unsafe { write(out, std::mem::take(&mut row.0)) }
    Ok(())
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_adr_get(
    s: Store,
    project: Text,
    out: *mut Adr,
) -> i32 {
    if s.is_null() || project.is_null() || out.is_null() {
        return -1;
    }
    // SAFETY: The caller provides a writable row and borrowed store and key.
    unsafe {
        write(out, Adr::default());
        access(s, Mode::Read, |_, db| {
            output(out, copy(sidecar::read(db, param(project))?)?)
        })
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_adr_update_sections(
    s: Store,
    project: Text,
    keys: *const Text,
    values: *const Text,
    count: i32,
    out: *mut Adr,
) -> i32 {
    if project.is_null() || keys.is_null() || values.is_null() || out.is_null() {
        return -1;
    }
    // SAFETY: The arrays span count string pairs. The caller provides one
    // writable result and retains all inputs through the transaction.
    unsafe {
        let changes = (0..count).map(|i| {
            bytes(*keys.add(i as usize)).zip(bytes(*values.add(i as usize)))
        });
        access(s, Mode::Write, |_, db| {
            output(
                out,
                sidecar::update(db, param(project), changes, now, copy)?,
            )
        })
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
const _: () = assert!(size_of::<NativeHeading>() == 40);

#[cfg(all(test, feature = "c-backend"))]
#[path = "adr_test.rs"]
mod store_arch;
