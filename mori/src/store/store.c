/*
 * store.c — SQLite graph store implementation.
 *
 * Implements the opaque cbm_store_t handle with prepared statement caching,
 * schema initialization, and all CRUD operations for nodes, edges, projects,
 * file hashes, search, BFS traversal, and schema introspection.
 */

// for ISO timestamp

#include <limits.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include "foundation/constants.h"
#include "foundation/arena.h"
#include "foundation/hash_table.h"
#include "foundation/mem_core.h"
#include "foundation/sha256.h"

#include <math.h>

enum {
    ST_COL_1 = 1,
    ST_COL_2 = 2,
    ST_COL_3 = 3,
    ST_COL_4 = 4,
    ST_COL_5 = 5,
    ST_COL_6 = 6,
    ST_COL_7 = 7,
    ST_COL_8 = 8,
    ST_COL_9 = 9,
    ST_COL_10 = 10,
    ST_FOUND = -1,
    ST_BUF_16 = 16,
    ST_BUF_64 = 64,
    /* #1083: warn when a PASSIVE checkpoint sees a WAL this large (frames) but
     * can't reset it — ~1 GiB at a 4 KiB page, far past the healthy ~1000-frame
     * autocheckpoint, so it only fires under genuine starvation. */
    ST_WAL_STARVE_WARN_FRAMES = 262144,
    /* file: URI for the immutable read-only fallback. A path is at most
     * CBM_SZ_1K; percent-encoding can triple it, plus the "file://" prefix,
     * the "?immutable=1" suffix and a leading '/'. */
    ST_QUERY_URI_MAX = 3 * 1024 + 64,
    ST_GROWTH = 2,
    ST_MAX_DEGREE = 8192,
    ST_HALF_SEC = 500000,
    ST_RETRY_WAIT_US = 1000,
    ST_INIT_CAP_8 = 8,
    ST_INIT_CAP_16 = 16,
    ST_MAX_ROW_CHECK = 5,
    ST_NAME_RANGE_LETTERS = 3,  /* case-insensitive: letters expanded into case variants */
    ST_INIT_CAP_4 = 4,
    ST_MAX_SECTIONS = 16,
    /* SQLite database header (fileformat2 §1.3) */
    ST_DB_HEADER_LEN = 100,
    ST_HDR_WRITE_VERSION = 18, /* 1 = rollback journal, 2 = WAL */
    ST_HDR_READ_VERSION = 19,
    ST_HDR_ROLLBACK = 1,
    ST_HDR_CHANGE_COUNTER = 24,
    ST_HDR_PAGE_COUNT = 28,
    ST_BE_SHIFT_8 = 8,
    ST_BE_SHIFT_16 = 16,
    ST_BE_SHIFT_24 = 24,
};

#define SLEN(s) (sizeof(s) - 1)
#include "store/store.h"

#if UINTPTR_MAX == UINT64_MAX
_Static_assert(sizeof(cbm_node_t) == 64 && _Alignof(cbm_node_t) == 8 &&
                   offsetof(cbm_node_t, id) == 0 && offsetof(cbm_node_t, project) == 8 &&
                   offsetof(cbm_node_t, label) == 16 && offsetof(cbm_node_t, name) == 24 &&
                   offsetof(cbm_node_t, qualified_name) == 32 &&
                   offsetof(cbm_node_t, file_path) == 40 &&
                   offsetof(cbm_node_t, start_line) == 48 && offsetof(cbm_node_t, end_line) == 52 &&
                   offsetof(cbm_node_t, properties_json) == 56,
               "Rust file-outline node layout");
/* Keep in sync with compare_graphs.rs and architecture/native.rs. */
_Static_assert(sizeof(cbm_graph_node_identity_t) == 24 &&
                   sizeof(cbm_graph_edge_identity_t) == 64 &&
                   offsetof(cbm_graph_edge_identity_t, type) == 48 &&
                   sizeof(cbm_graph_compare_project_t) == 176 &&
                   offsetof(cbm_graph_compare_project_t, node_count) == 160 &&
                   sizeof(cbm_graph_compare_result_t) == 384 &&
                   offsetof(cbm_graph_compare_result_t, nodes_added_total) == 352,
               "Rust compare_graphs layout");
_Static_assert(sizeof(cbm_label_count_t) == 32 && sizeof(cbm_type_count_t) == 32 &&
                   sizeof(cbm_schema_info_t) == 96 &&
                   offsetof(cbm_schema_info_t, rel_patterns) == 32,
               "Rust get_architecture schema layout");
_Static_assert(sizeof(cbm_language_count_t) == 16 && sizeof(cbm_package_summary_t) == 24 &&
                   sizeof(cbm_entry_point_t) == 24 && sizeof(cbm_route_info_t) == 24 &&
                   sizeof(cbm_hotspot_t) == 24 && sizeof(cbm_cross_pkg_boundary_t) == 24 &&
                   sizeof(cbm_package_layer_t) == 24 && sizeof(cbm_cluster_info_t) == 80 &&
                   offsetof(cbm_cluster_info_t, cohesion) == 24 &&
                   sizeof(cbm_file_tree_entry_t) == 24 &&
                   sizeof(cbm_architecture_info_t) == 120 &&
                   offsetof(cbm_architecture_info_t, language_count) == 80 &&
                   offsetof(cbm_architecture_info_t, file_tree_count) == 116,
               "Rust get_architecture layout");
/* Keep in sync with graph_queries/{native,query,schema}.rs. */
_Static_assert(sizeof(cbm_search_params_t) == 120 &&
                   offsetof(cbm_search_params_t, min_degree) == 56 &&
                   offsetof(cbm_search_params_t, exclude_entry_points) == 72 &&
                   offsetof(cbm_search_params_t, kind) == 104 &&
                   sizeof(cbm_search_result_t) == 88 &&
                   offsetof(cbm_search_result_t, in_degree) == 64 &&
                   sizeof(cbm_search_output_t) == 16 &&
                   offsetof(cbm_search_output_t, total) == 12 && sizeof(cbm_node_hop_t) == 72 &&
                   sizeof(cbm_traverse_result_t) == 96 &&
                   offsetof(cbm_traverse_result_t, visited) == 64 &&
                   sizeof(cbm_vector_result_t) == 48 && offsetof(cbm_vector_result_t, score) == 40,
               "Rust search_graph layout");
#endif

#include "store/fts_writer_internal.h"
#include "store/graph_mem.h"

#include <stdatomic.h>
#include "foundation/compat_fs.h"
#include "foundation/platform.h"
#include "foundation/compat.h"
#include "foundation/log.h"
#include "foundation/mem_core.h"
#include "foundation/compat_regex.h"
#include "foundation/mem_core.h" /* cbm_alloc: pattern buffers */
#include "foundation/sanitized.h"
#include "foundation/str_util.h"

#include <sqlite3.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

/* ── Internal store structure ───────────────────────────────────── */

struct cbm_store {
    sqlite3 *db;
    const void *progress_owner; /* exclusive native progress guard token */
    const char *db_path;        /* heap-allocated, or NULL for :memory: */
    char errbuf[CBM_SZ_512];
    bool read_batch;                /* a read batch's transaction is open */
    uint64_t read_batch_started_ms; /* when it was last (re)begun */
    /* In-memory adjacency (graph_mem.h). Only a read-only query store of a
     * sealed (rollback-journal) DB qualifies, keyed by its generation and
     * file state (store_rollback_file_state). Acquired on the first walk,
     * released at close. */
    bool query_store;
    bool graph_mem_tried;
    cbm_graph_mem_t *graph_mem;
    cbm_graph_mem_types_t graph_mem_degree_mask; /* search's in_deg/out_deg types */

    /* Prepared statements (lazily initialized, cached for lifetime) */
    sqlite3_stmt *stmt_insert_edge;
    void *statement_cache; /* Borrowing Rust connection, dropped before DB close. */

    /* ADRs live in a per-project sidecar DB ("<db_path>.adr.db"), NOT in the
     * graph DB, so a reindex that rebuilds/replaces the graph DB never touches
     * them (removing the capture/re-apply race entirely). The read-write handle
     * is lazily opened on the first ADR write/migration and cached for the
     * store's lifetime; NULL for a :memory: store, where ADRs stay in the graph
     * DB (never file-swapped, no race). Reads open a short-lived read-only
     * handle so a query-only cache is never mutated. */
    sqlite3 *adr_db;
};

/* ── Helpers ────────────────────────────────────────────────────── */

