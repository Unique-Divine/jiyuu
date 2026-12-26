pub(crate) const PREVIOUS: &str = "SELECT v FROM store_meta WHERE k = ?1;";
pub(crate) const WIPE_EDGES: &str = "DELETE FROM edges WHERE project = ?1;";
pub(crate) const WIPE_NODES: &str = "DELETE FROM nodes WHERE project = ?1;";
pub(crate) const SET_FINGERPRINT: &str =
    "INSERT OR REPLACE INTO store_meta (k, v) VALUES (?1, ?2);";
pub(crate) const CHECKOUT_WRITE: &str = concat!(
    "INSERT INTO index_checkout (project, indexed_checkout_sha) ",
    "VALUES (?1, ?2) ON CONFLICT(project) DO UPDATE SET ",
    "indexed_checkout_sha=?2;"
);
pub(crate) const CHECKOUT_DELETE: &str =
    "DELETE FROM index_checkout WHERE project = ?1;";
pub(crate) const INDEX_CANDIDATES: &str = concat!(
    "INSERT OR IGNORE INTO index_unresolved_candidates(project, candidate, rel_path) ",
    "SELECT c.project, CASE WHEN j.type != 'object' OR ",
    "json_extract(CASE WHEN j.type = 'object' THEN j.value ELSE '{}' END, '$.truncated') = 1 ",
    "THEN '' ",
    "ELSE json_extract(CASE WHEN j.type = 'object' THEN j.value ELSE '{}' END, '$.candidate') ",
    "END, c.rel_path ",
    "FROM index_coverage c, json_each(CASE ",
    "WHEN json_valid(c.detail) THEN CASE WHEN json_type(c.detail) = 'array' ",
    "THEN c.detail ELSE '[{\"truncated\":true}]' END ",
    "ELSE '[{\"truncated\":true}]' END) j ",
    "WHERE c.project = ?1 AND c.kind = 'unresolved_calls' AND ",
    "(j.type != 'object' OR json_extract(CASE WHEN j.type = 'object' THEN j.value ELSE '{}' ",
    "END, '$.truncated') = 1 OR ",
    "(json_type(CASE WHEN j.type = 'object' THEN j.value ELSE '{}' END, '$.candidate') = ",
    "'text' AND ",
    "length(json_extract(CASE WHEN j.type = 'object' THEN j.value ELSE '{}' END, ",
    "'$.candidate')) > 0));"
);
pub(crate) const META_DELETE: &str =
    "DELETE FROM index_coverage_meta WHERE project = ?1;";
pub(crate) const META_WRITE: &str = concat!(
    "INSERT INTO index_coverage_meta ",
    "(project, generation, index_mode, recorded_at, recording_status, ",
    " ignored_files_stored, ignored_files_total, coverage_version, ",
    " hash_records_complete, unresolved_calls_complete) ",
    "VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) ",
    "ON CONFLICT(project) DO UPDATE SET generation=?2, index_mode=?3, ",
    "recorded_at=?4, recording_status=?5, ignored_files_stored=?6, ",
    "ignored_files_total=?7, coverage_version=?8, hash_records_complete=?9, ",
    "unresolved_calls_complete=?10;"
);
pub(crate) const CLEAR_CANDIDATES: &str =
    "DELETE FROM index_unresolved_candidates WHERE project = ?1;";
pub(crate) const CLEAR_ROWS: &str =
    "DELETE FROM index_coverage WHERE project = ?1;";
pub(crate) const INSERT: &str = concat!(
    "INSERT OR REPLACE INTO index_coverage (project, rel_path, kind, detail) ",
    "VALUES (?1, ?2, ?3, ?4);"
);
pub(crate) const PRUNE: &str = concat!(
    "DELETE FROM index_coverage WHERE project = ?1 ",
    "AND kind NOT LIKE 'not_indexed%' AND rel_path NOT IN ",
    "(SELECT rel_path FROM file_hashes WHERE project = ?1);"
);
pub(crate) const PATH: &str = concat!(
    "SELECT rel_path, kind, detail FROM index_coverage ",
    "WHERE project = ?1 AND (rel_path = ?2 OR ",
    " (kind = 'not_indexed_dir' AND length(rel_path) < length(?2) ",
    "  AND substr(?2, 1, length(rel_path)) = rel_path ",
    "  AND substr(?2, length(rel_path) + 1, 1) = '/')) ",
    "ORDER BY length(rel_path) DESC, rel_path, kind;"
);
pub(crate) const SCOPE: &str = concat!(
    "SELECT rel_path, kind, detail FROM index_coverage ",
    "WHERE project = ?1 AND (length(?2) = 0 OR rel_path = ?2 OR ",
    " (length(rel_path) > length(?2) ",
    "  AND substr(rel_path, 1, length(?2)) = ?2 ",
    "  AND substr(rel_path, length(?2) + 1, 1) = '/') OR ",
    " (kind = 'not_indexed_dir' AND length(rel_path) < length(?2) ",
    "  AND substr(?2, 1, length(rel_path)) = rel_path ",
    "  AND substr(?2, length(rel_path) + 1, 1) = '/')) ",
    "ORDER BY rel_path, kind;"
);
pub(crate) const UNRESOLVED: &str = concat!(
    "SELECT rel_path, kind, detail FROM index_coverage ",
    "WHERE project = ?1 AND rel_path = ?2 ",
    "AND kind = 'unresolved_calls';"
);
pub(crate) const HAS_CANDIDATE: &str = concat!(
    "SELECT 1 FROM index_unresolved_candidates ",
    "WHERE project = ?1 AND candidate IN ('', ?2) LIMIT 1;"
);
pub(crate) const CHECKOUT: &str =
    "SELECT indexed_checkout_sha FROM index_checkout WHERE project = ?1;";
pub(crate) const META: &str = concat!(
    "SELECT project, generation, index_mode, recorded_at, recording_status, ",
    "ignored_files_stored, ignored_files_total, coverage_version, ",
    "hash_records_complete, unresolved_calls_complete ",
    "FROM index_coverage_meta WHERE project = ?1;"
);
pub(crate) const LEGACY_META: &str = concat!(
    "SELECT project, generation, index_mode, recorded_at, recording_status, ",
    "ignored_files_stored, ignored_files_total, coverage_version, ",
    "hash_records_complete, 0 FROM index_coverage_meta WHERE project = ?1;"
);
pub(crate) const ALL: &str = concat!(
    "SELECT rel_path, kind, detail FROM index_coverage ",
    "WHERE project = ?1 ORDER BY rel_path, kind;"
);
