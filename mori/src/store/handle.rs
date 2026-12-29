//! Store schema and byte-oriented SQLite scalar functions.
use rusqlite::Connection;
pub const DDL: &str = concat!(
    "CREATE TABLE IF NOT EXISTS projects (",
    "  name TEXT PRIMARY KEY,",
    "  indexed_at TEXT NOT NULL,",
    "  root_path TEXT NOT NULL",
    ");",
    "CREATE TABLE IF NOT EXISTS file_hashes (",
    "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,",
    "  rel_path TEXT NOT NULL,",
    "  sha256 TEXT NOT NULL,",
    "  mtime_ns INTEGER NOT NULL DEFAULT 0,",
    "  size INTEGER NOT NULL DEFAULT 0,",
    "  PRIMARY KEY (project, rel_path)",
    ");",
    "CREATE TABLE IF NOT EXISTS nodes (",
    "  id INTEGER PRIMARY KEY AUTOINCREMENT,",
    "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,",
    "  label TEXT NOT NULL,",
    "  name TEXT NOT NULL,",
    "  qualified_name TEXT NOT NULL,",
    "  file_path TEXT DEFAULT '',",
    "  start_line INTEGER DEFAULT 0,",
    "  end_line INTEGER DEFAULT 0,",
    "  properties TEXT DEFAULT '{}',",
    "  UNIQUE(project, qualified_name)",
    ");",
    "CREATE TABLE IF NOT EXISTS edges (",
    "  id INTEGER PRIMARY KEY AUTOINCREMENT,",
    "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,",
    "  source_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,",
    "  target_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,",
    "  type TEXT NOT NULL,",
    "  properties TEXT DEFAULT '{}',",
    "  url_path_gen TEXT GENERATED ALWAYS AS (json_extract(properties,'$.url_path')),",
    "  local_name_gen TEXT GENERATED ALWAYS AS (CASE WHEN type='IMPORTS'",
    "    THEN coalesce(json_extract(properties,'$.local_name'),'') ELSE '' END),",
    "  UNIQUE(source_id, target_id, type, local_name_gen)",
    ");",
    "CREATE TABLE IF NOT EXISTS project_summaries (",
    "  project TEXT PRIMARY KEY,",
    "  summary TEXT NOT NULL,",
    "  source_hash TEXT NOT NULL,",
    "  created_at TEXT NOT NULL,",
    "  updated_at TEXT NOT NULL",
    ");",
    "CREATE TABLE IF NOT EXISTS lsp_surface (",
    "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,",
    "  rel_path TEXT NOT NULL,",
    "  surface_sha TEXT NOT NULL,",
    "  defs_json TEXT NOT NULL,",
    "  ref_bloom BLOB,",
    "  config_ctx TEXT NOT NULL DEFAULT '',",
    "  PRIMARY KEY (project, rel_path)",
    ");",
    "CREATE TABLE IF NOT EXISTS index_coverage (",
    "  project TEXT NOT NULL,",
    "  rel_path TEXT NOT NULL,",
    "  kind TEXT NOT NULL,",
    "  detail TEXT DEFAULT '',",
    "  PRIMARY KEY (project, rel_path, kind)",
    ");",
    "CREATE INDEX IF NOT EXISTS idx_index_coverage_project_kind ",
    "ON index_coverage(project, kind);",
    "CREATE TABLE IF NOT EXISTS index_unresolved_candidates (",
    "  project TEXT NOT NULL,",
    "  candidate TEXT NOT NULL,",
    "  rel_path TEXT NOT NULL,",
    "  kind TEXT NOT NULL DEFAULT 'unresolved_calls' CHECK(kind='unresolved_calls'),",
    "  PRIMARY KEY(project, candidate, rel_path),",
    "  FOREIGN KEY(project, rel_path, kind) ",
    "    REFERENCES index_coverage(project, rel_path, kind) ON DELETE CASCADE",
    ");",
    "CREATE TABLE IF NOT EXISTS observed_calls (",
    "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,",
    "  caller_qn TEXT NOT NULL,",
    "  callee_qn TEXT NOT NULL,",
    "  label TEXT NOT NULL DEFAULT '',",
    "  count INTEGER NOT NULL DEFAULT 1,",
    "  first_seen TEXT NOT NULL,",
    "  last_seen TEXT NOT NULL,",
    "  PRIMARY KEY (project, caller_qn, callee_qn, label)",
    ");",
    "CREATE TABLE IF NOT EXISTS observed_paths (",
    "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,",
    "  label TEXT NOT NULL DEFAULT '',",
    "  path_json TEXT NOT NULL,",
    "  count INTEGER NOT NULL DEFAULT 1,",
    "  first_seen TEXT NOT NULL,",
    "  last_seen TEXT NOT NULL,",
    "  PRIMARY KEY (project, label, path_json)",
    ");",
    "CREATE TABLE IF NOT EXISTS index_coverage_meta (",
    "  project TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE,",
    "  generation TEXT NOT NULL,",
    "  index_mode TEXT NOT NULL,",
    "  recorded_at TEXT NOT NULL,",
    "  recording_status TEXT NOT NULL,",
    "  ignored_files_stored INTEGER NOT NULL DEFAULT 0,",
    "  ignored_files_total INTEGER NOT NULL DEFAULT 0,",
    "  coverage_version INTEGER NOT NULL DEFAULT 1,",
    "  hash_records_complete INTEGER NOT NULL DEFAULT 0,",
    "  unresolved_calls_complete INTEGER NOT NULL DEFAULT 0",
    ");",
    "CREATE TABLE IF NOT EXISTS index_checkout (",
    "  project TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE,",
    "  indexed_checkout_sha TEXT NOT NULL",
    ");"
);
pub const FTS: &str = concat!(
    "CREATE VIRTUAL TABLE IF NOT EXISTS nodes_fts USING fts5(",
    "  name, qualified_name, label, file_path, body,",
    "  content='',",
    "  tokenize='unicode61 remove_diacritics 2'",
    ");"
);
pub const INDEXES: &str = concat!(
    "CREATE INDEX IF NOT EXISTS idx_nodes_label ON nodes(project, label);",
    "CREATE INDEX IF NOT EXISTS idx_nodes_name ON nodes(project, name);",
    "CREATE INDEX IF NOT EXISTS idx_nodes_file ON nodes(project, file_path);",
    "CREATE INDEX IF NOT EXISTS idx_edges_source ON edges(source_id, type);",
    "CREATE INDEX IF NOT EXISTS idx_edges_target ON edges(target_id, type);",
    "CREATE INDEX IF NOT EXISTS idx_edges_type ON edges(project, type);",
    "CREATE INDEX IF NOT EXISTS idx_edges_target_type ON edges(project, target_id, type);",
    "CREATE INDEX IF NOT EXISTS idx_edges_source_type ON edges(project, source_id, type);",
    "CREATE INDEX IF NOT EXISTS idx_edges_url_path ON edges(project, url_path_gen);"
);
pub const DROP_INDEXES: &str = concat!(
    "DROP INDEX IF EXISTS idx_nodes_label;",
    "DROP INDEX IF EXISTS idx_nodes_name;",
    "DROP INDEX IF EXISTS idx_nodes_file;",
    "DROP INDEX IF EXISTS idx_edges_source;",
    "DROP INDEX IF EXISTS idx_edges_target;",
    "DROP INDEX IF EXISTS idx_edges_type;",
    "DROP INDEX IF EXISTS idx_edges_target_type;",
    "DROP INDEX IF EXISTS idx_edges_source_type;"
);
pub fn edges_current(db: &Connection) -> bool {
    db.prepare("SELECT local_name_gen FROM edges LIMIT 0;")
        .is_ok()
}
pub fn schema(db: &Connection) -> Result<(), &'static str> {
    db.execute_batch(DDL).map_err(|_| "exec")?;
    let mut stmt = db
        .prepare("PRAGMA table_info(index_coverage_meta);")
        .map_err(|_| "coverage meta schema prepare")?;
    let columns = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|_| "coverage meta schema scan")?;
    let mut have = false;
    for name in columns {
        have |= name.map_err(|_| "coverage meta schema scan")?
            == "unresolved_calls_complete";
    }
    drop(stmt);
    if !have {
        db.execute_batch("ALTER TABLE index_coverage_meta ADD COLUMN unresolved_calls_complete INTEGER NOT NULL DEFAULT 0;").map_err(|_|"exec")?;
    }
    if !edges_current(db) {
        return Err("incompatible");
    }
    let _ = db.execute_batch(FTS);
    db.execute_batch(INDEXES).map_err(|_| "exec")
}
pub fn split(input: &[u8]) -> Vec<u8> {
    if input.is_empty() || input.len() >= 2047 {
        return input.to_vec();
    }
    let mut out = input.to_vec();
    out.push(b' ');
    for (i, &c) in input.iter().enumerate() {
        if out.len() >= 2046 {
            break;
        }
        if i != 0
            && c.is_ascii_uppercase()
            && (input[i - 1].is_ascii_lowercase()
                || input[i - 1].is_ascii_uppercase()
                    && input.get(i + 1).is_some_and(u8::is_ascii_lowercase))
        {
            out.push(b' ')
        }
        out.push(c)
    }
    out
}
pub fn cosine(a: &[i8], b: &[i8]) -> f64 {
    if a.len() != b.len() {
        return 0.0;
    }
    let (mut dot, mut aa, mut bb) = (0i32, 0i32, 0i32);
    for (&x, &y) in a.iter().zip(b) {
        let (x, y) = (i32::from(x), i32::from(y));
        dot = dot.wrapping_add(x * y);
        aa = aa.wrapping_add(x * x);
        bb = bb.wrapping_add(y * y);
    }
    let denom = f64::from(aa).sqrt() * f64::from(bb).sqrt();
    if denom > 1e-10 {
        f64::from(dot) / denom
    } else {
        0.0
    }
}
pub fn immutable(path: &[u8]) -> Option<std::ffi::CString> {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut uri = b"file://".to_vec();
    if !path.starts_with(b"/") {
        uri.push(b'/')
    }
    for &v in path {
        if v == 92 {
            uri.push(b'/')
        } else if v.is_ascii_alphanumeric() || b"/.-_~:".contains(&v) {
            uri.push(v)
        } else {
            uri.extend_from_slice(&[
                b'%',
                HEX[(v >> 4) as usize],
                HEX[(v & 15) as usize],
            ])
        }
        if uri.len() >= 3136 {
            return None;
        }
    }
    uri.extend_from_slice(b"?immutable=1");
    if uri.len() >= 3136 {
        return None;
    }
    std::ffi::CString::new(uri).ok()
}
