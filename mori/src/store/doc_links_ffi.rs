//! Unresolved document links use the same STORE allocation class as the
//! bounded preview. Only sample and preview copies use the fault seam.
use crate::{
    doc_links_preview::{
        PreviewRow, mori_doc_links_preview, mori_doc_links_table_state,
    },
    ffi_output::{c_str, write, written},
    store_doc_links as links,
    store_param::Param,
};
use rusqlite::{Connection, ffi::sqlite3};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, null_mut},
};
type Store = *mut c_void;
type Text = *const c_char;
const STORE: i32 = 10;
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Row {
    pub(crate) path: Text,
    pub(crate) line: i32,
    pub(crate) syntax: Text,
    pub(crate) raw: Text,
    pub(crate) reason: Text,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Reason {
    pub(crate) reason: Text,
    pub(crate) count: i32,
}
unsafe extern "C" {
    fn cbm_store_get_db(s: Store) -> *mut sqlite3;
    fn store_set_error(s: Store, msg: Text);
    fn store_set_error_sqlite(s: Store, msg: Text);
    fn cbm_mem_strdup(class: i32, p: Text) -> Text;
    fn cbm_alloc(class: i32, n: usize) -> *mut c_void;
    fn cbm_free(class: i32, p: *mut c_void);
}
#[cfg(feature = "native-engine-test-seams")]
mod seams {
    use std::sync::atomic::{
        AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed,
    };
    static REQUESTED: AtomicU64 = AtomicU64::new(0);
    static COPIED: AtomicU64 = AtomicU64::new(0);
    static FIELDS: AtomicU64 = AtomicU64::new(0);
    static MAX: AtomicU64 = AtomicU64::new(0);
    static COUNTDOWN: AtomicI32 = AtomicI32::new(-1);
    static FAILED: AtomicBool = AtomicBool::new(false);
    pub fn fail(n: usize) -> bool {
        REQUESTED.fetch_add(n as u64, Relaxed);
        MAX.fetch_max(n as u64, Relaxed);
        let mut left = COUNTDOWN.load(Relaxed);
        while left >= 0 {
            match COUNTDOWN.compare_exchange_weak(
                left,
                left - 1,
                Relaxed,
                Relaxed,
            ) {
                Ok(0) => {
                    FAILED.store(true, Relaxed);
                    return true;
                }
                Ok(_) => break,
                Err(current) => left = current,
            }
        }
        false
    }
    pub fn copied(n: usize) {
        FIELDS.fetch_add(1, Relaxed);
        COPIED.fetch_add(n as u64, Relaxed);
    }
    #[unsafe(no_mangle)]
    extern "C" fn cbm_store_doc_links_test_sample_stats_reset() {
        for counter in [&FIELDS, &COPIED, &REQUESTED, &MAX] {
            counter.store(0, Relaxed)
        }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_store_doc_links_test_sample_stats(
        out: *mut [u64; 4],
    ) {
        if !out.is_null() {
            // SAFETY: The native stats structure has four consecutive uint64_t fields.
            unsafe {
                crate::ffi_output::write(
                    out,
                    [&FIELDS, &COPIED, &REQUESTED, &MAX]
                        .map(|counter| counter.load(Relaxed)),
                )
            }
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn cbm_store_doc_links_test_fail_sample_alloc_after(n: i32) {
        FAILED.store(false, Relaxed);
        COUNTDOWN.store(n.max(-1), Relaxed)
    }
    #[unsafe(no_mangle)]
    extern "C" fn cbm_store_doc_links_test_sample_alloc_failed() -> bool {
        FAILED.load(Relaxed)
    }
}

unsafe extern "C" fn sample(p: *const c_void, len: usize) -> *mut c_char {
    let Some(n) = len.checked_add(1) else {
        return null_mut();
    };
    if len != 0 && p.is_null() {
        return null_mut();
    }
    #[cfg(feature = "native-engine-test-seams")]
    if seams::fail(n) {
        return null_mut();
    }
    // SAFETY: The preview lends len readable bytes. Reserve the terminator
    // separately and report the full initialized allocation.
    unsafe {
        let data = cbm_alloc(STORE, n).cast::<u8>();
        if data.is_null() {
            return null_mut();
        }
        if len > 0 {
            ptr::copy_nonoverlapping(p.cast(), data, len)
        }
        data.add(len).write(0);
        written(data, n);
        #[cfg(feature = "native-engine-test-seams")]
        seams::copied(n);
        data.cast()
    }
}
unsafe extern "C" fn report(s: Store, msg: Text, sqlite: bool) {
    // SAFETY: Preview supplies a live store and terminated diagnostic.
    unsafe {
        if sqlite {
            store_set_error_sqlite(s, msg)
        } else {
            store_set_error(s, msg)
        }
    }
}
pub(super) unsafe fn doc_links_table_state(s: Store) -> i32 {
    // SAFETY: The caller keeps the connection open during the probe.
    unsafe {
        let db = cbm_store_get_db(s);
        if db.is_null() {
            return -1;
        }
        mori_doc_links_table_state(db, s, report)
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_doc_links_preview(
    s: Store,
    project: Text,
    out: *mut *mut PreviewRow,
    count: *mut i32,
    present: *mut bool,
) -> i32 {
    // SAFETY: The preview borrows all inputs and initializes the supplied
    // result slots before reporting a successful page.
    unsafe {
        let rc = mori_doc_links_preview(
            cbm_store_get_db(s),
            project,
            out,
            count,
            present,
            sample,
            s,
            report,
        );
        if !out.is_null() && !count.is_null() {
            written(out, 1);
            written(count, 1);
            if !present.is_null() {
                written(present, 1)
            }
            if rc == 0 && !(*out).is_null() {
                written(*out, *count as usize)
            }
        }
        rc
    }
}
unsafe fn text<'a>(p: Text) -> Param<'a> {
    // SAFETY: All required keys are non-null; optional fields default to empty.
    if p.is_null() {
        Param::Text(b"")
    } else {
        Param::Text(unsafe { CStr::from_ptr(p) }.to_bytes())
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_doc_links_replace(
    s: Store,
    project: Text,
    rows: *const Row,
    count: i32,
) -> i32 {
    if project.is_null() || count < 0 || count > 0 && rows.is_null() {
        return -1;
    }
    // SAFETY: The caller retains count records and their strings until commit.
    unsafe {
        let db = cbm_store_get_db(s);
        if db.is_null() {
            return -1;
        }
        let Ok(db) = Connection::from_handle(db) else {
            return -1;
        };
        let input = (0..count).filter_map(|i| {
            let row = &*rows.add(i as usize);
            if row.path.is_null() || row.reason.is_null() {
                return None;
            }
            Some(links::Link {
                path: text(row.path),
                line: row.line,
                syntax: text(row.syntax),
                raw: text(row.raw),
                reason: text(row.reason),
            })
        });
        if let Err(op) = links::replace(&db, text(project), input, |op| {
            store_set_error_sqlite(s, c_str(op))
        }) {
            if !op.is_empty() {
                store_set_error_sqlite(s, c_str(op));
            }
            return -1;
        }
    }
    0
}

unsafe fn read(
    s: Store,
    project: Text,
    present: *mut bool,
    run: impl FnOnce(&Connection, Param) -> links::Result<()>,
) -> i32 {
    // SAFETY: The store and project are borrowed through the read. present
    // is either null or points to a writable bool.
    unsafe {
        if !present.is_null() {
            write(present, false)
        }
        if project.is_null() {
            return -1;
        }
        let state = doc_links_table_state(s);
        if state <= 0 {
            return state;
        }
        if !present.is_null() {
            write(present, true)
        }
        let Ok(db) = Connection::from_handle(cbm_store_get_db(s)) else {
            return -1;
        };
        if let Err(op) = run(&db, text(project)) {
            if !op.is_empty() {
                store_set_error_sqlite(s, c_str(op))
            }
            return -1;
        }
    }
    0
}
unsafe fn output(
    rows: Vec<links::Link<std::ffi::CString>>,
    samples: bool,
    out: *mut *mut Row,
    count: *mut i32,
) -> links::Result<()> {
    // SAFETY: Allocate a disjoint result, cleaning up the partial row before
    // exposing either output if a field copy fails.
    unsafe {
        let n = rows.len();
        let p = cbm_alloc(STORE, n.max(16) * size_of::<Row>()).cast::<Row>();
        if p.is_null() {
            return Err(c"");
        }
        let copy = |s: &CStr| {
            if samples {
                sample(c_str(s).cast(), s.to_bytes().len()).cast_const()
            } else {
                cbm_mem_strdup(STORE, c_str(s))
            }
        };
        for (i, r) in rows.into_iter().enumerate() {
            let row = Row {
                path: copy(&r.path),
                line: r.line,
                syntax: copy(&r.syntax),
                raw: copy(&r.raw),
                reason: copy(&r.reason),
            };
            write(p.add(i), row);
            if [row.path, row.syntax, row.raw, row.reason].contains(&ptr::null())
            {
                cbm_store_free_doc_links(p, i as i32 + 1);
                return Err(c"");
            }
        }
        write(out, p);
        write(count, n as i32)
    }
    Ok(())
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_store_doc_links_get(
    s: Store,
    project: Text,
    out: *mut *mut Row,
    count: *mut i32,
    present: *mut bool,
) -> i32 {
    if out.is_null() || count.is_null() {
        return -1;
    }
    // SAFETY: Both output slots belong to the caller. Only successful reads
    // replace the initial empty result with an owned array.
    unsafe {
        write(out, null_mut());
        write(count, 0);
        read(s, project, present, |db, key| {
            output(links::links(db, key, None)?, false, out, count)
        })
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_doc_links_summary(
    s: Store,
    project: Text,
    reasons: *mut *mut Reason,
    n: *mut i32,
    samples: *mut *mut Row,
    count: *mut i32,
    limit: i32,
    present: *mut bool,
) -> i32 {
    if reasons.is_null() || n.is_null() || samples.is_null() || count.is_null() {
        return -1;
    }
    // SAFETY: The four output slots are writable. Publish the reason list
    // only after all sample fields have been copied successfully.
    unsafe {
        write(reasons, null_mut());
        write(n, 0);
        write(samples, null_mut());
        write(count, 0);
        read(s, project, present, |db, key| {
            let rows = links::reasons(db, key)?;
            let p = cbm_alloc(STORE, rows.len().max(8) * size_of::<Reason>())
                .cast::<Reason>();
            if p.is_null() {
                return Err(c"");
            }
            for (i, (reason, total)) in rows.iter().enumerate() {
                let reason = cbm_mem_strdup(STORE, c_str(reason));
                if reason.is_null() {
                    cbm_store_free_doc_link_reasons(p, i as i32);
                    return Err(c"");
                }
                write(
                    p.add(i),
                    Reason {
                        reason,
                        count: *total,
                    },
                );
            }
            if limit > 0
                && let Err(err) = links::links(db, key, Some(limit))
                    .and_then(|rows| output(rows, true, samples, count))
            {
                cbm_store_free_doc_link_reasons(p, rows.len() as i32);
                return Err(err);
            }
            write(reasons, p);
            write(n, rows.len() as i32);
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_free_doc_links(
    rows: *mut Row,
    n: i32,
) {
    if rows.is_null() {
        return;
    }
    // SAFETY: The returned array and all non-null fields use class STORE.
    unsafe {
        for i in 0..n {
            let r = &*rows.add(i as usize);
            for v in [r.path, r.syntax, r.raw, r.reason] {
                cbm_free(STORE, v.cast_mut().cast())
            }
        }
        cbm_free(STORE, rows.cast())
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_store_free_doc_link_reasons(
    rows: *mut Reason,
    n: i32,
) {
    if rows.is_null() {
        return;
    }
    // SAFETY: The caller returns n initialized STORE-owned rows.
    unsafe {
        for i in 0..n {
            cbm_free(STORE, (*rows.add(i as usize)).reason.cast_mut().cast())
        }
        cbm_free(STORE, rows.cast())
    }
}
