//! Whether a repair changes the calls of the files that it reads again.
//!
//! The vector of a function also holds the names of its callers and callees. A
//! file without a definition of its own can change them, such as a Go file with
//! only `var ( ... )` or a script that only calls. Nothing else of a call
//! counts, such as its confidence.

use crate::delta_rows::{CHUNK, bind, placeholders};
use rusqlite::{Connection, Result, params_from_iter};

/// Callers in the files with what they call, by qualified name.
type Calls = Vec<(Vec<u8>, Vec<u8>)>;

fn calls(db: &Connection, project: &[u8], paths: &[&[u8]]) -> Result<Calls> {
    let mut found = Calls::new();
    for chunk in paths.chunks(CHUNK) {
        // CROSS JOIN makes SQLite start at the nodes of the files.
        let mut query = db.prepare(&format!(
            "SELECT src.qualified_name, tgt.qualified_name FROM nodes src \
             CROSS JOIN edges e ON e.source_id = src.id AND e.type = 'CALLS' \
             CROSS JOIN nodes tgt ON tgt.id = e.target_id \
             WHERE src.project = ?1 AND src.file_path IN ({})",
            placeholders(chunk.len())
        ))?;
        let mut rows = query.query(params_from_iter(bind(project, chunk)))?;
        while let Some(row) = rows.next()? {
            let text = |at| -> Result<Vec<u8>> {
                Ok(row.get_ref(at)?.as_bytes_or_null()?.unwrap_or(b"").to_vec())
            };
            found.push((text(0)?, text(1)?));
        }
    }
    found.sort_unstable();
    Ok(found)
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Calls, calls};
    use crate::delta_rows_ffi::{FAILED, Store, bytes, connection, list};
    use std::ffi::{c_char, c_int};
    use std::ptr::null_mut;

    /// The calls of the files before the repair.
    struct RepairCalls {
        project: Vec<u8>,
        paths: Vec<Vec<u8>>,
        before: Calls,
    }

    /// Returns null if the index cannot be read.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_repair_calls(
        store: Store,
        project: *const c_char,
        paths: *const *const c_char,
        count: c_int,
    ) -> *mut RepairCalls {
        // SAFETY: C lends the store and all strings for this call.
        unsafe {
            let project = bytes(project);
            let paths = list(paths, count.max(0) as usize);
            let before = connection(store)
                .and_then(|db| calls(&db, project, &paths).ok());
            before.map_or(null_mut(), |before| {
                Box::into_raw(Box::new(RepairCalls {
                    project: project.to_vec(),
                    paths: paths.iter().map(|path| path.to_vec()).collect(),
                    before,
                }))
            })
        }
    }

    /// 1 if the files have other calls now, 0 if not, -1 on an error.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_repair_calls_changed(
        kept: &RepairCalls,
        store: Store,
    ) -> c_int {
        let paths: Vec<_> = kept.paths.iter().map(Vec::as_slice).collect();
        // SAFETY: C lends the store for this call.
        unsafe { connection(store) }
            .and_then(|db| calls(&db, &kept.project, &paths).ok())
            .map_or(FAILED, |now| c_int::from(now != kept.before))
    }

    /// # Safety
    /// `kept` is null or from `cbm_rust_repair_calls`.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_repair_calls_free(kept: *mut RepairCalls) {
        if !kept.is_null() {
            // SAFETY: the caller upholds it.
            drop(unsafe { Box::from_raw(kept) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_calls_from_the_files_count() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE nodes (id INTEGER PRIMARY KEY, project, \
                qualified_name, file_path);
             CREATE TABLE edges (source_id, target_id, type);
             INSERT INTO nodes VALUES (1, 'p', 'a', 'a.go'),
                (2, 'p', 'get', 't.go'), (3, 'p', 'both', 't.go'),
                (4, 'q', 'a', 'a.go');
             INSERT INTO edges (source_id, target_id, type) VALUES
                (1, 3, 'CALLS'), (1, 2, 'CALLS'), (1, 2, 'USAGE'),
                (2, 3, 'CALLS'), (4, 2, 'CALLS');",
        )
        .unwrap();
        let of = |paths: &[&[u8]]| calls(&db, b"p", paths).unwrap();
        let pair = |a: &str, b: &str| (a.into(), b.into());
        assert_eq!(of(&[b"a.go"]), [pair("a", "both"), pair("a", "get")]);
        assert_eq!(of(&[b"none.go"]), []);
        // More files than one query takes.
        let mut paths = vec![&b"none.go"[..]; CHUNK];
        paths.push(b"t.go");
        assert_eq!(of(&paths), [pair("get", "both")]);
    }

    #[test]
    fn a_changed_target_counts_and_a_confidence_does_not() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE nodes (id INTEGER PRIMARY KEY, project, \
                qualified_name, file_path);
             CREATE TABLE edges (source_id, target_id, type, properties);
             INSERT INTO nodes VALUES (1, 'p', 'a', 'a.go'),
                (2, 'p', 'b', 'b.go'), (3, 'p', 'get', 't.go'),
                (4, 'p', 'both', 't.go');
             INSERT INTO edges VALUES
                (1, 3, 'CALLS', '{\"confidence\":0.9}'),
                (2, 4, 'CALLS', '{\"confidence\":0.9}');",
        )
        .unwrap();
        let now = || calls(&db, b"p", &[b"a.go", b"b.go"]).unwrap();
        let before = now();
        db.execute_batch("UPDATE edges SET properties = '{\"confidence\":0.5}'")
            .unwrap();
        assert_eq!(now(), before);
        // Both files call the function that the other one called.
        db.execute_batch("UPDATE edges SET target_id = 7 - target_id")
            .unwrap();
        assert_ne!(now(), before);
    }
}
