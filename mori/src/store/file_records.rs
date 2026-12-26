//! Incremental index input records, keyed by project and relative path.
use crate::{store_node_reads::string, store_param::Param};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::ffi::{CStr, CString};

type Result<T> = std::result::Result<T, &'static CStr>;
pub struct FileHash<T> {
    pub text: [T; 3],
    pub mtime_ns: i64,
    pub size: i64,
}
pub struct Surface<T, B> {
    pub text: [T; 5],
    pub bloom: B,
}
pub fn batch<T>(
    db: &Connection,
    rows: impl Iterator<Item = T>,
    mut save: impl FnMut(T) -> Result<()>,
    report: impl FnOnce(&CStr),
) -> Result<()> {
    db.execute_batch("BEGIN IMMEDIATE;").map_err(|_| c"exec")?;
    for row in rows {
        if let Err(op) = save(row) {
            report(op);
            let _ = db.execute_batch("ROLLBACK;");
            return Err(c"");
        }
    }
    db.execute_batch("COMMIT;").map_err(|_| c"exec")
}

pub fn upsert(db: &Connection, row: FileHash<Param>) -> Result<()> {
    let [project, path, hash] = row.text;
    db.prepare_cached(concat!(
        "INSERT INTO file_hashes (project, rel_path, sha256, mtime_ns, size) ",
        "VALUES (?1, ?2, ?3, ?4, ?5) ",
        "ON CONFLICT(project, rel_path) DO UPDATE SET ",
        "sha256=?3, mtime_ns=?4, size=?5;"
    ))
    .map_err(|_| c"prepare")?
    .execute(params![project, path, hash, row.mtime_ns, row.size])
    .map_err(|_| c"upsert_file_hash")?;
    Ok(())
}
pub fn moved(db: &Connection, project: Param) -> bool {
    db.prepare("SELECT 1 FROM file_hashes WHERE project = ?1 AND sha256 = '0000000000000000000000000000000000000000000000000000000000000000' LIMIT 1")
        .and_then(|mut stmt| stmt.exists([project]))
        .unwrap_or(false)
}
fn hash(r: &Row<'_>) -> rusqlite::Result<FileHash<Option<CString>>> {
    Ok(FileHash {
        text: [string(r, 0)?, string(r, 1)?, string(r, 2)?],
        mtime_ns: r.get::<_, Option<i64>>(3)?.unwrap_or_default(),
        size: r.get::<_, Option<i64>>(4)?.unwrap_or_default(),
    })
}
pub fn get(
    db: &Connection,
    project: Param,
    path: Param,
) -> Result<Option<FileHash<Option<CString>>>> {
    db.prepare("SELECT project, rel_path, sha256, mtime_ns, size FROM file_hashes WHERE project = ?1 AND rel_path = ?2;")
        .map_err(|_| c"file hash get exact prepare")?
        .query_row([project, path], hash)
        .optional()
        .map_err(|_| c"file hash get exact")
}
pub fn list(
    db: &Connection,
    project: Param,
) -> Result<Vec<FileHash<Option<CString>>>> {
    db.prepare_cached("SELECT project, rel_path, sha256, mtime_ns, size FROM file_hashes WHERE project = ?1;")
        .map_err(|_| c"prepare")?
        .query_map([project], hash)
        .and_then(|rows| rows.collect())
        .map_err(|_| c"row scan aborted")
}
pub fn delete(
    db: &Connection,
    project: Param,
    path: Option<Param>,
) -> Result<()> {
    if let Some(path) = path {
        db.prepare_cached(
            "DELETE FROM file_hashes WHERE project = ?1 AND rel_path = ?2;",
        )
        .map_err(|_| c"prepare")?
        .execute([project, path])
        .map_err(|_| c"delete_file_hash")?;
    } else {
        db.prepare_cached("DELETE FROM file_hashes WHERE project = ?1;")
            .map_err(|_| c"prepare")?
            .execute([project])
            .map_err(|_| c"delete_file_hashes")?;
    }
    Ok(())
}

pub fn save_surface(
    db: &Connection,
    row: Surface<Param, Option<&[u8]>>,
) -> Result<()> {
    let [project, path, sha, defs, config] = row.text;
    db.prepare(concat!(
        "INSERT INTO lsp_surface (project, rel_path, surface_sha, defs_json, ref_bloom, config_ctx)",
        " VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        " ON CONFLICT(project, rel_path) DO UPDATE SET surface_sha = excluded.surface_sha,",
        " defs_json = excluded.defs_json, ref_bloom = excluded.ref_bloom,",
        " config_ctx = excluded.config_ctx"
    ))
    .map_err(|_| c"lsp_surface upsert prepare")?
    .execute(params![project, path, sha, defs, row.bloom, config])
    .map_err(|_| c"lsp_surface upsert step")?;
    Ok(())
}
pub fn surfaces(
    db: &Connection,
    project: Param,
) -> Result<Vec<Surface<CString, Vec<u8>>>> {
    db.prepare("SELECT project, rel_path, surface_sha, defs_json, ref_bloom, config_ctx FROM lsp_surface WHERE project = ?1 ORDER BY rel_path")
        .map_err(|_| c"lsp_surface get prepare")?
        .query_map([project], |r| {
            let text = |i| -> rusqlite::Result<CString> { Ok(string(r, i)?.unwrap_or_default()) };
            Ok(Surface {
                text: [text(0)?, text(1)?, text(2)?, string(r, 3)?.unwrap_or_else(|| c"[]".to_owned()), text(5)?],
                bloom: r.get_ref(4)?.as_bytes_or_null()?.unwrap_or_default().to_vec(),
            })
        })
        .and_then(|rows| rows.collect())
        .map_err(|_| c"lsp_surface get step")
}
pub fn delete_surfaces(db: &Connection, project: Param) -> Result<()> {
    db.prepare("DELETE FROM lsp_surface WHERE project = ?1")
        .map_err(|_| c"lsp_surface delete prepare")?
        .execute([project])
        .map_err(|_| c"lsp_surface delete step")?;
    Ok(())
}