void store_set_error(cbm_store_t *s, const char *msg) {
    snprintf(s->errbuf, sizeof(s->errbuf), "%s", msg);
}

void store_set_error_sqlite(cbm_store_t *s, const char *prefix) {
    snprintf(s->errbuf, sizeof(s->errbuf), "%s: %s", prefix, sqlite3_errmsg(s->db));
}

/* Like store_set_error_sqlite but reads the message from an explicit
 * connection — used for the ADR sidecar DB, whose errors do not live on
 * s->db. */
void store_set_error_sqlite_on(cbm_store_t *s, sqlite3 *db, const char *prefix) {
    snprintf(s->errbuf, sizeof(s->errbuf), "%s: %s", prefix, sqlite3_errmsg(db));
}

static int exec_sql(cbm_store_t *s, const char *sql) {
    if (!s || !s->db) {
        return CBM_STORE_ERR;
    }
    char *err = NULL;
    int rc = sqlite3_exec(s->db, sql, NULL, NULL, &err);
    if (rc != SQLITE_OK) {
        snprintf(s->errbuf, sizeof(s->errbuf), "exec: %s", err ? err : "unknown");
        sqlite3_free(err);
        return CBM_STORE_ERR;
    }
    return CBM_STORE_OK;
}

/* Duplicate a string onto the heap. */
static char *heap_strdup(const char *s) {
    if (!s) {
        return NULL;
    }
    size_t len = strlen(s);
    char *d = malloc(len + SKIP_ONE);
    if (d) {
        memcpy(d, s, len + SKIP_ONE);
    }
    return d;
}

/* Prepare a statement (cached). If already prepared, reset+clear. */
/* ── Read batch ────────────────────────────────────────────────────
 * A read tool issues thousands of small statements. In autocommit mode each
 * one takes and drops the database file lock and stats the journal and WAL
 * files — most of a whole-graph count(*)'s time. A read batch runs them in one
 * deferred read transaction, renewed every ST_READ_BATCH_MS at the next
 * statement: a writer never waits behind the batch much longer than that, and
 * every statement still reads data committed at most that long ago (while the
 * batch holds a rollback-journal database's shared lock, no commit happens).
 * Committing a read transaction is allowed with read statements still
 * stepping; their lock is then held until they finish, as before. */
enum { ST_READ_BATCH_MS = 100 };

bool cbm_store_read_batch_begin(cbm_store_t *s) {
    if (!s || !s->db || s->read_batch || !sqlite3_get_autocommit(s->db)) {
        return false;
    }
    if (sqlite3_exec(s->db, "BEGIN DEFERRED;", NULL, NULL, NULL) != SQLITE_OK) {
        return false;
    }
    s->read_batch = true;
    s->read_batch_started_ms = cbm_now_ms();
    return true;
}

void cbm_store_read_batch_end(cbm_store_t *s) {
    if (!s || !s->read_batch) {
        return;
    }
    s->read_batch = false;
    if (s->db && !sqlite3_get_autocommit(s->db)) {
        (void)sqlite3_exec(s->db, "COMMIT;", NULL, NULL, NULL);
    }
}

void cbm_store_read_batch_expire_for_test(cbm_store_t *s) {
    if (s && s->read_batch) {
        uint64_t now = cbm_now_ms();
        s->read_batch_started_ms = now > ST_READ_BATCH_MS ? now - ST_READ_BATCH_MS : 0;
    }
}

extern void store_drop_statement_cache(void *cache);

void **store_statement_cache(cbm_store_t *s) {
    return &s->statement_cache;
}

void read_batch_renew(cbm_store_t *s) {
    if (!s->read_batch || cbm_now_ms() - s->read_batch_started_ms < ST_READ_BATCH_MS) {
        return;
    }
    cbm_store_read_batch_end(s);
    (void)cbm_store_read_batch_begin(s);
}

sqlite3_stmt **store_edge_slot(cbm_store_t *s) {
    return &s->stmt_insert_edge;
}

/* Get ISO-8601 timestamp. */
void iso_now(char *buf, size_t sz) {
    time_t t = time(NULL);
    struct tm tm;
    cbm_gmtime_r(&t, &tm);
    (void)strftime(buf, sz, "%Y-%m-%dT%H:%M:%SZ",
                   &tm); // cert-err33-c: strftime only fails if buffer is too small — 21-byte ISO
                         // timestamp always fits in caller-provided buffers
}

/* ── Schema ─────────────────────────────────────────────────────── */

bool cbm_store_edges_schema_current(cbm_store_t *s) {
    sqlite3_stmt *probe = NULL;
    if (!s || !s->db ||
        sqlite3_prepare_v2(s->db, "SELECT local_name_gen FROM edges LIMIT 0;", CBM_NOT_FOUND,
                           &probe, NULL) != SQLITE_OK) {
        sqlite3_finalize(probe);
        return false;
    }
    sqlite3_finalize(probe);
    return true;
}

