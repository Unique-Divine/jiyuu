//! Materialize the missed-files graph from the authoritative coverage rows.
//! Include NUL delimiters in the fingerprint to match persisted generations.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub trait Writer {
    fn project(&mut self, shadow: &[u8]) -> Result<()>;
    fn node(
        &mut self,
        label: &'static CStr,
        name: &[u8],
        qualified: &[u8],
        path: &[u8],
        props: &[u8],
    ) -> Result<i64>;
    fn edge(
        &mut self,
        parent: i64,
        child: i64,
        kind: &'static CStr,
    ) -> Result<()>;
    fn report(&mut self, op: &'static CStr);
    fn timing(&mut self, elapsed: [u128; 5], detail_bytes: usize);
}
fn included(kind: &[u8]) -> bool {
    !kind.starts_with(b"not_indexed") && kind != b"unresolved_calls"
}
fn shadow_rows(db: &Connection, project: &[u8]) -> Result<Vec<Row<CString>>> {
    Ok(read(db, project, None)?
        .into_iter()
        .map(|row| row.map(Option::unwrap_or_default))
        .collect())
}
fn fingerprint(rows: &[Row<CString>]) -> String {
    let mut hash = Sha256::new();
    for row in rows.iter().filter(|row| included(row[1].as_bytes())) {
        for field in row {
            hash.update(field.as_bytes_with_nul())
        }
    }
    format!("{:x}", hash.finalize())
}
fn properties(kind: &[u8], detail: &[u8]) -> Vec<u8> {
    let mut escaped = Vec::new();
    for &b in detail {
        if escaped.len() + 2 >= 1024 {
            break;
        }
        match b {
            b'"' | b'\\' => escaped.extend([b'\\', b]),
            0..=31 => escaped.push(b' '),
            _ => escaped.push(b),
        }
    }
    let mut out = [
        br#"{"kind":""#.as_slice(),
        kind,
        br#"","detail":""#,
        &escaped,
        br#""}"#,
    ]
    .concat();
    out.truncate(2047);
    out
}
fn base(path: &[u8]) -> &[u8] {
    path.rsplit(|b| *b == b'/').next().unwrap_or_default()
}

pub fn rebuild(
    db: &Connection,
    project: &[u8],
    writer: &mut impl Writer,
) -> Result<()> {
    let mut shadow = [project, b"::missed"].concat();
    shadow.truncate(511);
    let mut key = [b"coverage_shadow_fp:".as_slice(), project].concat();
    key.truncate(511);
    let key = Param::Text(&key);
    let fp = fingerprint(&shadow_rows(db, project)?);
    let previous = db
        .query_row(sql::PREVIOUS, [key], |r| string(r, 0))
        .ok()
        .flatten();
    if previous.is_some_and(|s| s.as_bytes().get(..64) == Some(fp.as_bytes())) {
        return Ok(());
    }
    for sql in [sql::WIPE_EDGES, sql::WIPE_NODES] {
        run(
            db,
            sql,
            [Param::Text(&shadow)],
            c"coverage shadow wipe prepare",
            c"coverage shadow wipe",
        )?;
    }
    let rows = shadow_rows(db, project)?;
    if !rows.iter().any(|row| included(row[1].as_bytes())) {
        return Ok(());
    }
    writer.project(&shadow)?;
    let root = writer.node(c"Project", project, &shadow, b"", b"{}")?;
    let mut folders = HashMap::<Vec<u8>, i64>::new();
    for [path, kind, detail] in rows {
        let path = path.as_bytes();
        if path.is_empty() || !included(kind.as_bytes()) {
            continue;
        }
        let mut parent = root;
        for (i, &b) in path.iter().take(1023).enumerate() {
            if b != b'/' {
                continue;
            }
            let folder = &path[..i];
            if let Some(&id) = folders.get(folder) {
                parent = id;
                continue;
            }
            let id =
                writer.node(c"Folder", base(folder), folder, folder, b"{}")?;
            writer.edge(parent, id, c"CONTAINS_FOLDER")?;
            folders.insert(folder.to_vec(), id);
            parent = id;
        }
        let props = properties(kind.as_bytes(), detail.as_bytes());
        let file = writer.node(c"File", base(path), path, path, &props)?;
        writer.edge(parent, file, c"CONTAINS_FILE")?;
    }
    let _ = db.execute(sql::SET_FINGERPRINT, [key, Param::Text(fp.as_bytes())]);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missed_file_evidence_escapes_control_bytes() {
        assert_eq!(
            properties(b"parse", b"a\n\"b"),
            br#"{"kind":"parse","detail":"a \"b"}"#
        );
        assert!(!included(b"not_indexed_ignored"));
        assert!(!included(b"unresolved_calls"));
    }
}
