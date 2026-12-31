//! Give an imported index the name that its project has on this machine.
//!
//! Mori calls a project after its path, so a teammate's index carries another
//! name. The name is the start of every qualified name. It can also stand in
//! the program's own text, for example in a docstring, and there it stays.
//! That is why only the columns and fields below are changed.

use rusqlite::{
    Connection, Error, OpenFlags, OptionalExtension, Result,
    types::{ToSqlOutput, ValueRef},
};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path};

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
pub(crate) const FIELDS: [(&str, &str, &[&str]); 5] = [
    (
        "nodes",
        "properties",
        &["parent_class", "variant_key", "production"],
    ),
    ("edges", "properties", &["handler", "service", "production"]),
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

/// How far a file may grow beyond three times its size. A file from elsewhere
/// can repeat a short name so often that a long one would fill the disk.
const SPARE: i64 = 32 << 20;

/// A larger file is not searched for the names, and the index not renamed.
const LARGEST: u64 = 64 << 20;

/// Mori cuts some names at 255 bytes. With a longer project the cut could be in
/// the project's name, and the rest of it would not be found.
const LONGEST: usize = 200;

/// The project of the files that Mori could not read in full.
const MISSED: &str = "::missed";

#[derive(Debug, PartialEq)]
enum Outcome {
    Renamed,
    /// The index already has the name.
    Same,
    /// The program, a path or a name of Mori's own uses one of the names. Mori
    /// resolves some calls differently in that case, and a package can be
    /// called like the project, so the renamed index might not equal a new one.
    /// Also if a name is too long, or if the old one is left after the change.
    Clash,
    /// One of the names is not one that Mori gives a project.
    Invalid,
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

fn rename(
    path: &Path,
    new: &str,
    root: &[u8],
    folder: &Path,
    valid: impl Fn(&str) -> bool,
) -> Result<Outcome> {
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
    if !valid(&old) || !valid(new) {
        return Ok(Outcome::Invalid);
    }
    if old.len().max(new.len()) > LONGEST
        || clashes(&db, &old)?
        || clashes(&db, new)?
        || program_says(&db, folder, [&old, new])?
    {
        return Ok(Outcome::Clash);
    }
    let in_paths = has_word(root, old.as_bytes()) || in_paths(&db, &old)?;
    // The import throws the file away after any error, so no log is needed to
    // undo the change. The import writes the file to disk before it installs
    // it.
    db.pragma_update(None, "journal_mode", "OFF")?;
    db.pragma_update(None, "synchronous", "OFF")?;
    let pragma = |name: &str| -> Result<i64> {
        db.pragma_query_value(None, name, |row| row.get(0))
    };
    let (pages, page) = (pragma("page_count")?, pragma("page_size")?.max(1));
    let growth = pages.saturating_mul(page).saturating_mul(3);
    let growth = growth.saturating_add(SPARE);
    db.pragma_update(None, "max_page_count", pages + growth / page)?;
    let mut room = usize::try_from(growth).unwrap_or(0);
    // For a moment, rows name a project that is not there.
    db.pragma_update(None, "foreign_keys", false)?;
    let change = db.transaction()?;
    // The new name can start like the old one, as in `shop.d-shop`. A second
    // step over the same column would then rename it again. So the projects,
    // which have qualified names too, come after them.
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
    // Some routes are called after a class, as in `__grpc__shop.Pay/charge`.
    change.execute(
        "UPDATE nodes SET \
         name = CASE WHEN substr(name, 1, length(?1) + 1) = ?1 || '.' \
           THEN ?2 || substr(name, length(?1) + 1) ELSE name END, \
         qualified_name = replace(qualified_name, '__' || ?1 || '.', '__' || ?2 || '.') \
         WHERE label = 'Route' AND substr(qualified_name, 1, 2) = '__' \
         AND instr(qualified_name, '__' || ?1 || '.')",
        [old.as_str(), new],
    )?;
    rename_projects(&change, &old, new, root)?;
    for (table, column, fields) in FIELDS {
        if has(&change, table, column)? {
            rename_fields(&change, table, column, fields, &old, new, &mut room)?;
        }
    }
    change.commit()?;
    // A field that is missing from the lists above would leave a wrong graph.
    Ok(if still_named(&db, &old, new, in_paths)? {
        Outcome::Clash
    } else {
        Outcome::Renamed
    })
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Columns that cannot hold a name of Mori's. All others are searched, also
/// those of tables that this version does not know.
const NOT_SEARCHED: [(&str, &str); 3] = [
    // Text that people wrote.
    ("project_summaries", "summary"),
    // Packed numbers, where a short name can stand by chance.
    ("node_vectors", "vector"),
    ("token_vectors", "vector"),
];

/// Whether the old name is left anywhere. The files do not have it as a word,
/// so Mori wrote it.
fn still_named(
    db: &Connection,
    old: &str,
    new: &str,
    in_paths: bool,
) -> Result<bool> {
    // The import fills the search table again after the renaming.
    let mut columns = db.prepare(
        "SELECT m.name, c.name FROM sqlite_master m JOIN pragma_table_info(m.name) c \
         WHERE m.type = 'table' AND m.name NOT LIKE 'nodes\\_fts%' ESCAPE '\\'",
    )?;
    let mut columns = columns.query([])?;
    while let Some(row) = columns.next()? {
        let (table, column): (String, String) = (row.get(0)?, row.get(1)?);
        if NOT_SEARCHED.contains(&(table.as_str(), column.as_str())) {
            continue;
        }
        let (table, column) = (quoted(&table), quoted(&column));
        let mut values = db.prepare(&format!(
            "SELECT {column} FROM {table} WHERE instr({column}, ?1) \
             AND typeof({column}) IN ('text', 'blob')"
        ))?;
        let mut values = values.query([old])?;
        while let Some(row) = values.next()? {
            let value = row.get_ref(0)?.as_bytes()?;
            if has_name(value, old.as_bytes(), new.as_bytes(), in_paths) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether `old` stands in `value` as a word that is not part of `new`. If a
/// folder or file is called the same, `in_paths` is true. Then the name of a
/// file below it has the word behind `/`, `.` or `-`, and there it is right.
fn has_name(value: &[u8], old: &[u8], new: &[u8], in_paths: bool) -> bool {
    let letter = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
    let mut at = 0;
    while at + old.len() <= value.len() {
        let (before, rest) = value.split_at(at);
        // The new name can hold the old one.
        if new.len() > old.len() && rest.starts_with(new) {
            at += new.len();
            continue;
        }
        let starts = before.ends_with(b"__")
            || before.ends_with(b"\\t")
            || before.ends_with(b"\\n")
            || !before.last().is_some_and(|byte| {
                letter(byte) || in_paths && matches!(byte, b'/' | b'.' | b'-')
            });
        if starts
            && rest.starts_with(old)
            && !rest.get(old.len()).is_some_and(letter)
        {
            return true;
        }
        at += 1;
    }
    false
}

/// Whether a path of the project, or its folder on the exporting machine, has
/// the name as a word.
fn in_paths(db: &Connection, name: &str) -> Result<bool> {
    let mut paths = db.prepare(
        "SELECT rel_path FROM file_hashes WHERE instr(rel_path, ?1) \
         UNION ALL SELECT root_path FROM projects WHERE instr(root_path, ?1)",
    )?;
    let mut paths = paths.query([name])?;
    while let Some(row) = paths.next()? {
        if has_word(row.get_ref(0)?.as_bytes()?, name.as_bytes()) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn clashes(db: &Connection, name: &str) -> Result<bool> {
    let paths = "SELECT 1 FROM file_hashes WHERE rel_path = ?1 \
         OR substr(rel_path, 1, length(?1) + 1) IN (?1 || '/', ?1 || '.')";
    let own = "SELECT 1 FROM nodes WHERE file_path LIKE '<%' \
         AND substr(qualified_name, 1, length(?1) + 1) = ?1 || '.'";
    Ok(exists(db, paths, &[name])? || exists(db, own, &[name])?)
}

/// Whether a file of the project has one of the names as a word. It could be a
/// package or an import there, and the index does not tell which of its names
/// come from the program. A file that changed since the export is read again
/// in any case.
fn program_says(
    db: &Connection,
    folder: &Path,
    names: [&str; 2],
) -> Result<bool> {
    let mut files = db.prepare("SELECT rel_path FROM file_hashes")?;
    let mut files = files.query([])?;
    let mut text = Vec::new();
    while let Some(row) = files.next()? {
        let path: String = row.get(0)?;
        let path = Path::new(&path);
        // The paths come from the shared index.
        let inside = path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        let path = folder.join(path);
        if !inside || !path.is_file() {
            continue;
        }
        text.clear();
        let read = File::open(path)
            .and_then(|file| file.take(LARGEST + 1).read_to_end(&mut text));
        if read.is_err()
            || text.len() as u64 > LARGEST
            || names.iter().any(|name| has_word(&text, name.as_bytes()))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Ignores case, and takes `-` for `_`, as some languages do.
fn has_word(text: &[u8], word: &[u8]) -> bool {
    let fold = |byte: u8| match byte {
        b'-' => b'_',
        _ => byte.to_ascii_lowercase(),
    };
    let letter = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_';
    let Some(&first) = word.first() else {
        return false;
    };
    text.windows(word.len()).enumerate().any(|(at, part)| {
        fold(part[0]) == fold(first)
            && part.iter().zip(word).all(|(a, b)| fold(*a) == fold(*b))
            && !text[..at].last().is_some_and(letter)
            && !text.get(at + word.len()).is_some_and(letter)
    })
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
            let table = quoted(table);
            db.execute(
                &format!("UPDATE {table} SET project = ?2 WHERE project = ?1"),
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
    room: &mut usize,
) -> Result<()> {
    let mut rows = db.prepare(&format!(
        "SELECT rowid FROM {table} WHERE instr({column}, ?1)"
    ))?;
    let mut read =
        db.prepare(&format!("SELECT {column} FROM {table} WHERE rowid = ?1"))?;
    let hash = if column == "defs_json" {
        ", surface_sha = ?3"
    } else {
        ""
    };
    let mut save = db.prepare(&format!(
        "UPDATE {table} SET {column} = ?2{hash} WHERE rowid = ?1"
    ))?;
    // The rows are listed first, because a changed row can come up again.
    let found: Vec<i64> = rows
        .query_map([old], |row| row.get(0))?
        .collect::<Result<_>>()?;
    for id in found {
        let json = read.query_row([id], |row| {
            let json = row.get_ref(0)?.as_bytes()?;
            Ok(renamed(json, fields, old.as_bytes(), new.as_bytes(), room))
        })?;
        let json = json.ok_or(Error::InvalidQuery)?;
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
/// of it. A tab is written as `\t`, and a route starts like `__grpc__`.
fn starts_name(before: &[u8]) -> bool {
    matches!(before, [] | [.., b'|' | b':'] | [.., b'\\', b't'])
        || matches!(before, [b'_', b'_', .., b'_', b'_'])
}

/// `json` with the project `old` called `new` in the given fields. All other
/// bytes stay, because Mori compares stored JSON byte by byte. The new names
/// use up `room`, and `None` means that they need more.
fn renamed(
    json: &[u8],
    fields: &[&str],
    old: &[u8],
    new: &[u8],
    room: &mut usize,
) -> Option<Vec<u8>> {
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
            rename_names(value, old, new, room, &mut out)?;
        } else {
            out.extend_from_slice(value);
        }
        let quote = after.len().min(1);
        out.extend_from_slice(&after[..quote]);
        rest = &after[quote..];
    }
    out.extend_from_slice(rest);
    Some(out)
}

fn end_of_string(string: &[u8]) -> usize {
    let mut at = 0;
    while at < string.len() && string[at] != b'"' {
        at += if string[at] == b'\\' { 2 } else { 1 };
    }
    at.min(string.len())
}

fn rename_names(
    value: &[u8],
    old: &[u8],
    new: &[u8],
    room: &mut usize,
    out: &mut Vec<u8>,
) -> Option<()> {
    let mut write_new = |out: &mut Vec<u8>| {
        *room = room.checked_sub(new.len())?;
        out.extend_from_slice(new);
        Some(())
    };
    if value == old {
        return write_new(out);
    }
    let mut at = 0;
    while at < value.len() {
        let is_name = value[at..]
            .strip_prefix(old)
            .is_some_and(|after| after.starts_with(b"."));
        if is_name && starts_name(&value[..at]) {
            write_new(out)?;
            out.push(b'.');
            at += old.len() + 1;
        } else {
            out.push(value[at]);
            at += 1;
        }
    }
    Some(())
}

#[cfg(feature = "native-engine-abi")]
mod ffi {
    use super::Outcome;
    use crate::settings::ffi::path;
    use std::ffi::{CStr, CString, c_char, c_int};

    unsafe extern "C" {
        fn cbm_validate_project_name(name: *const c_char) -> bool;
    }

    fn valid(name: &str) -> bool {
        // SAFETY: C reads the terminated name during this call.
        CString::new(name).is_ok_and(|name| unsafe {
            cbm_validate_project_name(name.as_ptr())
        })
    }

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
        let outcome = path(file)
            .zip(project.to_str().ok())
            .zip(path(root))
            .and_then(|((file, name), folder)| {
                super::rename(file, name, root.to_bytes(), folder, valid).ok()
            });
        match outcome {
            Some(Outcome::Same) => 0,
            Some(Outcome::Renamed) => 1,
            Some(Outcome::Clash) => 2,
            Some(Outcome::Invalid) => 3,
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
            let (old, new, room) = (b"app", b"app-core", &mut 100);
            let out = renamed(json.as_bytes(), fields, old, new, room);
            String::from_utf8(out.unwrap()).unwrap()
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

    #[test]
    fn a_name_that_is_left_is_found() {
        let found = |value: &str, old: &str, new: &str, in_paths| {
            has_name(value.as_bytes(), old.as_bytes(), new.as_bytes(), in_paths)
        };
        for value in [
            "app",
            "app.pay",
            "app::missed",
            "key:app",
            "__route__new__app.Pay/charge",
            r#"{"later":"app.pay"}"#,
            r#"{"later":["x","app"]}"#,
            r#"{"dl":"c1\napp.pay\tx"}"#,
        ] {
            assert!(found(value, "app", "app-core", true), "{value}");
            assert!(found(value, "app", "app-core", false), "{value}");
        }
        // Right only below a folder or file that is called the same.
        for value in ["lib/app/pay.py", "new.lib.app.pay", "my-app.pay"] {
            assert!(!found(value, "app", "new", true), "{value}");
            assert!(found(value, "app", "new", false), "{value}");
        }
        for value in ["", "apps.pay", "xapp.pay", "app_x", "x_app"] {
            assert!(!found(value, "app", "new", false), "{value}");
        }
        // One name can hold the other.
        for (value, old, new, expected) in [
            ("app-core.pay", "app", "app-core", false),
            ("app.d-app.pay", "app", "app.d-app", false),
            ("app.pay", "app", "app.d-app", true),
            ("my-app.pay", "app", "my-app", false),
            ("app.pay", "app.d-app", "app", false),
            ("app.d-app.pay", "app.d-app", "app", true),
        ] {
            assert_eq!(found(value, old, new, false), expected, "{value}");
        }
    }

    #[test]
    fn a_name_in_an_unknown_place_is_refused() {
        for (sql, expected) in [
            ("", Outcome::Renamed),
            (
                r#"UPDATE nodes SET properties = '{"later":"app.x"}'"#,
                Outcome::Clash,
            ),
            (
                r#"CREATE TABLE "a "" b" ("c "" d" TEXT);
                   INSERT INTO "a "" b" VALUES ('app.x')"#,
                Outcome::Clash,
            ),
            (
                "CREATE TABLE later (data BLOB);
                 INSERT INTO later VALUES (CAST('app.x' AS BLOB))",
                Outcome::Clash,
            ),
            (
                "CREATE TABLE node_vectors (vector BLOB);
                 INSERT INTO node_vectors VALUES (CAST('app' AS BLOB))",
                Outcome::Renamed,
            ),
            (
                "CREATE TABLE project_summaries (summary TEXT);
                 INSERT INTO project_summaries VALUES ('What app sells')",
                Outcome::Renamed,
            ),
        ] {
            let path = index("app", &["lib/app/x.py"]);
            Connection::open(&path).unwrap().execute_batch(sql).unwrap();
            let outcome =
                rename(&path, "b", b"/bob", Path::new("/no/such"), |_| true);
            assert_eq!(outcome.unwrap(), expected, "{sql}");
            std::fs::remove_file(&path).unwrap();
        }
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
             INSERT INTO nodes VALUES ('other','Function','len','builtins.len','<python-builtins>','{}');",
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
            ("a", &"n".repeat(200), &["x.py"], Outcome::Renamed),
            ("a", &"n".repeat(201), &["x.py"], Outcome::Clash),
            (&"n".repeat(201), "a", &["x.py"], Outcome::Clash),
        ] {
            let path = index(old, files);
            let outcome =
                rename(&path, new, b"/bob", Path::new("/no/such"), |_| true)
                    .unwrap();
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

    #[test]
    fn a_name_is_found_as_a_word_only() {
        for text in [
            "package com.acme;",
            "namespace Com;",
            "import \"com/x\"",
            "com",
            "(ns my.com)",
            "web-com",
            "commons com",
        ] {
            assert!(has_word(text.as_bytes(), b"com"), "{text}");
        }
        for text in ["common", "xcom.a", "com_x", "com1", "co", ""] {
            assert!(!has_word(text.as_bytes(), b"com"), "{text}");
        }
        assert!(has_word(b"use my_shop::pay;", b"my-shop"));
        assert!(has_word(b"(ns my-shop.pay)", b"my-shop"));
        assert!(!has_word(b"home-alice-my-shops", b"my-shop"));
    }

    #[test]
    fn a_name_that_the_program_uses_is_refused() {
        let folder = std::env::temp_dir()
            .join(format!("mori-rename-program-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("x.py"), "from app.rates import fee\n")
            .unwrap();
        for (old, new, files, expected) in [
            ("app", "b", &["x.py"][..], Outcome::Clash),
            ("b", "app", &["x.py"], Outcome::Clash),
            ("b", "c", &["x.py", "gone.py"], Outcome::Renamed),
            // Paths out of the project are not read.
            ("app", "b", &["../x.py", "/dev/zero"], Outcome::Renamed),
        ] {
            let path = index(old, files);
            let outcome = rename(&path, new, b"/bob", &folder, |_| true);
            assert_eq!(outcome.unwrap(), expected, "{old} {new} {files:?}");
            std::fs::remove_file(&path).unwrap();
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_name_that_mori_gives_no_project_changes_nothing() {
        let valid = |name: &str| !name.is_empty() && !name.starts_with('.');
        for (old, new) in [("", "b"), ("...", "b"), ("a", ""), ("a", "..")] {
            let path = index(old, &["x.py"]);
            let before = std::fs::read(&path).unwrap();
            let outcome =
                rename(&path, new, b"/bob", Path::new("/no/such"), valid)
                    .unwrap();
            assert_eq!(outcome, Outcome::Invalid, "{old:?} {new:?}");
            assert_eq!(std::fs::read(&path).unwrap(), before);
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn every_name_ends_the_search_and_uses_up_the_room() {
        let long = &*"n".repeat(100_000);
        let long_value = &*format!("{long}.x");
        let run = |old: &str, new: &str, value: &str, mut room: usize| {
            let json = format!(r#"{{"qn":"{value}"}}"#);
            let (old, new) = (old.as_bytes(), new.as_bytes());
            renamed(json.as_bytes(), &["qn"], old, new, &mut room).map(|out| {
                let out = String::from_utf8(out).unwrap();
                out[7..out.len() - 2].to_owned()
            })
        };
        for (old, new, value, expected) in [
            // An empty name matches in front of every dot.
            ("", "b", ".x|.y", "b.x|b.y".to_owned()),
            (".", "b", "..x|...", "b.x|b..".to_owned()),
            ("a", "b", "a.a|a.|aa.", "b.a|b.|aa.".to_owned()),
            ("a", long, "a.x|a.y", format!("{long}.x|{long}.y")),
            (long, "b", long_value, "b.x".to_owned()),
        ] {
            let needed = new.len() * expected.matches(new).count().min(2);
            let got = run(old, new, value, needed);
            assert!(got == Some(expected), "{:.9} {:.9}", old, new);
            assert_eq!(run(old, new, value, new.len() - 1), None);
        }
        assert_eq!(run("a", "bb", &"a.|".repeat(1000), 1999), None);
    }

    #[test]
    fn a_new_name_that_starts_with_the_old_one_is_written_once() {
        let path = index("app", &["x.py"]);
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            r#"INSERT INTO projects VALUES ('app::missed', '');
             INSERT INTO nodes VALUES
               ('app','Project','app','app','','{}'),
               ('app::missed','Project','app','app::missed','','{}'),
               ('app','Function','f','app.x.f','x.py','{"parent_class":"app.x"}'),
               ('app','Function','g','app.x_win.g','x_win.c','{"variant_key":"app.x.g"}'),
               ('app','Route','app.x.S/m','__grpc__app.x.S/m','','{}'),
               ('app','Route','In','__route__ensemble__app.x.P.In','','{"production":"app.x.P"}');
             CREATE TABLE "a "" b" (project TEXT);
             INSERT INTO "a "" b" VALUES ('app');"#,
        )
        .unwrap();
        let outcome =
            rename(&path, "app.d-app", b"/bob", Path::new("/no/such"), |_| true)
                .unwrap();
        assert_eq!(outcome, Outcome::Renamed);
        let rows: Vec<String> = db
            .prepare("SELECT project || ' ' || name || ' ' || qualified_name || ' ' || properties FROM nodes WHERE rowid > 1 ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                "app.d-app app.d-app app.d-app {}",
                "app.d-app::missed app.d-app app.d-app::missed {}",
                r#"app.d-app f app.d-app.x.f {"parent_class":"app.d-app.x"}"#,
                r#"app.d-app g app.d-app.x_win.g {"variant_key":"app.d-app.x.g"}"#,
                "app.d-app app.d-app.x.S/m __grpc__app.d-app.x.S/m {}",
                r#"app.d-app In __route__ensemble__app.d-app.x.P.In {"production":"app.d-app.x.P"}"#,
            ]
        );
        let quoted: String = db
            .query_row(r#"SELECT project FROM "a "" b""#, [], |row| row.get(0))
            .unwrap();
        assert_eq!(quoted, "app.d-app");
        drop(db);
        std::fs::remove_file(&path).unwrap();
    }

    /// 400,000 names of a few bytes would become 80 MB.
    #[test]
    fn a_file_that_would_grow_without_measure_is_refused() {
        let path = index("a", &["x.py"]);
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400000)
             INSERT INTO nodes(qualified_name) SELECT 'a.' || i FROM n;",
        )
        .unwrap();
        drop(db);
        let before = std::fs::metadata(&path).unwrap().len();
        assert!(
            rename(
                &path,
                &"n".repeat(200),
                b"/bob",
                Path::new("/no/such"),
                |_| true
            )
            .is_err()
        );
        let after = std::fs::metadata(&path).unwrap().len();
        assert!(after <= 4 * before + SPARE as u64, "{before} {after}");
        std::fs::remove_file(&path).unwrap();
    }
}