static int init_schema(cbm_store_t *s) {
    const char *ddl =
        "CREATE TABLE IF NOT EXISTS projects ("
        "  name TEXT PRIMARY KEY,"
        "  indexed_at TEXT NOT NULL,"
        "  root_path TEXT NOT NULL"
        ");"
        "CREATE TABLE IF NOT EXISTS file_hashes ("
        "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,"
        "  rel_path TEXT NOT NULL,"
        "  sha256 TEXT NOT NULL,"
        "  mtime_ns INTEGER NOT NULL DEFAULT 0,"
        "  size INTEGER NOT NULL DEFAULT 0,"
        "  PRIMARY KEY (project, rel_path)"
        ");"
        "CREATE TABLE IF NOT EXISTS nodes ("
        "  id INTEGER PRIMARY KEY AUTOINCREMENT,"
        "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,"
        "  label TEXT NOT NULL,"
        "  name TEXT NOT NULL,"
        "  qualified_name TEXT NOT NULL,"
        "  file_path TEXT DEFAULT '',"
        "  start_line INTEGER DEFAULT 0,"
        "  end_line INTEGER DEFAULT 0,"
        "  properties TEXT DEFAULT '{}',"
        "  UNIQUE(project, qualified_name)"
        ");"
        /* local_name_gen (#768): IMPORTS edges carry one imported symbol's
         * local_name each, so uniqueness must discriminate on it — two named
         * imports from the same specifier are distinct edges. Non-IMPORTS
         * edges get '' (NOT NULL: NULLs never conflict in a UNIQUE index,
         * which would break their dedup entirely). Mirrors the graph-buffer
         * dedup key (make_edge_key) and the raw dump writer's DDL + hand-
         * built sqlite_autoindex_edges_1 (internal/cbm/sqlite_writer.c) —
         * keep all three in sync. */
        "CREATE TABLE IF NOT EXISTS edges ("
        "  id INTEGER PRIMARY KEY AUTOINCREMENT,"
        "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,"
        "  source_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,"
        "  target_id INTEGER NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,"
        "  type TEXT NOT NULL,"
        "  properties TEXT DEFAULT '{}',"
        "  url_path_gen TEXT GENERATED ALWAYS AS (json_extract(properties,'$.url_path')),"
        "  local_name_gen TEXT GENERATED ALWAYS AS (CASE WHEN type='IMPORTS'"
        "    THEN coalesce(json_extract(properties,'$.local_name'),'') ELSE '' END),"
        "  UNIQUE(source_id, target_id, type, local_name_gen)"
        ");"
        "CREATE TABLE IF NOT EXISTS project_summaries ("
        "  project TEXT PRIMARY KEY,"
        "  summary TEXT NOT NULL,"
        "  source_hash TEXT NOT NULL,"
        "  created_at TEXT NOT NULL,"
        "  updated_at TEXT NOT NULL"
        ");"
        /* One row per file: its serialized cross-file LSP surface + the
         * closure-repair metadata (surface hash, referenced-name bloom,
         * governing-config context). Written at publication from exactly the
         * def set pass_lsp_cross registered, so an incremental run can
         * rehydrate the cross registries for files it does not re-parse.
         * Deliberately SEPARATE from the graph tables (like index_coverage):
         * this is resolution input, not part of the graph. */
        "CREATE TABLE IF NOT EXISTS lsp_surface ("
        "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,"
        "  rel_path TEXT NOT NULL,"
        "  surface_sha TEXT NOT NULL,"
        "  defs_json TEXT NOT NULL,"
        "  ref_bloom BLOB,"
        "  config_ctx TEXT NOT NULL DEFAULT '',"
        "  PRIMARY KEY (project, rel_path)"
        ");"
        /* Best-effort indexing-coverage signal (#963). One row per file the
         * indexer could not fully cover. `kind` says which of three things
         * happened, and `detail` means something different in each:
         *
         *   "parse_partial"   the file WAS indexed, but the parse tree had
         *                     ERROR/MISSING regions. detail = 1-based line
         *                     ranges, "start-end,start-end", with an optional
         *                     trailing "+<N>" saying N more ranges were dropped
         *                     by the producer's cap. Read those lines.
         *   "parse_unusable"  the file WAS indexed, but one range covers 80% or
         *                     more of it, so naming the lines is useless advice.
         *                     detail = the same range string. Read the source.
         *   a skip phase      the file was NOT indexed at all: "read",
         *                     "extract" or "oversized". detail = the reason.
         *
         * The first two are easy to confuse with the third, and the difference
         * matters to a reader: a skipped file is absent from the graph, while
         * the other two are present but incomplete. Name a new kind so that
         * distinction stays obvious — "parse_failed" would read as a skip.
         *
         * Deliberately SEPARATE from the graph tables: coverage is metadata
         * about the graph, not part of it. */
        "CREATE TABLE IF NOT EXISTS index_coverage ("
        "  project TEXT NOT NULL,"
        "  rel_path TEXT NOT NULL,"
        "  kind TEXT NOT NULL,"
        "  detail TEXT DEFAULT '',"
        "  PRIMARY KEY (project, rel_path, kind)"
        ");"
        "CREATE INDEX IF NOT EXISTS idx_index_coverage_project_kind "
        "ON index_coverage(project, kind);"
        /* Derived candidate lookup: inbound traces read only this index, not
         * every file's diagnostic JSON. An empty candidate marks truncated or
         * malformed evidence, whose omitted candidates cannot be ruled out. */
        "CREATE TABLE IF NOT EXISTS index_unresolved_candidates ("
        "  project TEXT NOT NULL,"
        "  candidate TEXT NOT NULL,"
        "  rel_path TEXT NOT NULL,"
        "  kind TEXT NOT NULL DEFAULT 'unresolved_calls' CHECK(kind='unresolved_calls'),"
        "  PRIMARY KEY(project, candidate, rel_path),"
        "  FOREIGN KEY(project, rel_path, kind) "
        "    REFERENCES index_coverage(project, rel_path, kind) ON DELETE CASCADE"
        ");"
        /* Observed runtime calls (ingest_traces). Deliberately SEPARATE from
         * the graph tables (like index_coverage) and keyed by QUALIFIED NAME,
         * not node id: node ids are reassigned on every reindex, so id-keyed
         * observation would silently rot — qualified names survive by
         * construction and join at read time. One row per (caller, callee,
         * run label); count accumulates across ingests of the same run. */
        "CREATE TABLE IF NOT EXISTS observed_calls ("
        "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,"
        "  caller_qn TEXT NOT NULL,"
        "  callee_qn TEXT NOT NULL,"
        "  label TEXT NOT NULL DEFAULT '',"
        "  count INTEGER NOT NULL DEFAULT 1,"
        "  first_seen TEXT NOT NULL,"
        "  last_seen TEXT NOT NULL,"
        "  PRIMARY KEY (project, caller_qn, callee_qn, label)"
        ");"
        /* Whole observed journeys, kept alongside the pair decomposition so
         * the Flows view can show "this path actually ran", not only
         * per-edge markers. path_json is the JSON array of qualified names. */
        "CREATE TABLE IF NOT EXISTS observed_paths ("
        "  project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,"
        "  label TEXT NOT NULL DEFAULT '',"
        "  path_json TEXT NOT NULL,"
        "  count INTEGER NOT NULL DEFAULT 1,"
        "  first_seen TEXT NOT NULL,"
        "  last_seen TEXT NOT NULL,"
        "  PRIMARY KEY (project, label, path_json)"
        ");"
        /* One row per completed coverage persistence attempt. Kept separate
         * from projects so existing graph/artifact schema stays compatible and
         * a missing row unambiguously means coverage metadata is unavailable. */
        "CREATE TABLE IF NOT EXISTS index_coverage_meta ("
        "  project TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE,"
        "  generation TEXT NOT NULL,"
        "  index_mode TEXT NOT NULL,"
        "  recorded_at TEXT NOT NULL,"
        "  recording_status TEXT NOT NULL,"
        "  ignored_files_stored INTEGER NOT NULL DEFAULT 0,"
        "  ignored_files_total INTEGER NOT NULL DEFAULT 0,"
        "  coverage_version INTEGER NOT NULL DEFAULT 1,"
        "  hash_records_complete INTEGER NOT NULL DEFAULT 0,"
        "  unresolved_calls_complete INTEGER NOT NULL DEFAULT 0"
        ");"
        /* BT-240: the checkout an index was built from. A table of its own,
         * not an index_coverage_meta column: it is source identity, which the
         * pinned graph-digest tables deliberately do not bind, and a new
         * table needs no migration of existing databases. */
        "CREATE TABLE IF NOT EXISTS index_checkout ("
        "  project TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE,"
        "  indexed_checkout_sha TEXT NOT NULL"
        ");";

    int rc = exec_sql(s, ddl);
    if (rc != CBM_STORE_OK) {
        return rc;
    }

    /* Existing writable stores retain their ordinary coverage metadata, but
     * unresolved capture is untrusted until a full generation records it. */
    sqlite3_stmt *coverage_columns = NULL;
    if (sqlite3_prepare_v2(s->db, "PRAGMA table_info(index_coverage_meta);", CBM_NOT_FOUND,
                           &coverage_columns, NULL) != SQLITE_OK) {
        store_set_error_sqlite(s, "coverage meta schema prepare");
        return CBM_STORE_ERR;
    }
    bool have_unresolved_complete = false;
    int column_rc;
    while ((column_rc = sqlite3_step(coverage_columns)) == SQLITE_ROW) {
        const char *name = (const char *)sqlite3_column_text(coverage_columns, SKIP_ONE);
        if (name && strcmp(name, "unresolved_calls_complete") == 0) {
            have_unresolved_complete = true;
        }
    }
    sqlite3_finalize(coverage_columns);
    if (column_rc != SQLITE_DONE) {
        store_set_error_sqlite(s, "coverage meta schema scan");
        return CBM_STORE_ERR;
    }
    if (!have_unresolved_complete &&
        exec_sql(s, "ALTER TABLE index_coverage_meta ADD COLUMN "
                    "unresolved_calls_complete INTEGER NOT NULL DEFAULT 0;") != CBM_STORE_OK) {
        return CBM_STORE_ERR;
    }

    /* Schema-compat probe (#768): DBs created before the local_name_gen
     * discriminator still enforce UNIQUE(source_id,target_id,type) and lack
     * the column — the widened upsert in cbm_store_insert_edge can neither
     * prepare nor let two named imports coexist against them. SQLite cannot
     * ALTER a table-level UNIQUE constraint in place, so fail the open:
     * callers already treat an unopenable DB as incompatible (a full index
     * deletes + rebuilds it, artifact import refuses and falls back to a
     * reindex). Read-only query opens skip init_schema and keep working. */
    if (!cbm_store_edges_schema_current(s)) {
        cbm_log_warn("store.schema", "result", "incompatible", "missing", "edges.local_name_gen");
        return CBM_STORE_ERR;
    }

    /* FTS5 contentless virtual table for BM25 full-text search.
     * Contentless (content='') means FTS5 stores only the inverted index,
     * not a copy of the source text — required for camelCase tokenization
     * because we feed it `cbm_camel_split(name)` at insert time but want
     * queries to match against the split tokens, not the original.
     * Fails silently if FTS5 is not compiled in (SQLITE_ENABLE_FTS5).
     *
     * `body` (#518/#519) carries each node's prose — its docstring — so a
     * question phrased in words rather than identifiers still finds the node.
     * It is deliberately NOT an index-format change: IF NOT EXISTS leaves a
     * legacy four-column table exactly as it is, cbm_store_fts_rebuild()
     * probes for the column before naming it, and bm25()'s surplus weight is
     * inert on a table that has no fifth column.  A database written by an
     * older build therefore keeps opening and searching — without prose —
     * instead of forcing every user to reindex. */
    {
        char *fts_err = NULL;
        int fts_rc = sqlite3_exec(s->db,
                                  "CREATE VIRTUAL TABLE IF NOT EXISTS nodes_fts USING fts5("
                                  "  name, qualified_name, label, file_path, body,"
                                  "  content='',"
                                  "  tokenize='unicode61 remove_diacritics 2'"
                                  ");",
                                  NULL, NULL, &fts_err);
        if (fts_rc != SQLITE_OK && fts_err) {
            sqlite3_free(fts_err);
        }
    }
    return CBM_STORE_OK;
}

