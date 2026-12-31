//! Files that write edges into a changed file. Reading a file again drops the
//! edges that start in it. Some of them are written by another file, so that
//! file must be read again too.

use crate::delta_rows::Text;
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};

/// The files that write an edge of file `?2`, or the name of a type that the
/// file defines, whose `impl` can write one from any file.
const WRITERS: &str = "
 -- A method outside the file of its type (Go, C++) writes the edge of the
 -- type. Go matches a type with an interface by the methods of both.
 SELECT t.file_path, NULL FROM nodes s CROSS JOIN edges e ON e.source_id =
 s.id CROSS JOIN nodes t ON t.id = e.target_id WHERE s.project = ?1 AND
 s.file_path = ?2 AND t.file_path <> ?2 AND (e.type = 'DEFINES_METHOD' OR
 (?2 LIKE '%.go' AND e.type IN ('IMPLEMENTS', 'OVERRIDE')))
 UNION SELECT s.file_path, NULL FROM nodes t CROSS JOIN edges e ON
 e.target_id = t.id CROSS JOIN nodes s ON s.id = e.source_id WHERE ?2 LIKE
 '%.go' AND t.project = ?1 AND t.file_path = ?2 AND s.file_path <> ?2 AND
 e.type = 'DEFINES_METHOD'
 -- A Rust impl can lie in any file: the surfaces tell where.
 UNION SELECT NULL, s.name FROM nodes s CROSS JOIN edges e ON e.source_id =
 s.id WHERE ?2 LIKE '%.rs' AND s.project = ?1 AND s.file_path = ?2 AND
 e.type = 'IMPLEMENTS'
 -- The other files of a definition with variants are read again as well, so
 -- their edges need their writers too.
 UNION SELECT o.file_path, NULL FROM nodes s CROSS JOIN edges d ON
 d.source_id = s.id CROSS JOIN nodes t ON t.id = d.target_id CROSS JOIN
 edges e ON e.target_id = t.id CROSS JOIN nodes o ON o.id = e.source_id
 WHERE s.project = ?1 AND s.file_path = ?2 AND s.label IN ('File',
 'Module') AND d.type = 'DEFINES' AND e.type = 'DEFINES' AND o.label IN
 ('File', 'Module') AND json_array_length(t.properties, '$.variants') > 1
 AND o.file_path NOT IN (?2, '')
 -- The file that registers a route writes the HANDLES edge of the handler, and
 -- has a CALLS edge to the route. Each of the two needs the other.
 UNION SELECT o.file_path, NULL FROM nodes s CROSS JOIN edges e ON
 e.source_id = s.id CROSS JOIN edges p ON p.target_id = e.target_id CROSS
 JOIN nodes o ON o.id = p.source_id WHERE s.project = ?1 AND s.file_path =
 ?2 AND o.file_path NOT IN (?2, '') AND ((e.type = 'HANDLES' AND p.type =
 'CALLS' AND json_extract(p.properties, '$.via') = 'route_registration') OR
 (e.type = 'CALLS' AND p.type = 'HANDLES' AND json_extract(e.properties,
 '$.via') = 'route_registration'))";

pub(crate) struct Repair<'a> {
    pub(crate) project: &'a [u8],
    /// Every file of the project now.
    pub(crate) files: &'a [&'a [u8]],
    /// The changed and deleted files.
    pub(crate) changed: &'a [&'a [u8]],
    /// Files that are read again for another reason.
    pub(crate) dependents: &'a [&'a [u8]],
}

/// Gives the files whose surface has an `impl` of the type with a file and a name.
type Implementors<'r, 'a> = &'r dyn Fn(&[u8], &[u8]) -> Vec<&'a [u8]>;

