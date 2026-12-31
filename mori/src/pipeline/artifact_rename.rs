//! Give an imported index the name that its project has on this machine.
//!
//! Mori calls a project after its path, so a teammate's index carries another
//! name. The name is the start of every qualified name. It can also stand in
//! the program's own text, for example in a docstring, and there it stays.
//! That is why only the columns and fields below are changed.

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Result,
    types::{ToSqlOutput, ValueRef},
};
use sha2::{Digest, Sha256};
use std::path::Path;

/// Columns that hold one qualified name.
const NAMES: [(&str, &str); 6] = [
    ("nodes", "qualified_name"),
    ("index_unresolved_candidates", "candidate"),
    ("doc_link_candidates", "section_qn"),
    ("doc_link_candidates", "target_qn"),
    ("observed_calls", "caller_qn"),
    ("observed_calls", "callee_qn"),
];

/// Columns that hold JSON, and the fields in it that hold qualified names. A
/// field without a name stands for the items of a list.
const FIELDS: [(&str, &str, &[&str]); 5] = [
    ("nodes", "properties", &["parent_class"]),
    ("edges", "properties", &["handler"]),
    ("index_coverage", "detail", &["caller", "candidate"]),
    ("observed_paths", "path_json", &[""]),
    // As lsp_surface.c writes them. Fields emb, fd and dl hold several names,
    // each at the start or after one of the characters in `starts_name`.
    (
        "lsp_surface",
        "defs_json",
        &[
            "qn", "dm", "rt", "emb", "fd", "tq", "al", "q", "dl", "module",
        ],
    ),
];

/// The project of the files that Mori could not read in full.
const MISSED: &str = "::missed";

#[derive(Debug, PartialEq)]
enum Outcome {
    Renamed,
    /// The index already has the name.
    Same,
    /// A folder, a file or a name of Mori's own starts like the project. Mori
    /// resolves some calls differently in that case, so the renamed index
    /// would not equal a new one.
    Clash,
}

fn text(bytes: &[u8]) -> ToSqlOutput<'_> {
    ToSqlOutput::Borrowed(ValueRef::Text(bytes))
}

fn exists(db: &Connection, sql: &str, values: &[&str]) -> Result<bool> {
    db.prepare(sql)?
        .exists(rusqlite::params_from_iter(values.iter()))
}

/// An index of an older version lacks some of the tables.
fn has(db: &Connection, table: &str, column: &str) -> Result<bool> {
    exists(
        db,
        "SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2",
        &[table, column],
    )
}

fn rename(path: &Path, new: &str, root: &[u8]) -> Result<Outcome> {
    let mut db =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let old: Option<String> = db
        .query_row(
            "SELECT name FROM projects WHERE name NOT LIKE '%' || ?1",
            [MISSED],
            |row| row.get(0),
        )
        .optional()?;
    let Some(old) = old.filter(|old| old != new) else {
        return Ok(Outcome::Same);
    };
    if clashes(&db, &old)? || clashes(&db, new)? {
        return Ok(Outcome::Clash);
    }
    // The import throws the file away after any error, so no log is needed to
    // undo the change. The import writes the file to disk before it installs
    // it.
    db.pragma_update(None, "journal_mode", "OFF")?;
    db.pragma_update(None, "synchronous", "OFF")?;
    // The projects are renamed before the rows that refer to them.
    db.pragma_update(None, "foreign_keys", false)?;
    let change = db.transaction()?;
    rename_projects(&change, &old, new, root)?;
    for (table, column) in NAMES {
        if has(&change, table, column)? {
            change.execute(
                &format!(
                    "UPDATE {table} SET {column} = ?2 || substr({column}, length(?1) + 1) \
                     WHERE {column} = ?1 OR substr({column}, 1, length(?1) + 1) = ?1 || '.'"
                ),
                [old.as_str(), new],
            )?;
        }
    }
    for (table, column, fields) in FIELDS {
        if has(&change, table, column)? {
            rename_fields(&change, table, column, fields, &old, new)?;
        }
    }
    change.commit()?;
    Ok(Outcome::Renamed)
}

fn clashes(db: &Connection, name: &str) -> Result<bool> {
    let paths = "SELECT 1 FROM file_hashes WHERE rel_path = ?1 \
         OR substr(rel_path, 1, length(?1) + 1) IN (?1 || '/', ?1 || '.')";
    let own = "SELECT 1 FROM nodes WHERE file_path LIKE '<%' \
         AND substr(qualified_name, 1, length(?1) + 1) = ?1 || '.'";
    Ok(exists(db, paths, &[name])? || exists(db, own, &[name])?)
}