/* Format diagnostics on the store while the caller still owns its transaction. */
static void fts_report_error(cbm_store_t *s, const char *context, const char *message) {
    snprintf(s->errbuf, sizeof(s->errbuf), "%s: %s", context, message ? message : "unknown");
}

static int store_fts_rebuild(cbm_store_t *s, const char *project, int64_t after_id,
                             bool closure_refresh) {
    if (!s || !s->db) {
        return CBM_STORE_ERR;
    }
    cbm_log_info("store.fts_rebuild", "implementation", "rust", "mode",
                 closure_refresh || project ? "closure" : "full");
    return mori_fts_write(s, s->db, project, after_id, closure_refresh, fts_report_error);
}

int cbm_store_fts_rebuild(cbm_store_t *s, const char *project, int64_t after_id) {
    return store_fts_rebuild(s, project, after_id, false);
}

static int create_user_indexes(cbm_store_t *s) {
    const char *sql =
        "CREATE INDEX IF NOT EXISTS idx_nodes_label ON nodes(project, label);"
        "CREATE INDEX IF NOT EXISTS idx_nodes_name ON nodes(project, name);"
        "CREATE INDEX IF NOT EXISTS idx_nodes_file ON nodes(project, file_path);"
        "CREATE INDEX IF NOT EXISTS idx_edges_source ON edges(source_id, type);"
        "CREATE INDEX IF NOT EXISTS idx_edges_target ON edges(target_id, type);"
        "CREATE INDEX IF NOT EXISTS idx_edges_type ON edges(project, type);"
        "CREATE INDEX IF NOT EXISTS idx_edges_target_type ON edges(project, target_id, type);"
        "CREATE INDEX IF NOT EXISTS idx_edges_source_type ON edges(project, source_id, type);"
        "CREATE INDEX IF NOT EXISTS idx_edges_url_path ON edges(project, url_path_gen);";
    /* NOTE: a partial expression index on json_extract(properties,'$.is_entry_point')
     * was tried for arch_entry_points and REVERTED: json_extract in an index WHERE
     * aborts CREATE INDEX (and thus store open) on any row whose properties JSON is
     * malformed — and pre-fix databases contain such rows (see
     * pipeline_def_props_valid_json_when_oversized). Revisit only with a
     * json_valid()-guarded expression once legacy DBs have aged out. */
    return exec_sql(s, sql);
}

int64_t cbm_store_resolve_mmap_size(void) {
    enum { MMAP_DEFAULT = 67108864, BASE_10 = 10 }; /* default 64 MB; decimal radix */
    char buf[ST_BUF_64];
    if (cbm_safe_getenv("CBM_SQLITE_MMAP_SIZE", buf, sizeof(buf), NULL) == NULL) {
        return (int64_t)MMAP_DEFAULT;
    }
    char *end = NULL;
    long long parsed = strtoll(buf, &end, BASE_10);
    if (end == buf || *end != '\0') {
        /* Malformed — fall back to default rather than fail the store open. */
        return (int64_t)MMAP_DEFAULT;
    }
    if (parsed < 0) {
        return 0;
    }
    return (int64_t)parsed;
}

/* #1419: page cache for read-write on-disk connections, in SQLite's negative
 * KiB form. sqlite_writer.c gives every index 64 KiB pages, so SQLite's
 * default 2000 KiB holds only ~31 of them, while a delta's purge and patch
 * dirty pages across the node and edge tables and all of their indexes. The
 * transaction then spills dirty pages into the WAL and rewrites them over and
 * over (5.2 GiB of WAL writes for a one-line change on a 294 MB django index).
 * 64 MiB = 1024 pages, the budget bulk mode already used; the cache only grows
 * as pages are touched. Query connections keep the default. */
static const char ST_WRITE_CACHE_SQL[] = "PRAGMA cache_size = -65536;";

/* Configure connection pragmas.
 *   in_memory  — :memory: DB (synchronous OFF, no journal file).
 *   read_only  — query-only connection opened SQLITE_OPEN_READONLY. Runs
 *                ONLY non-writing pragmas (foreign_keys, temp_store,
 *                busy_timeout, mmap_size) and SKIPS journal_mode=WAL,
 *                wal_checkpoint and synchronous — those WRITE to the DB/WAL
 *                and would (a) mutate the DB on every read query and (b)
 *                fail on a read-only DB file / filesystem.
 * in_memory and read_only are mutually exclusive. */
static int configure_pragmas(cbm_store_t *s, bool in_memory, bool read_only, bool wait_for_lock) {
    /* Set this before any setup statement can touch the database. */
    if (sqlite3_busy_timeout(s->db, wait_for_lock && !in_memory ? 10000 : 0) != SQLITE_OK) {
        return CBM_STORE_ERR;
    }
    int rc = exec_sql(s, "PRAGMA foreign_keys = ON;");
    if (rc != CBM_STORE_OK) {
        return rc;
    }
    rc = exec_sql(s, "PRAGMA temp_store = MEMORY;");
    if (rc != CBM_STORE_OK) {
        return rc;
    }

    if (in_memory) {
        rc = exec_sql(s, "PRAGMA synchronous = OFF;");
    } else if (read_only) {
        /* Non-writing pragmas only — see the function comment. */
        char mmap_sql[ST_BUF_64];
        snprintf(mmap_sql, sizeof(mmap_sql), "PRAGMA mmap_size = %lld;",
                 (long long)cbm_store_resolve_mmap_size());
        rc = exec_sql(s, mmap_sql);
    } else {
        rc = exec_sql(s, "PRAGMA journal_mode = WAL;");
        if (rc != CBM_STORE_OK) {
            return rc;
        }
        /* Recover stale WAL from previous crash (best-effort).
         * PASSIVE never blocks readers and never ftruncates.
         * May fail with SQLITE_BUSY if another process holds a lock. */
        (void)sqlite3_exec(s->db, "PRAGMA wal_checkpoint(PASSIVE)", NULL, NULL, NULL);
        rc = exec_sql(s, "PRAGMA synchronous = NORMAL;");
        if (rc != CBM_STORE_OK) {
            return rc;
        }
        /* #1083: bound the WAL file so a checkpoint-starved log is physically
         * reclaimed the next time a checkpoint can reset it. Shared/live
         * checkpoints are PASSIVE (they never ftruncate — see
         * cbm_store_checkpoint's SIGBUS note), so without a size limit the -wal
         * file only ever grows; journal_size_limit truncates it back to N bytes
         * on the next successful
         * reset. N is far above the healthy WAL (~64 MiB: the default
         * 1000-page autocheckpoint at the 64 KiB page size sqlite_writer.c
         * gives every index), so normal indexing never triggers
         * truncate/regrow churn — it only fires after abnormal growth.
         * Shared/live paths do NOT use a TRUNCATE checkpoint: truncating the WAL
         * to zero can raise SIGBUS in a sibling process that has the DB mmap'd
         * on macOS. Exclusive staging publication seals separately below. */
        rc = exec_sql(s, "PRAGMA journal_size_limit = 268435456;"); /* 256 MiB */
        if (rc != CBM_STORE_OK) {
            return rc;
        }
        rc = exec_sql(s, ST_WRITE_CACHE_SQL);
        if (rc != CBM_STORE_OK) {
            return rc;
        }
        char mmap_sql[ST_BUF_64];
        snprintf(mmap_sql, sizeof(mmap_sql), "PRAGMA mmap_size = %lld;",
                 (long long)cbm_store_resolve_mmap_size());
        rc = exec_sql(s, mmap_sql);
    }
    return rc;
}

/* ── camelCase splitter for FTS5 indexing ───────────────────────── */

/* Emits the original identifier plus a space-separated split version, so FTS5's
 * whitespace tokenizer produces both `updateCloudClient` (exact match) and the
 * word tokens `update`, `cloud`, `client`.  Rules:
 *   1. insert space before an uppercase letter preceded by a lowercase letter
 *      ("updateCloud" → "update Cloud")
 *   2. insert space before an uppercase letter preceded by another uppercase
 *      but followed by a lowercase letter ("XMLParser" → "XML Parser", not
 *      "X M L Parser")
 * snake_case is already split by FTS5's unicode61 tokenizer on `_`. */