/// The further files to read again, in the order in which they are found.
/// `module` gives the qualified name of a file. `None` if anything cannot be read.
pub(crate) fn edge_writers<'a>(
    db: &Connection,
    repair: &Repair<'a>,
    module: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
    implementors: Implementors<'_, 'a>,
) -> Option<Vec<&'a [u8]>> {
    // `a.ts` and `a.md` share the name of their module, `a.c` and `a.h` those
    // of their functions as well. The graph has one node for both files.
    let mut sharing: HashMap<_, Vec<_>> = HashMap::new();
    for path in repair.files {
        sharing.entry(module(path)?).or_default().push(*path);
    }
    let mut left: HashSet<_> = repair.files.iter().copied().collect();
    let mut queue = repair.changed.to_vec();
    for path in &queue {
        left.remove(path);
    }
    queue.extend(repair.dependents.iter().filter(|path| left.remove(*path)));
    let first = queue.len();
    let mut writers = db.prepare(WRITERS).ok()?;
    let mut at = 0;
    while let Some(&path) = queue.get(at) {
        at += 1;
        let mut found = sharing.get(&module(path)?).cloned().unwrap_or_default();
        found.reverse();
        let mut rows = writers
            .query(params![Text(repair.project), Text(path)])
            .ok()?;
        while let Some(row) = rows.next().ok()? {
            let text = |at| row.get_ref(at).ok()?.as_bytes_or_null().ok();
            match text(0)? {
                // The caller's own copy of the path lives long enough.
                Some(file) => found.extend(left.get(file)),
                None => {
                    found.extend(implementors(path, text(1)?.unwrap_or(b"")))
                }
            }
        }
        queue.extend(found.into_iter().filter_map(|file| left.take(file)));
    }
    Some(queue.split_off(first))
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::{Repair, edge_writers};
    use crate::delta_rows_ffi::{Store, bytes, connection, list};
    use crate::repair_refusals::module_name;
    use std::ffi::{CString, c_char, c_int, c_void};

    #[repr(C)]
    struct Paths {
        files: *const *const c_char,
        file_count: c_int,
        changed: *const *const c_char,
        changed_count: c_int,
        dependents: *const *const c_char,
        dependent_count: c_int,
    }

    /// The path of a surface, or null if it has no `impl` of the type with this
    /// file and name.
    type ImplementorC = unsafe extern "C" fn(
        *mut c_void,
        c_int,
        *const c_char,
        *const c_char,
    ) -> *const c_char;

    /// Gives every further file to `put`. False if that or a lookup fails.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_edge_writers(
        store: Store,
        project: *const c_char,
        paths: *const Paths,
        data: *mut c_void,
        implementor: ImplementorC,
        surface_count: c_int,
        put: unsafe extern "C" fn(*mut c_void, *const c_char) -> bool,
    ) -> bool {
        // SAFETY: C lends the store, the paths, the surfaces and the callbacks
        // for this call.
        unsafe {
            let paths = &*paths;
            let list = |from, count: c_int| list(from, count.max(0) as usize);
            let repair = Repair {
                project: bytes(project),
                files: &list(paths.files, paths.file_count),
                changed: &list(paths.changed, paths.changed_count),
                dependents: &list(paths.dependents, paths.dependent_count),
            };
            let implementors = |file: &[u8], name: &[u8]| {
                let text = |text| CString::new(text).expect("it comes from C");
                let (file, name) = (text(file), text(name));
                (0..surface_count)
                    .map(|at| {
                        implementor(data, at, file.as_ptr(), name.as_ptr())
                    })
                    .filter(|path| !path.is_null())
                    .map(|path| bytes(path))
                    .collect()
            };
            let Some(db) = connection(store) else {
                return false;
            };
            let module = |path: &[u8]| module_name(project, path);
            edge_writers(&db, &repair, &module, &implementors).is_some_and(
                |found| {
                    // Each path is one of the terminated texts from C.
                    found.iter().all(|path| put(data, path.as_ptr().cast()))
                },
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(
        db: &Connection,
        changed: &str,
        dependents: &[&str],
    ) -> Option<Vec<String>> {
        let files = ["t.go", "t.md", "m.go", "s.rs", "i.rs", "z.py"];
        let module =
            |path: &[u8]| path.split(|&b| b == b'.').next().map(Vec::from);
        let repair = Repair {
            project: b"p",
            files: &files.map(str::as_bytes),
            changed: &[changed.as_bytes()],
            dependents: &Vec::from_iter(
                dependents.iter().map(|path| path.as_bytes()),
            ),
        };
        let writers = edge_writers(db, &repair, &module, &|_, name| {
            let paths: &[&str] = if name == b"S" {
                &["i.rs", "gone.rs"]
            } else {
                &[]
            };
            paths.iter().map(|path| path.as_bytes()).collect()
        })?;
        Some(
            writers
                .iter()
                .map(|path| path.escape_ascii().to_string())
                .collect(),
        )
    }

    #[test]
    fn writers_are_followed_until_none_is_left() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE nodes(id INTEGER PRIMARY KEY, project, label, name,
               file_path, properties);
             CREATE TABLE edges(source_id, target_id, type, properties);
             INSERT INTO nodes VALUES
               (1,'p','Class','T','t.go','{}'), (2,'p','Method','m','m.go','{}'),
               (3,'p','Struct','S','s.rs','{}'), (4,'p','Trait','Show','x.rs','{}');
             INSERT INTO edges VALUES
               (1,2,'DEFINES_METHOD','{}'), (3,4,'IMPLEMENTS','{}');",
        )
        .unwrap();
        assert_eq!(found(&db, "t.go", &[]).unwrap(), ["t.md", "m.go"]);
        assert_eq!(found(&db, "t.md", &[]).unwrap(), ["t.go", "m.go"]);
        assert_eq!(found(&db, "z.py", &["s.rs"]).unwrap(), ["i.rs"]);
        assert!(found(&db, "z.py", &["gone.rs"]).unwrap().is_empty());
        db.execute_batch("DROP TABLE edges").unwrap();
        assert_eq!(found(&db, "z.py", &[]), None);
    }
}