/// Every table with a column `project` belongs to a project.
fn rename_projects(
    db: &Connection,
    old: &str,
    new: &str,
    root: &[u8],
) -> Result<()> {
    let tables: Vec<String> = db
        .prepare(
            "SELECT m.name FROM sqlite_master m JOIN pragma_table_info(m.name) c \
             WHERE m.type = 'table' AND c.name = 'project'",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_>>()?;
    for end in ["", MISSED] {
        let (from, to) = (format!("{old}{end}"), format!("{new}{end}"));
        let names = [&from, &to];
        db.execute("UPDATE projects SET name = ?2 WHERE name = ?1", names)?;
        for table in &tables {
            db.execute(
                &format!(
                    "UPDATE \"{table}\" SET project = ?2 WHERE project = ?1"
                ),
                names,
            )?;
        }
        db.execute(
            "UPDATE nodes SET name = ?1, \
             qualified_name = CASE qualified_name WHEN ?2 THEN ?3 ELSE qualified_name END \
             WHERE label = 'Project' AND project = ?3",
            [new, &from, &to],
        )?;
    }
    db.execute(
        "UPDATE projects SET root_path = ?1 WHERE name = ?2",
        [text(root), text(new.as_bytes())],
    )?;
    if has(db, "store_meta", "k")? {
        db.execute(
            "UPDATE store_meta SET k = 'coverage_shadow_fp:' || ?2 \
             WHERE k = 'coverage_shadow_fp:' || ?1",
            [old, new],
        )?;
    }
    Ok(())
}

fn rename_fields(
    db: &Connection,
    table: &str,
    column: &str,
    fields: &[&str],
    old: &str,
    new: &str,
) -> Result<()> {
    let mut rows = db.prepare(&format!(
        "SELECT rowid, {column} FROM {table} WHERE instr({column}, ?1)"
    ))?;
    let hash = if column == "defs_json" {
        ", surface_sha = ?3"
    } else {
        ""
    };
    let mut save = db.prepare(&format!(
        "UPDATE {table} SET {column} = ?2{hash} WHERE rowid = ?1"
    ))?;
    // The rows are read first, because a changed row can come up again.
    let found: Vec<(i64, Vec<u8>)> = rows
        .query_map([old], |row| {
            Ok((row.get(0)?, row.get_ref(1)?.as_bytes()?.to_vec()))
        })?
        .collect::<Result<_>>()?;
    for (id, json) in found {
        let json = renamed(&json, fields, old.as_bytes(), new.as_bytes());
        if hash.is_empty() {
            save.execute((id, text(&json)))?;
        } else {
            let sha = format!("{:x}", Sha256::digest(&json));
            save.execute((id, text(&json), sha))?;
        }
    }
    Ok(())
}

/// Whether a name can start after `before`, which ends in the character ahead
/// of it. A tab is written as `\t`.
fn starts_name(before: &[u8]) -> bool {
    matches!(before, [] | [.., b'|' | b':'] | [.., b'\\', b't'])
}

/// `json` with the project `old` called `new` in the given fields. All other
/// bytes stay, because Mori compares stored JSON byte by byte.
fn renamed(json: &[u8], fields: &[&str], old: &[u8], new: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(json.len() + 64);
    let mut field: &[u8] = b"";
    let mut rest = json;
    while let Some(quote) = rest.iter().position(|&byte| byte == b'"') {
        let (before, string) = rest.split_at(quote + 1);
        out.extend_from_slice(before);
        let end = end_of_string(string);
        let (value, after) = string.split_at(end);
        // The quote at the end belongs to `after`.
        let is_field = matches!(after, [b'"', b':', ..]);
        if is_field {
            field = value;
        }
        if !is_field && fields.iter().any(|name| name.as_bytes() == field) {
            rename_names(value, old, new, &mut out);
        } else {
            out.extend_from_slice(value);
        }
        let quote = after.len().min(1);
        out.extend_from_slice(&after[..quote]);
        rest = &after[quote..];
    }
    out.extend_from_slice(rest);
    out
}

fn end_of_string(string: &[u8]) -> usize {
    let mut at = 0;
    while at < string.len() && string[at] != b'"' {
        at += if string[at] == b'\\' { 2 } else { 1 };
    }
    at.min(string.len())
}

fn rename_names(value: &[u8], old: &[u8], new: &[u8], out: &mut Vec<u8>) {
    if value == old {
        return out.extend_from_slice(new);
    }
    let mut at = 0;
    while at < value.len() {
        let is_name = value[at..]
            .strip_prefix(old)
            .is_some_and(|after| after.starts_with(b"."));
        if is_name && starts_name(&value[..at]) {
            out.extend_from_slice(new);
            at += old.len();
        } else {
            out.push(value[at]);
            at += 1;
        }
    }
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::Outcome;
    use crate::settings::ffi::path;
    use std::ffi::{CStr, c_char, c_int};

    /// See artifact.h for the results.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_rust_artifact_rename(
        database: *const c_char,
        project: *const c_char,
        root: *const c_char,
    ) -> c_int {
        // SAFETY: C lends three terminated strings for this call.
        let (file, project, root) = unsafe {
            (
                CStr::from_ptr(database),
                CStr::from_ptr(project),
                CStr::from_ptr(root),
            )
        };
        let outcome =
            path(file)
                .zip(project.to_str().ok())
                .and_then(|(file, name)| {
                    super::rename(file, name, root.to_bytes()).ok()
                });
        match outcome {
            Some(Outcome::Same) => 0,
            Some(Outcome::Renamed) => 1,
            Some(Outcome::Clash) => 2,
            None => -1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_names_in_known_fields_are_renamed() {
        let change = |json: &str, fields: &[&str]| {
            let out = renamed(json.as_bytes(), fields, b"app", b"app-core");
            String::from_utf8(out).unwrap()
        };
        for (json, expected) in [
            (
                r#"{"qn":"app.pay.Shop","sn":"app"}"#,
                r#"{"qn":"app-core.pay.Shop","sn":"app"}"#,
            ),
            // The module of the project's own folder is the project.
            (r#"{"qn":"app"}"#, r#"{"qn":"app-core"}"#),
            (r#"{"qn":"apps.pay"}"#, r#"{"qn":"apps.pay"}"#),
            (r#"{"qn":"app-core.pay"}"#, r#"{"qn":"app-core.pay"}"#),
            (r#"{"qn":"web.app.pay"}"#, r#"{"qn":"web.app.pay"}"#),
            (
                r#"{"doc":"app.pay","v":["app.x"]}"#,
                r#"{"doc":"app.pay","v":["app.x"]}"#,
            ),
            (
                r#"{"emb":"app.A|app.B|lib.app.C"}"#,
                r#"{"emb":"app-core.A|app-core.B|lib.app.C"}"#,
            ),
            (
                r#"{"fd":"app:app.A|n:int"}"#,
                r#"{"fd":"app:app-core.A|n:int"}"#,
            ),
            (
                r#"{"dl":"c1\nD\tt\ts\tapp\tapp.m.app\tapp.m"}"#,
                r#"{"dl":"c1\nD\tt\ts\tapp\tapp-core.m.app\tapp-core.m"}"#,
            ),
            (
                r#"{"doc":"a \"qn\":\"app.x\"","qn":null}"#,
                r#"{"doc":"a \"qn\":\"app.x\"","qn":null}"#,
            ),
            (r#"{"qn":"app.x"#, r#"{"qn":"app-core.x"#),
        ] {
            assert_eq!(change(json, &["qn", "emb", "fd", "dl"]), expected);
        }
        assert_eq!(change(r#"["app.a","b"]"#, &[""]), r#"["app-core.a","b"]"#);
    }

    fn index(name: &str, files: &[&str]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "mori-rename-{}-{:?}.db",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE projects (name TEXT PRIMARY KEY, root_path TEXT);
             CREATE TABLE file_hashes (project TEXT REFERENCES projects(name), rel_path TEXT);
             CREATE TABLE nodes (project TEXT, label TEXT, name TEXT, qualified_name TEXT, file_path TEXT, properties TEXT);
             INSERT INTO nodes VALUES ('app-1','Function','len','builtins.len','<python-builtins>','{}');",
        )
        .unwrap();
        db.execute("INSERT INTO projects VALUES (?1, '/alice')", [name])
            .unwrap();
        for file in files {
            db.execute("INSERT INTO file_hashes VALUES (?1, ?2)", [name, *file])
                .unwrap();
        }
        path
    }

    #[test]
    fn a_name_that_is_also_a_folder_or_file_is_refused() {
        for (old, new, files, expected) in [
            ("a", "b", &["x/a.py", "ab/c.py"][..], Outcome::Renamed),
            ("a", "a", &["a/x.py"], Outcome::Same),
            ("a", "b", &["a/x.py"], Outcome::Clash),
            ("a", "b", &["b/x.py"], Outcome::Clash),
            ("a", "b", &["a.py"], Outcome::Clash),
            ("a", "b", &["b"], Outcome::Clash),
            ("builtins", "b", &["x.py"], Outcome::Clash),
            ("a", "builtins", &["x.py"], Outcome::Clash),
        ] {
            let path = index(old, files);
            let outcome = rename(&path, new, b"/bob").unwrap();
            assert_eq!(outcome, expected, "{old} {new} {files:?}");
            let db = Connection::open(&path).unwrap();
            let row: (String, String) = db
                .query_row("SELECT p.name, p.root_path FROM projects p JOIN file_hashes f ON f.project = p.name", [], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap();
            let renamed = expected == Outcome::Renamed;
            let name = if renamed { new } else { old };
            let root = if renamed { "/bob" } else { "/alice" };
            assert_eq!(row, (name.to_owned(), root.to_owned()));
            // Windows does not remove a file that is open.
            drop(db);
            std::fs::remove_file(&path).unwrap();
        }
    }
}