enum {
    CAMEL_SPLIT_BUF = 2048,
    SQLITE_AUTO_LEN = -1, /* sqlite3_result_text sentinel: use strlen(). */
    CAMEL_BUF_GUARD = 2,  /* reserve room for inserted space + NUL terminator. */
};

/* Denominator epsilon guard for double-precision cosine. */
#define CBM_STORE_DENOM_EPS_D 1e-10
#define CBM_STORE_DENOM_EPS_F 1e-10F
#define CBM_STORE_INT8_MAX 127.0F
#define CBM_STORE_UNIT_POS_F 1.0F
#define CBM_STORE_UNIT_POS_D 1.0

/* Module-local copy of SQLite's SQLITE_TRANSIENT sentinel ((void*)-1).
 * We construct it via memcpy from a volatile intptr_t sentinel so the
 * resulting expression isn't syntactically a direct int-to-ptr cast —
 * clang-tidy's performance-no-int-to-ptr sees the memcpy boundary and
 * doesn't flag it per-use-site. */
static sqlite3_destructor_type cbm_sqlite_transient_destructor(void) {
    static const volatile intptr_t raw = -1;
    sqlite3_destructor_type dtor = NULL;
    memcpy(&dtor, (const void *)&raw, sizeof(dtor));
    return dtor;
}
#define CBM_SQLITE_TRANSIENT (cbm_sqlite_transient_destructor())

/* True if we should insert a space BEFORE input[i] to split a camelCase word
 * boundary (lowercase→uppercase or uppercase-run→uppercase-then-lowercase). */
static bool camel_should_split(const char *input, int i) {
    if (i <= 0) {
        return false;
    }
    char curr = input[i];
    char prev = input[i - SKIP_ONE];
    char next = input[i + SKIP_ONE];
    if (curr >= 'A' && curr <= 'Z' && prev >= 'a' && prev <= 'z') {
        return true;
    }
    if (curr >= 'A' && curr <= 'Z' && prev >= 'A' && prev <= 'Z' && next >= 'a' && next <= 'z') {
        return true;
    }
    return false;
}

static void sqlite_camel_split(sqlite3_context *ctx, int argc, sqlite3_value **argv) {
    (void)argc;
    const char *input = (const char *)sqlite3_value_text(argv[0]);
    if (!input || !input[0]) {
        sqlite3_result_text(ctx, input ? input : "", SQLITE_AUTO_LEN, CBM_SQLITE_TRANSIENT);
        return;
    }
    char buf[CAMEL_SPLIT_BUF];
    int len = snprintf(buf, sizeof(buf), "%s ", input);
    if (len < 0 || len >= (int)sizeof(buf)) {
        /* Input too long — fall back to the original string unmodified. */
        sqlite3_result_text(ctx, input, SQLITE_AUTO_LEN, CBM_SQLITE_TRANSIENT);
        return;
    }
    for (int i = 0; input[i] && len < (int)sizeof(buf) - CAMEL_BUF_GUARD; i++) {
        if (camel_should_split(input, i)) {
            buf[len++] = ' ';
        }
        buf[len++] = input[i];
    }
    buf[len] = '\0';
    sqlite3_result_text(ctx, buf, len, CBM_SQLITE_TRANSIENT);
}

/* ── REGEXP function for SQLite ──────────────────────────────────── */

/* Destructor passed to sqlite3_set_auxdata — frees the cached compiled regex. */
static void regex_free_cb(void *p) {
    cbm_regex_t *re = (cbm_regex_t *)p;
    cbm_regfree(re);
    free(re);
}

/* Cache the compiled regex on argument slot 0 for the lifetime of the statement.
 * sqlite3_get_auxdata returns the cached pointer on subsequent rows (same parameter
 * value), so cbm_regcomp is called exactly once per statement instead of once per row. */
static void sqlite_regexp(sqlite3_context *ctx, int argc, sqlite3_value **argv) {
    (void)argc;
    const char *pattern = (const char *)sqlite3_value_text(argv[0]);
    const char *text = (const char *)sqlite3_value_text(argv[SKIP_ONE]);
    if (!pattern || !text) {
        sqlite3_result_int(ctx, 0);
        return;
    }

    cbm_regex_t *re = (cbm_regex_t *)sqlite3_get_auxdata(ctx, 0);
    if (!re) {
        re = malloc(sizeof(cbm_regex_t));
        if (!re) {
            sqlite3_result_error_nomem(ctx);
            return;
        }
        int rc = cbm_regcomp(re, pattern, CBM_REG_EXTENDED | CBM_REG_NOSUB);
        if (rc != 0) {
            free(re);
            sqlite3_result_error(ctx,
                                 rc == CBM_REG_ETOOBIG ? CBM_REG_ETOOBIG_REASON : "invalid regex",
                                 CBM_NOT_FOUND);
            return;
        }
        sqlite3_set_auxdata(ctx, 0, re, regex_free_cb);
    }

    sqlite3_result_int(ctx, cbm_regexec(re, text, 0, NULL, 0) == 0 ? SKIP_ONE : 0);
}

/* Case-insensitive REGEXP variant — same auxdata caching strategy. */
static void sqlite_iregexp(sqlite3_context *ctx, int argc, sqlite3_value **argv) {
    (void)argc;
    const char *pattern = (const char *)sqlite3_value_text(argv[0]);
    const char *text = (const char *)sqlite3_value_text(argv[SKIP_ONE]);
    if (!pattern || !text) {
        sqlite3_result_int(ctx, 0);
        return;
    }

    cbm_regex_t *re = (cbm_regex_t *)sqlite3_get_auxdata(ctx, 0);
    if (!re) {
        re = malloc(sizeof(cbm_regex_t));
        if (!re) {
            sqlite3_result_error_nomem(ctx);
            return;
        }
        int rc = cbm_regcomp(re, pattern, CBM_REG_EXTENDED | CBM_REG_NOSUB | CBM_REG_ICASE);
        if (rc != 0) {
            free(re);
            sqlite3_result_error(ctx,
                                 rc == CBM_REG_ETOOBIG ? CBM_REG_ETOOBIG_REASON : "invalid regex",
                                 CBM_NOT_FOUND);
            return;
        }
        sqlite3_set_auxdata(ctx, 0, re, regex_free_cb);
    }

    sqlite3_result_int(ctx, cbm_regexec(re, text, 0, NULL, 0) == 0 ? SKIP_ONE : 0);
}

/* Cosine similarity between two int8 BLOB vectors.
 * Returns float in [-1, 1].  Used for vector search at query time. */
static void sqlite_cosine_i8(sqlite3_context *ctx, int argc, sqlite3_value **argv) {
    (void)argc;
    if (sqlite3_value_type(argv[0]) != SQLITE_BLOB ||
        sqlite3_value_type(argv[SKIP_ONE]) != SQLITE_BLOB) {
        sqlite3_result_double(ctx, 0.0);
        return;
    }
    int len_a = sqlite3_value_bytes(argv[0]);
    int len_b = sqlite3_value_bytes(argv[SKIP_ONE]);
    if (len_a != len_b || len_a == 0) {
        sqlite3_result_double(ctx, 0.0);
        return;
    }
    const int8_t *a = (const int8_t *)sqlite3_value_blob(argv[0]);
    const int8_t *b = (const int8_t *)sqlite3_value_blob(argv[SKIP_ONE]);
    int32_t dot = 0;
    int32_t mag_a = 0;
    int32_t mag_b = 0;
    for (int i = 0; i < len_a; i++) {
        dot += (int32_t)a[i] * (int32_t)b[i];
        mag_a += (int32_t)a[i] * (int32_t)a[i];
        mag_b += (int32_t)b[i] * (int32_t)b[i];
    }
    double denom = sqrt((double)mag_a) * sqrt((double)mag_b);
    sqlite3_result_double(ctx, denom > CBM_STORE_DENOM_EPS_D ? (double)dot / denom : 0.0);
}

/* ── Lifecycle ──────────────────────────────────────────────────── */

/* SQLite authorizer: deny dangerous operations that could be exploited via
 * SQL injection through the Cypher→SQL translation layer. */
static int store_authorizer(void *user_data, int action, const char *p3, const char *p4,
                            const char *p5, const char *p6) {
    (void)user_data;
    (void)p3;
    (void)p4;
    (void)p5;
    (void)p6;
    switch (action) {
    case SQLITE_ATTACH: /* ATTACH DATABASE — could create/read arbitrary files */
    case SQLITE_DETACH: /* DETACH DATABASE */
        return SQLITE_DENY;
    default:
        return SQLITE_OK;
    }
}

static cbm_store_t *store_open_internal(const char *path, bool in_memory, bool create,
                                        bool wait_for_lock) {
    cbm_store_t *s = calloc(CBM_ALLOC_ONE, sizeof(cbm_store_t));
    if (!s) {
        return NULL;
    }

    int flags = SQLITE_OPEN_READWRITE | (create ? SQLITE_OPEN_CREATE : 0);
    if (in_memory) {
        flags |= SQLITE_OPEN_MEMORY;
    }

    char open_path[4096];
    const char *effective_path = path;
    if (path && !in_memory) {
        if (!cbm_path_for_file_api(path, open_path, sizeof(open_path))) {
            free(s);
            return NULL;
        }
        effective_path = open_path;
    }
    int rc = sqlite3_open_v2(effective_path, &s->db, flags, NULL);
    if (rc != SQLITE_OK) {
        sqlite3_close(s->db);
        free(s);
        return NULL;
    }

    if (path && !in_memory) {
        s->db_path = heap_strdup(path);
    }

    /* Security: block ATTACH/DETACH to prevent file creation via SQL injection.
     * The authorizer runs inside SQLite's query planner — no string-level bypass. */
    sqlite3_set_authorizer(s->db, store_authorizer, NULL);

    /* Register REGEXP function (SQLite doesn't have one built-in) */
    sqlite3_create_function(s->db, "regexp", ST_COL_2, SQLITE_UTF8 | SQLITE_DETERMINISTIC, NULL,
                            sqlite_regexp, NULL, NULL);
    /* Case-insensitive variant for search with case_sensitive=false */
    sqlite3_create_function(s->db, "iregexp", ST_COL_2, SQLITE_UTF8 | SQLITE_DETERMINISTIC, NULL,
                            sqlite_iregexp, NULL, NULL);
    /* Int8 cosine similarity for vector search */
    sqlite3_create_function(s->db, "cbm_cosine_i8", ST_COL_2, SQLITE_UTF8 | SQLITE_DETERMINISTIC,
                            NULL, sqlite_cosine_i8, NULL, NULL);
    /* camelCase splitter for FTS5 BM25 indexing */
    sqlite3_create_function(s->db, "cbm_camel_split", SKIP_ONE, SQLITE_UTF8 | SQLITE_DETERMINISTIC,
                            NULL, sqlite_camel_split, NULL, NULL);

    if (configure_pragmas(s, in_memory, false, wait_for_lock) != CBM_STORE_OK ||
        init_schema(s) != CBM_STORE_OK || create_user_indexes(s) != CBM_STORE_OK) {
        sqlite3_close(s->db);
        safe_str_free(&s->db_path);
        free(s);
        return NULL;
    }

    return s;
}

/* ── Shared page-cache slab ──────────────────────────────────────────
 *
 * Every request opens its own short-lived read-only store, and SQLite serves
 * that connection's page cache from the general allocator. Measured on native
 * Windows (#581): those blocks land in the allocator's MEDIUM size class, and a
 * handful of survivors pin a 512 KiB page each — 140 pages held ~1.4 MiB of
 * live data, roughly 2% occupancy, which no purge can reclaim because the pages
 * are in use rather than free. The arena census confirmed the allocator was
 * behaving correctly: zero free-committed slices, 58% already returned to the
 * OS. The problem was allocation SHAPE, not retention.
 *
 * Giving SQLite one contiguous slab to serve page cache from makes that memory
 * dense and bounded, and — because the slab is reused across connections —
 * removes the per-request churn that did the pinning. Costs a fixed upfront
 * commit, which is the point: bounded beats unbounded.
 *
 * Must run before SQLite initialises, so it is done once on the first open. */

cbm_store_t *cbm_store_open_memory(void) {
    return store_open_internal(":memory:", true, true, true);
}

cbm_store_t *cbm_store_open_path(const char *db_path) {
    if (!db_path) {
        return NULL;
    }
    return store_open_internal(db_path, false, true, true);
}

cbm_store_t *cbm_store_open_path_existing(const char *db_path) {
    return db_path ? store_open_internal(db_path, false, false, true) : NULL;
}

cbm_store_t *cbm_store_open_path_existing_nowait(const char *db_path) {
    return db_path ? store_open_internal(db_path, false, false, false) : NULL;
}

const char *cbm_store_db_path(const cbm_store_t *s) {
    return s ? s->db_path : NULL;
}

/* Build a SQLite "file:" URI with immutable=1 from a filesystem path.
 * immutable=1 bypasses WAL and locking and reads the main DB file directly —
 * used only as a fallback for read-only filesystems where the wal-index
 * (-shm) cannot be created. URI-special characters are percent-encoded.
 * Windows backslashes are normalized to '/', and a leading '/' is inserted
 * for drive-letter paths so the drive is not parsed as a URI authority.
 * Returns false if the output buffer is too small. */
static bool build_immutable_uri(const char *path, char *out, size_t out_sz) {
    static const char PREFIX[] = "file://";
    static const char SUFFIX[] = "?immutable=1";
    static const char HEX[] = "0123456789ABCDEF";
    size_t prefix_len = sizeof(PREFIX) - 1;
    size_t suffix_len = sizeof(SUFFIX) - 1;
    if (prefix_len + 1 > out_sz) {
        return false;
    }
    memcpy(out, PREFIX, prefix_len);
    size_t pos = prefix_len;

    /* Ensure the path component begins with '/' (POSIX absolute paths already
     * do; Windows "C:\..." gets a leading '/' -> "/C:/..."). */
    if (path[0] != '/') {
        if (pos + 1 >= out_sz) {
            return false;
        }
        out[pos++] = '/';
    }

    for (const unsigned char *p = (const unsigned char *)path; *p != '\0'; p++) {
        unsigned char c = *p;
        if (c == '\\') {
            c = '/'; /* normalize Windows separators */
        }
        bool safe = (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') ||
                    c == '/' || c == '.' || c == '-' || c == '_' || c == '~' || c == ':';
        if (safe) {
            if (pos + 1 >= out_sz) {
                return false;
            }
            out[pos++] = (char)c;
        } else {
            if (pos + 3 >= out_sz) {
                return false;
            }
            out[pos++] = '%';
            out[pos++] = HEX[(c >> 4) & 0xF];
            out[pos++] = HEX[c & 0xF];
        }
    }

    if (pos + suffix_len + 1 > out_sz) {
        return false;
    }
    memcpy(out + pos, SUFFIX, suffix_len);
    pos += suffix_len;
    out[pos] = '\0';
    return true;
}

/* Query tools open the project DB READ-ONLY: a read query must never
 * mutate the DB (the previous READWRITE open + WAL write-pragmas did),
 * and must work on a read-only DB file / filesystem.
 *
 * Try a plain READONLY open first — on a normal writable filesystem this
 * reads WAL frames correctly via the -shm wal-index. SQLite opens lazily,
 * so a read-only-filesystem failure (cannot create -shm for a WAL-mode
 * DB) surfaces on first access, not at open time; we probe with a trivial
 * read to force it. If the probe fails, retry once with an immutable URI
 * that bypasses WAL and reads the main DB file directly.
 *
 * No SQLITE_OPEN_CREATE on either path — a missing DB must return NULL
 * (no ghost .db for unknown/unindexed projects). Returns false with s->db
 * closed when the DB cannot be opened. */
static bool query_open_first_access(cbm_store_t *s, const char *db_path, bool allow_immutable) {
    char open_path[4096];
    if (!cbm_path_for_file_api(db_path, open_path, sizeof(open_path))) {
        return false;
    }
    int rc = sqlite3_open_v2(open_path, &s->db, SQLITE_OPEN_READONLY, NULL);
    if (rc == SQLITE_OK) {
        /* Force first DB access so a read-only-FS WAL failure surfaces now. */
        if (sqlite3_exec(s->db, "SELECT 1 FROM sqlite_master LIMIT 1;", NULL, NULL, NULL) !=
            SQLITE_OK) {
            sqlite3_close(s->db);
            s->db = NULL;
            rc = SQLITE_CANTOPEN; /* trigger immutable fallback */
        }
    }
    if (rc != SQLITE_OK) {
        sqlite3_close(s->db); /* no-op if already NULL */
        s->db = NULL;
        /* A genuinely missing DB must return NULL without creating anything —
         * only retry with the immutable URI when the file exists but could not
         * be opened (the read-only-filesystem case). This also keeps the
         * common "project not found" path to a single open attempt. */
        if (!allow_immutable || !cbm_file_exists(db_path)) {
            return false;
        }
        char uri[ST_QUERY_URI_MAX];
        if (!build_immutable_uri(db_path, uri, sizeof(uri))) {
            return false;
        }
        rc = sqlite3_open_v2(uri, &s->db, SQLITE_OPEN_READONLY | SQLITE_OPEN_URI, NULL);
        if (rc != SQLITE_OK) {
            /* sqlite3_open_v2 allocates a handle even on failure — must close it. */
            sqlite3_close(s->db);
            s->db = NULL;
            return false;
        }
    }
    return true;
}

#ifdef CBM_ENABLE_TEST_SEAMS
static void (*g_first_access_hook)(void *ctx) = NULL;
static void *g_first_access_hook_ctx = NULL;
void cbm_store_query_first_access_hook_for_testing(void (*hook)(void *ctx), void *ctx) {
    g_first_access_hook = hook;
    g_first_access_hook_ctx = ctx;
}
static void query_first_access_hook(void) {
    if (g_first_access_hook) {
        g_first_access_hook(g_first_access_hook_ctx);
    }
}
#else
static void query_first_access_hook(void) {}
#endif

static cbm_store_t *store_open_path_query(const char *db_path, bool wait_for_lock) {
    if (!db_path) {
        return NULL;
    }

    cbm_store_t *s = calloc(CBM_ALLOC_ONE, sizeof(cbm_store_t));
    if (!s) {
        return NULL;
    }

    /* One query connection at a time takes its first look at the WAL. On an
     * idle DB (no connection open, -shm reset) that first read runs WAL
     * recovery, rebuilding the shared wal-index header under SQLite's write
     * lock, while another opener reads the same header lock-free before it
     * takes its read lock (walTryBeginRead). Across processes SQLite's file
     * locks order the two; between this process's request threads nothing
     * did, and TSan reported walTryBeginRead against walIndexRecover from
     * concurrent index_repository requests. Holding one process-wide mutex
     * across open + first access puts a recovery before the next connection's
     * first read. The probe is one sqlite_master read, so the hold is short. */
    sqlite3_mutex *first_access = sqlite3_mutex_alloc(SQLITE_MUTEX_STATIC_APP1);
    if (wait_for_lock) {
        sqlite3_mutex_enter(first_access);
    } else if (sqlite3_mutex_try(first_access) != SQLITE_OK) {
        free(s);
        return NULL;
    }
    bool opened = query_open_first_access(s, db_path, wait_for_lock);
    query_first_access_hook();
    sqlite3_mutex_leave(first_access);
    if (!opened) {
        free(s);
        return NULL;
    }

    s->db_path = heap_strdup(db_path);
    s->query_store = true;

    /* Security: block ATTACH/DETACH to prevent file creation via SQL injection. */
    sqlite3_set_authorizer(s->db, store_authorizer, NULL);

    /* Register REGEXP functions. */
    sqlite3_create_function(s->db, "regexp", ST_COL_2, SQLITE_UTF8 | SQLITE_DETERMINISTIC, NULL,
                            sqlite_regexp, NULL, NULL);
    sqlite3_create_function(s->db, "iregexp", ST_COL_2, SQLITE_UTF8 | SQLITE_DETERMINISTIC, NULL,
                            sqlite_iregexp, NULL, NULL);
    sqlite3_create_function(s->db, "cbm_cosine_i8", ST_COL_2, SQLITE_UTF8 | SQLITE_DETERMINISTIC,
                            NULL, sqlite_cosine_i8, NULL, NULL);
    sqlite3_create_function(s->db, "cbm_camel_split", SKIP_ONE, SQLITE_UTF8 | SQLITE_DETERMINISTIC,
                            NULL, sqlite_camel_split, NULL, NULL);

    if (configure_pragmas(s, false, true, wait_for_lock) != CBM_STORE_OK) {
        sqlite3_close(s->db);
        safe_str_free(&s->db_path);
        free(s);
        return NULL;
    }

    return s;
}

cbm_store_t *cbm_store_open_path_query(const char *db_path) {
    return store_open_path_query(db_path, true);
}

cbm_store_t *cbm_store_open_path_query_nowait(const char *db_path) {
    return store_open_path_query(db_path, false);
}

cbm_store_t *cbm_store_open(const char *project) {
    if (!project) {
        return NULL;
    }
    if (!cbm_validate_project_name(project)) {
        return NULL;
    }
    const char *cdir = cbm_resolve_cache_dir();
    if (!cdir) {
        cdir = cbm_tmpdir();
    }
    char path[CBM_SZ_1K];
    snprintf(path, sizeof(path), "%s/%s.db", cdir, project);
    return store_open_internal(path, false, true, true);
}

static void finalize_stmt(sqlite3_stmt **s) {
    if (*s) {
        sqlite3_finalize(*s);
        *s = NULL;
    }
}

void cbm_store_close(cbm_store_t *s) {
    if (!s) {
        return;
    }
    cbm_store_read_batch_end(s);

    /* Checkpoint WAL before close to prevent orphan WAL accumulation.
     * Best-effort — silently skips if concurrent reader holds a lock. */
    if (s->db && s->db_path) {
        (void)sqlite3_wal_checkpoint_v2(s->db, NULL, SQLITE_CHECKPOINT_PASSIVE, NULL, NULL);
    }

    /* Finalize all cached statements */
    finalize_stmt(&s->stmt_insert_edge);
    store_drop_statement_cache(s->statement_cache);

    /* Use sqlite3_close_v2 — auto-deallocates when last statement finalizes.
     * Prevents ASan false-positive leaks from sqlite3 internal state. */
    sqlite3_close_v2(s->db);
    cbm_graph_mem_release(s->graph_mem);
    /* ADR sidecar: checkpoint + close its own connection (file stores only). */
    if (s->adr_db) {
        (void)sqlite3_wal_checkpoint_v2(s->adr_db, NULL, SQLITE_CHECKPOINT_PASSIVE, NULL, NULL);
        sqlite3_close_v2(s->adr_db);
    }
    safe_str_free(&s->db_path);
    free(s);
}

/* Rust borrows this slot until the store handle moves to Rust. */
sqlite3 **store_adr_slot(cbm_store_t *s) {
    return &s->adr_db;
}

sqlite3 *cbm_store_get_db(cbm_store_t *s) {
    return s ? s->db : NULL;
}

int cbm_store_exec(cbm_store_t *s, const char *sql) {
    return exec_sql(s, sql);
}

const char *cbm_store_error(cbm_store_t *s) {
    return s ? s->errbuf : "null store";
}

/* ── Transaction ────────────────────────────────────────────────── */

int cbm_store_begin(cbm_store_t *s) {
    return exec_sql(s, "BEGIN IMMEDIATE;");
}

int cbm_store_commit(cbm_store_t *s) {
    return exec_sql(s, "COMMIT;");
}

int cbm_store_rollback(cbm_store_t *s) {
    return exec_sql(s, "ROLLBACK;");
}

/* One exclusive native progress owner per connection. SQLite has no getter
 * for an externally installed handler; direct replacement during this borrow
 * is outside the request-owned connection contract. */
bool store_progress_acquire(cbm_store_t *s, const void *owner, int interval,
                                   int (*callback)(void *), void *context) {
    if (!s || !s->db || !owner || s->progress_owner) {
        return false;
    }
    s->progress_owner = owner;
    sqlite3_progress_handler(s->db, interval, callback, context);
    return true;
}

bool store_progress_release(cbm_store_t *s, const void *owner) {
    if (!s || !s->db || s->progress_owner != owner) {
        return false;
    }
    sqlite3_progress_handler(s->db, 0, NULL, NULL);
    s->progress_owner = NULL;
    return true;
}

struct fts_refresh_cancel {
    cbm_store_cancel_fn check;
    void *context;
};

static int fts_refresh_progress(void *opaque) {
    struct fts_refresh_cancel *cancel = opaque;
    return cancel->check(cancel->context);
}

int cbm_store_fts_refresh_closure(cbm_store_t *s, cbm_store_cancel_fn cancel,
                                  void *context) {
    if (!cancel) {
        return store_fts_rebuild(s, NULL, 0, true);
    }
    if (cancel(context)) {
        return CBM_STORE_CANCELLED;
    }
    struct fts_refresh_cancel progress = {cancel, context};
    if (!store_progress_acquire(s, &progress, 1000, fts_refresh_progress, &progress)) {
        return CBM_STORE_ERR;
    }
    int rc = store_fts_rebuild(s, NULL, 0, true);
    (void)store_progress_release(s, &progress);
    return cancel(context) ? CBM_STORE_CANCELLED : rc;
}

const void *store_progress_owner(cbm_store_t *s) {
    return s->progress_owner;
}

/* ── Bulk write ─────────────────────────────────────────────────── */

int cbm_store_begin_bulk(cbm_store_t *s) {
    /* Stay in WAL mode throughout. Switching to MEMORY journal mode would
     * make the database unrecoverable if the process crashes mid-write,
     * because the in-memory rollback journal is lost on crash.
     * WAL mode is crash-safe: uncommitted WAL entries are simply discarded
     * on the next open. Performance is preserved via synchronous=OFF and a
     * 64 MiB cache, which are safe with WAL. */
    int rc = exec_sql(s, "PRAGMA synchronous = OFF;");
    if (rc != CBM_STORE_OK) {
        return rc;
    }
    return exec_sql(s, ST_WRITE_CACHE_SQL);
}

int cbm_store_end_bulk(cbm_store_t *s) {
    int rc = exec_sql(s, "PRAGMA synchronous = NORMAL;");
    if (rc != CBM_STORE_OK) {
        return rc;
    }
    /* Back to the read-write cache, not SQLite's 2000 KiB default (#1419). */
    return exec_sql(s, ST_WRITE_CACHE_SQL);
}

int cbm_store_drop_indexes(cbm_store_t *s) {
    return exec_sql(s, "DROP INDEX IF EXISTS idx_nodes_label;"
                       "DROP INDEX IF EXISTS idx_nodes_name;"
                       "DROP INDEX IF EXISTS idx_nodes_file;"
                       "DROP INDEX IF EXISTS idx_edges_source;"
                       "DROP INDEX IF EXISTS idx_edges_target;"
                       "DROP INDEX IF EXISTS idx_edges_type;"
                       "DROP INDEX IF EXISTS idx_edges_target_type;"
                       "DROP INDEX IF EXISTS idx_edges_source_type;");
}

int cbm_store_create_indexes(cbm_store_t *s) {
    return create_user_indexes(s);
}

/* ── Index format version (PRAGMA user_version) ─────────────────── */

int cbm_store_get_format_version(cbm_store_t *s, int *out) {
    if (!s || !s->db || !out) {
        return CBM_STORE_ERR;
    }
    *out = 0;
    sqlite3_stmt *stmt = NULL;
    if (sqlite3_prepare_v2(s->db, "PRAGMA user_version;", CBM_NOT_FOUND, &stmt, NULL) !=
        SQLITE_OK) {
        return CBM_STORE_ERR;
    }
    if (sqlite3_step(stmt) == SQLITE_ROW) {
        *out = sqlite3_column_int(stmt, 0);
    }
    sqlite3_finalize(stmt);
    return CBM_STORE_OK;
}

/* PRAGMA values cannot be bound; format the integer constant in. Writes, so
 * only call on a read-write connection (never from configure_pragmas). */
int cbm_store_set_format_version(cbm_store_t *s, int version) {
    if (!s || !s->db) {
        return CBM_STORE_ERR;
    }
    char sql[ST_BUF_64];
    snprintf(sql, sizeof(sql), "PRAGMA user_version = %d;", version);
    return exec_sql(s, sql);
}

/* ── In-memory adjacency ─────────────────────────────────────────── */

/* The edge types search_graph's in_deg/out_deg count (cbm_store_search). */
static const char *const st_degree_types[] = {"CALLS", "USAGE", "CALL_REFERENCE", "INHERITS",
                                              "IMPLEMENTS"};

/* cbm_adj_degree(id, inbound): the in-memory twin of search's two
 * correlated COUNT(*) subqueries over st_degree_types. */
static void sqlite_graph_mem_degree(sqlite3_context *ctx, int argc, sqlite3_value **argv) {
    (void)argc;
    const cbm_store_t *s = sqlite3_user_data(ctx);
    sqlite3_result_int(ctx, cbm_graph_mem_degree(s->graph_mem, sqlite3_value_int64(argv[0]),
                                                 sqlite3_value_int(argv[SKIP_ONE]) != 0,
                                                 s->graph_mem_degree_mask));
}

static uint32_t st_be32(const unsigned char *p) {
    return ((uint32_t)p[0] << ST_BE_SHIFT_24) | ((uint32_t)p[SKIP_ONE] << ST_BE_SHIFT_16) |
           ((uint32_t)p[ST_COL_2] << ST_BE_SHIFT_8) | (uint32_t)p[ST_COL_3];
}

/* The committed state of a rollback-journal DB: its header's change counter
 * and page count, read through SQLite's own file handle while this
 * connection's read transaction holds the SHARED lock, so no commit can land
 * mid-read. Every rollback-mode commit bumps the counter (it is how SQLite
 * tells other connections their page cache is stale), and switching into or
 * out of WAL is itself such a commit. That makes the state exact where the
 * store generation is not: the cross-repo pass writes CROSS_* edges straight
 * into other projects' published DBs without stamping a generation. A
 * WAL-mode file is refused — a WAL commit need not touch the header — which
 * is the state of a published DB after any in-place writer switched it to
 * WAL; it keeps the SQL path until the next publish seals it again. */
static bool store_rollback_file_state(cbm_store_t *s, char *out, size_t out_sz) {
    sqlite3_file *file = NULL;
    unsigned char hdr[ST_DB_HEADER_LEN];
    if (sqlite3_file_control(s->db, "main", SQLITE_FCNTL_FILE_POINTER, (void *)&file) !=
            SQLITE_OK ||
        !file || !file->pMethods ||
        file->pMethods->xRead(file, hdr, (int)sizeof(hdr), 0) != SQLITE_OK) {
        return false;
    }
    if (hdr[ST_HDR_WRITE_VERSION] != ST_HDR_ROLLBACK ||
        hdr[ST_HDR_READ_VERSION] != ST_HDR_ROLLBACK) {
        return false;
    }
    snprintf(out, out_sz, "c%u.p%u", st_be32(hdr + ST_HDR_CHANGE_COUNTER),
             st_be32(hdr + ST_HDR_PAGE_COUNT));
    return true;
}

/* This store's adjacency layer, or NULL for the SQL path; tried once per
 * store. The layer's version is the store generation plus the file state, and
 * both — like a miss's edge scan — are read inside one read transaction, so a
 * layer holds exactly the edges of the version it is keyed to. */
cbm_graph_mem_t *store_graph_mem(cbm_store_t *s) {
    if (s->graph_mem_tried) {
        return s->graph_mem;
    }
    s->graph_mem_tried = true;
    if (!s->query_store || !s->db || !s->db_path) {
        return NULL;
    }
    bool own_txn = sqlite3_get_autocommit(s->db) != 0;
    if (own_txn && sqlite3_exec(s->db, "BEGIN DEFERRED;", NULL, NULL, NULL) != SQLITE_OK) {
        return NULL;
    }
    char generation[CBM_SZ_128];
    char state[CBM_SZ_64];
    char version[CBM_SZ_256];
    /* The generation read is the transaction's first read: the SHARED lock
     * the file-state read relies on is held from here on. */
    if (cbm_store_generation(s, generation, sizeof(generation)) == CBM_STORE_OK &&
        strcmp(generation, "legacy") != 0 && store_rollback_file_state(s, state, sizeof(state))) {
        snprintf(version, sizeof(version), "%s/%s", generation, state);
        s->graph_mem = cbm_graph_mem_acquire(s->db, s->db_path, version);
    }
    if (own_txn) {
        (void)sqlite3_exec(s->db, "COMMIT;", NULL, NULL, NULL);
    }
    if (s->graph_mem &&
        sqlite3_create_function(s->db, "cbm_adj_degree", ST_COL_2,
                                SQLITE_UTF8 | SQLITE_DETERMINISTIC | SQLITE_DIRECTONLY, s,
                                sqlite_graph_mem_degree, NULL, NULL) != SQLITE_OK) {
        cbm_graph_mem_release(s->graph_mem);
        s->graph_mem = NULL;
    }
    if (s->graph_mem) {
        s->graph_mem_degree_mask =
            cbm_graph_mem_type_mask(s->graph_mem, st_degree_types,
                                    (int)(sizeof(st_degree_types) / sizeof(st_degree_types[0])));
    }
    return s->graph_mem;
}
