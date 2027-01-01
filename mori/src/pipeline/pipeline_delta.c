/*
 * pipeline_delta.c — delta-repair staging primitives (closure route only).
 *
 * The dedicated incremental subsystem: instead of loading the whole previous
 * graph into RAM and dumping a complete new generation, the closure route
 * CLONES the live database (copy-on-write where the filesystem offers it),
 * PATCHES exactly the repaired node/edge set into the clone inside one
 * transaction, and publishes through the same sealed-staging finalize leg as
 * the dump path. The general indexing pipeline is untouched; these
 * primitives exist only for the closure orchestration in
 * pipeline_incremental.c.
 *
 * The in-memory buffer is pre-seeded with proxies carrying their live
 * database IDs. Nodes with IDs above the surviving maximum are candidates
 * for insertion. The patch remaps candidates back to an existing row when
 * their qualified name already survived.
 *
 * The staged publisher rebuilds FTS after the patch and all later node
 * pruning. Contentless indexes can retain postings for removed rows and
 * those postings can affect both matches and corpus scores.
 */
#include "foundation/constants.h"
#include "pipeline/pipeline_internal.h"

#include <stdint.h> /* intptr_t — SQLITE_TRANSIENT wrapper */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "foundation/compat_fs.h"
#include "foundation/mem_core.h"
#include "foundation/log.h"
#include "sqlite3.h"
#include "store/store.h"

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* For the C comparators below. */
enum {
    DELTA_BIND_1 = 1,
    DELTA_BIND_2 = 2,
    DELTA_BIND_3 = 3,
    DELTA_BIND_4 = 4,
    DELTA_BIND_5 = 5,
};

/* Module-local SQLITE_TRANSIENT wrapper to dodge performance-no-int-to-ptr.
 * Same pattern as store.c's BIND_TRANSIENT. */
static sqlite3_destructor_type delta_sqlite_transient(void) {
    static const volatile intptr_t raw = -1;
    sqlite3_destructor_type dtor = NULL;
    memcpy(&dtor, (const void *)&raw, sizeof(dtor));
    return dtor;
}
#define DELTA_SQLITE_TRANSIENT (delta_sqlite_transient())
#endif

int cbm_delta_stage_clone(const char *final_db_path, char **out_stage_path) {
    *out_stage_path = NULL;
    char *stage = cbm_pipeline_create_staging_path(final_db_path);
    if (!stage) {
        return CBM_NOT_FOUND;
    }
    if (cbm_clone_or_copy_file(final_db_path, stage) != 0) {
        cbm_pipeline_discard_stage(stage);
        free(stage);
        return CBM_NOT_FOUND;
    }
    *out_stage_path = stage;
    return 0;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/delta_rows.rs replaces, for comparison. */
enum { DELTA_IN_CHUNK = 200 };

/* Assemble "?,?,...,?" for a chunked IN list. buf must hold 2*count. */
static void delta_placeholders(char *buf, int count) {
    int pos = 0;
    for (int i = 0; i < count; i++) {
        buf[pos++] = '?';
        if (i + 1 < count) {
            buf[pos++] = ',';
        }
    }
    buf[pos] = '\0';
}

/* Snapshot inbound cross-file edges into the given files from OUTSIDE them,
 * keyed by endpoint qualified names — the same semantics as the gbuf-based
 * capture, expressed as one indexed query per chunk. Edge types a full
 * reindex recomputes wholesale are excluded for the same reasons recorded
 * there (restoring a stale copy could produce edges a full build would not). */
static bool delta_edge_type_is_recomputed(const char *type) {
    return type && (strcmp(type, "SIMILAR_TO") == 0 || strcmp(type, "SEMANTICALLY_RELATED") == 0 ||
                    strcmp(type, "FILE_CHANGES_WITH") == 0 || strcmp(type, "DATA_FLOWS") == 0);
}

int cbm_pipeline_test_delta_snapshot_inbound_c(cbm_store_t *store, const char *project,
                                               const char *const *paths, int path_count,
                                               cbm_delta_saved_edge_t **out, int *out_count) {
    *out = NULL;
    *out_count = 0;
    if (path_count <= 0) {
        return 0;
    }
    sqlite3 *db = cbm_store_get_db(store);
    if (!db) {
        return CBM_NOT_FOUND;
    }
    cbm_delta_saved_edge_t *items = NULL;
    int count = 0;
    int cap = 0;
    /* The query leaves out the sources of its own chunk only. A source in
     * another chunk is read again too, so its old edge must not come back. */
    CBMHashTable *purged = cbm_ht_create((size_t)path_count * 2);
    if (!purged) {
        return CBM_NOT_FOUND;
    }
    for (int i = 0; i < path_count; i++) {
        cbm_ht_set(purged, paths[i], (void *)paths[i]);
    }
    for (int off = 0; off < path_count; off += DELTA_IN_CHUNK) {
        int chunk = path_count - off;
        if (chunk > DELTA_IN_CHUNK) {
            chunk = DELTA_IN_CHUNK;
        }
        char ph[2 * DELTA_IN_CHUNK + 1];
        delta_placeholders(ph, chunk);
        char sql[CBM_SZ_4K];
        int n = snprintf(sql, sizeof(sql),
                         /* CROSS JOIN pins nodes-first: the planner otherwise walks
                          * EVERY project edge through the url_path index prefix
                          * (measured 14.6s vs 4ms at kernel scale). */
                         "SELECT src.qualified_name, tgt.qualified_name, e.type, e.properties,"
                         " src.file_path"
                         " FROM nodes tgt"
                         " CROSS JOIN edges e ON e.target_id = tgt.id"
                         " CROSS JOIN nodes src ON e.source_id = src.id"
                         " WHERE tgt.project = ?1 AND tgt.file_path IN (%s)"
                         " AND src.file_path NOT IN (%s)"
                         " AND src.file_path <> '' AND src.file_path IS NOT NULL",
                         ph, ph);
        if (n < 0 || (size_t)n >= sizeof(sql)) {
            cbm_pipeline_test_delta_free_snapshot_c(items, count);
            cbm_ht_free(purged);
            return CBM_NOT_FOUND;
        }
        sqlite3_stmt *stmt = NULL;
        if (sqlite3_prepare_v2(db, sql, CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
            cbm_pipeline_test_delta_free_snapshot_c(items, count);
            cbm_ht_free(purged);
            return CBM_NOT_FOUND;
        }
        sqlite3_bind_text(stmt, 1, project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
        for (int i = 0; i < chunk; i++) {
            sqlite3_bind_text(stmt, 2 + i, paths[off + i], CBM_NOT_FOUND, SQLITE_TRANSIENT);
            sqlite3_bind_text(stmt, 2 + chunk + i, paths[off + i], CBM_NOT_FOUND, SQLITE_TRANSIENT);
        }
        int step_rc;
        while ((step_rc = sqlite3_step(stmt)) == SQLITE_ROW) {
            const char *type = (const char *)sqlite3_column_text(stmt, 2);
            const char *eprops = (const char *)sqlite3_column_text(stmt, 3);
            /* the env join's edges come from file-owned EnvVars, but every
             * run recomputes them whole (envjoin.rs) */
            bool joined = type && strcmp(type, CBM_ENVJOIN_EDGE_TYPE) == 0 && eprops &&
                          strstr(eprops, "\"strategy\":\"env_read\"");
            const char *source = (const char *)sqlite3_column_text(stmt, 4);
            if (delta_edge_type_is_recomputed(type) || joined || cbm_ht_get(purged, source)) {
                continue;
            }
            if (count >= cap) {
                int ncap = cap ? cap * 2 : 64;
                cbm_delta_saved_edge_t *grown = realloc(items, (size_t)ncap * sizeof(*items));
                if (!grown) {
                    sqlite3_finalize(stmt);
                    cbm_pipeline_test_delta_free_snapshot_c(items, count);
                    cbm_ht_free(purged);
                    return CBM_NOT_FOUND;
                }
                items = grown;
                cap = ncap;
            }
            const char *sq = (const char *)sqlite3_column_text(stmt, 0);
            const char *tq = (const char *)sqlite3_column_text(stmt, 1);
            const char *props = (const char *)sqlite3_column_text(stmt, 3);
            cbm_delta_saved_edge_t *e = &items[count];
            e->source_qn = strdup(sq ? sq : "");
            e->target_qn = strdup(tq ? tq : "");
            e->type = strdup(type ? type : "");
            e->props = strdup(props ? props : "{}");
            if (!e->source_qn || !e->target_qn || !e->type || !e->props) {
                free(e->source_qn);
                free(e->target_qn);
                free(e->type);
                free(e->props);
                sqlite3_finalize(stmt);
                cbm_pipeline_test_delta_free_snapshot_c(items, count);
                cbm_ht_free(purged);
                return CBM_NOT_FOUND;
            }
            count++;
        }
        sqlite3_finalize(stmt);
        if (step_rc != SQLITE_DONE) {
            cbm_pipeline_test_delta_free_snapshot_c(items, count);
            cbm_ht_free(purged);
            return CBM_NOT_FOUND;
        }
    }
    cbm_ht_free(purged);
    *out = items;
    *out_count = count;
    return 0;
}

void cbm_pipeline_test_delta_free_snapshot_c(cbm_delta_saved_edge_t *items, int count) {
    if (!items) {
        return;
    }
    for (int i = 0; i < count; i++) {
        free(items[i].source_qn);
        free(items[i].target_qn);
        free(items[i].type);
        free(items[i].props);
    }
    free(items);
}

int cbm_pipeline_test_delta_purge_c(cbm_store_t *store, const char *project,
                                    const char *const *paths, int path_count) {
    if (path_count <= 0) {
        return 0;
    }
    sqlite3 *db = cbm_store_get_db(store);
    if (!db) {
        return CBM_NOT_FOUND;
    }
    enum { DELTA_PURGE_PROGRESS_STEPS = 20 };
    const int chunks = (path_count - 1) / DELTA_IN_CHUNK + 1;
    const int progress_stride = (chunks - 1) / DELTA_PURGE_PROGRESS_STEPS + 1;
    char total_buf[CBM_SZ_32];
    snprintf(total_buf, sizeof(total_buf), "%d", path_count);
    cbm_log_info("delta.purge.start", "files_total", total_buf);
    for (int off = 0; off < path_count; off += DELTA_IN_CHUNK) {
        int chunk = path_count - off;
        if (chunk > DELTA_IN_CHUNK) {
            chunk = DELTA_IN_CHUNK;
        }
        char ph[2 * DELTA_IN_CHUNK + 1];
        delta_placeholders(ph, chunk);
        char sql[CBM_SZ_1K];
        int n = snprintf(sql, sizeof(sql),
                         "DELETE FROM nodes WHERE project = ?1 AND file_path IN (%s)", ph);
        if (n < 0 || (size_t)n >= sizeof(sql)) {
            return CBM_NOT_FOUND;
        }
        sqlite3_stmt *stmt = NULL;
        if (sqlite3_prepare_v2(db, sql, CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
            return CBM_NOT_FOUND;
        }
        sqlite3_bind_text(stmt, 1, project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
        for (int i = 0; i < chunk; i++) {
            sqlite3_bind_text(stmt, 2 + i, paths[off + i], CBM_NOT_FOUND, SQLITE_TRANSIENT);
        }
        int rc = sqlite3_step(stmt);
        sqlite3_finalize(stmt);
        if (rc != SQLITE_DONE) {
            return CBM_NOT_FOUND;
        }
        int chunks_done = off / DELTA_IN_CHUNK + 1;
        int files_done = off + chunk;
        if (chunks_done % progress_stride == 0 || files_done == path_count) {
            char done_buf[CBM_SZ_32];
            snprintf(done_buf, sizeof(done_buf), "%d", files_done);
            cbm_log_info("delta.purge.progress", "files_done", done_buf, "files_total", total_buf);
        }
    }
    cbm_log_info("delta.purge.done", "files_total", total_buf);
    return 0;
}

/* Run a node DELETE binding ?1 = project, ?2 = label, ?3.. = the first
 * `type_count` of `types`; the number of nodes deleted, or -1. */
static int delta_delete_nodes(sqlite3 *db, const char *sql, const char *project, const char *label,
                              const char *const *types, int type_count) {
    sqlite3_stmt *stmt = NULL;
    if (sqlite3_prepare_v2(db, sql, CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        return CBM_NOT_FOUND;
    }
    sqlite3_bind_text(stmt, 1, project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_text(stmt, 2, label, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    for (int i = 0; i < type_count; i++) {
        sqlite3_bind_text(stmt, i + 3, types[i], CBM_NOT_FOUND, SQLITE_TRANSIENT);
    }
    int rc = sqlite3_step(stmt);
    sqlite3_finalize(stmt);
    return rc == SQLITE_DONE ? sqlite3_changes(db) : CBM_NOT_FOUND;
}

int cbm_pipeline_test_delta_drop_edgeless_c(cbm_store_t *store, const char *project,
                                            const char *label) {
    sqlite3 *db = cbm_store_get_db(store);
    if (!db) {
        return CBM_NOT_FOUND;
    }
    /* Each NOT EXISTS is served by an (id, type) index's id prefix. */
    static const char SQL[] =
        "DELETE FROM nodes WHERE project = ?1 AND label = ?2"
        " AND (file_path IS NULL OR file_path = '')"
        " AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.target_id = nodes.id)"
        " AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.source_id = nodes.id)";
    return delta_delete_nodes(db, SQL, project, label, NULL, 0);
}

int cbm_pipeline_test_delta_drop_unreferenced_c(cbm_store_t *store, const char *project,
                                                const char *label, const char *const *edge_types) {
    sqlite3 *db = cbm_store_get_db(store);
    if (!db || !edge_types) {
        return CBM_NOT_FOUND;
    }
    /* One statement: a pair of NOT EXISTS per listed type (target, source),
     * each served by an (id, type) index. */
    char sql[CBM_SZ_2K];
    int len = snprintf(sql, sizeof(sql), "DELETE FROM nodes WHERE project = ?1 AND label = ?2");
    int t = 0;
    for (; edge_types[t] && len > 0 && (size_t)len < sizeof(sql); t++) {
        len += snprintf(sql + len, sizeof(sql) - (size_t)len,
                        " AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.project = ?1"
                        " AND e.target_id = nodes.id AND e.type = ?%d)"
                        " AND NOT EXISTS (SELECT 1 FROM edges e WHERE e.project = ?1"
                        " AND e.source_id = nodes.id AND e.type = ?%d)",
                        t + 3, t + 3);
    }
    if (t == 0 || len <= 0 || (size_t)len >= sizeof(sql)) {
        return CBM_NOT_FOUND;
    }
    return delta_delete_nodes(db, sql, project, label, edge_types, t);
}
#endif

void cbm_envjoin_base_free(cbm_envjoin_base_t *b) {
    if (b) {
        cbm_arena_destroy(&b->arena);
        *b = (cbm_envjoin_base_t){0};
    }
}

int cbm_delta_envjoin_base(cbm_store_t *store, const char *project, cbm_envjoin_base_t *out) {
    *out = (cbm_envjoin_base_t){0};
    cbm_arena_init_lazy(&out->arena, CBM_SZ_4K);
    cbm_delta_envjoin_rows_t rows = {0};
    if (cbm_rust_delta_envjoin_base(store, project, &out->arena, &rows) != 0) {
        cbm_envjoin_base_free(out);
        return CBM_NOT_FOUND;
    }
    out->sets = rows.sets;
    out->set_count = rows.set_count;
    out->imgs = rows.imgs;
    out->img_count = rows.img_count;
    out->readers = rows.readers;
    out->reader_count = rows.reader_count;
    return 0;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/delta_reads.rs replaces, for comparison. */
/* The first column of `sql` (?1 = the project) as arena strings in *out. */
static int delta_query_strings(cbm_store_t *store, const char *project, const char *sql,
                               CBMArena *a, const char ***out) {
    *out = NULL;
    sqlite3 *db = cbm_store_get_db(store);
    if (!db) {
        return CBM_NOT_FOUND;
    }
    sqlite3_stmt *stmt = NULL;
    if (sqlite3_prepare_v2(db, sql, CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        return CBM_NOT_FOUND;
    }
    sqlite3_bind_text(stmt, 1, project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    int n = 0;
    int cap = 0;
    const char **items = NULL;
    while (sqlite3_step(stmt) == SQLITE_ROW) {
        const char *f = (const char *)sqlite3_column_text(stmt, 0);
        if (!f) {
            continue;
        }
        if (n == cap) {
            int ncap = cap ? cap * PAIR_LEN : CBM_SZ_16;
            const char **grown = cbm_arena_alloc(a, (size_t)ncap * sizeof(*grown));
            if (!grown) {
                break;
            }
            if (n) {
                memcpy((void *)grown, items, (size_t)n * sizeof(*grown));
            }
            items = grown;
            cap = ncap;
        }
        items[n++] = cbm_arena_strdup(a, f);
    }
    sqlite3_finalize(stmt);
    *out = items;
    return n;
}

int cbm_pipeline_test_delta_build_decl_files_c(cbm_store_t *store, const char *project, CBMArena *a,
                                               const char ***out) {
    return delta_query_strings(store, project,
                               "SELECT file_path FROM nodes WHERE project = ?1 AND label = 'File'"
                               " AND json_extract(properties, '$.declares_build') = 1",
                               a, out);
}

int cbm_pipeline_test_delta_image_components_c(cbm_store_t *store, const char *project, CBMArena *a,
                                               const char ***out) {
    return delta_query_strings(store, project,
                               "SELECT qualified_name FROM nodes WHERE project = ?1 AND"
                               " label = 'Image' AND json_extract(properties, '$.component')"
                               " IS NOT NULL ORDER BY qualified_name",
                               a, out);
}

/* Calls fn for each row of `sql` (?1 = project); the row count, or -1. */
static int delta_each_row(cbm_store_t *store, const char *project, const char *sql,
                          void (*fn)(sqlite3_stmt *, void *), void *ud) {
    sqlite3 *db = cbm_store_get_db(store);
    sqlite3_stmt *stmt = NULL;
    if (!db || sqlite3_prepare_v2(db, sql, CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        return CBM_NOT_FOUND;
    }
    sqlite3_bind_text(stmt, 1, project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    int n = 0;
    int rc;
    while ((rc = sqlite3_step(stmt)) == SQLITE_ROW) {
        fn(stmt, ud);
        n++;
    }
    sqlite3_finalize(stmt);
    return rc == SQLITE_DONE ? n : CBM_NOT_FOUND;
}

/* Room for one more of `size` bytes in arena array *items (count n). */
static bool delta_room(CBMArena *a, void **items, int n, int *cap, size_t size) {
    if (n < *cap) {
        return true;
    }
    int ncap = *cap ? *cap * PAIR_LEN : CBM_SZ_64;
    void *grown = cbm_arena_alloc(a, (size_t)ncap * size);
    if (!grown) {
        return false;
    }
    if (n) {
        memcpy(grown, *items, (size_t)n * size);
    }
    *items = grown;
    *cap = ncap;
    return true;
}

typedef struct {
    cbm_envjoin_base_t *b;
    int cap;
    bool failed;
} delta_ej_t;

static const char *delta_col(CBMArena *a, sqlite3_stmt *st, int i) {
    const char *s = (const char *)sqlite3_column_text(st, i);
    return cbm_arena_strdup(a, s ? s : "");
}

static void delta_ej_set(sqlite3_stmt *st, void *ud) {
    delta_ej_t *e = ud;
    cbm_envjoin_base_t *b = e->b;
    if (!delta_room(&b->arena, (void **)&b->sets, b->set_count, &e->cap, sizeof(*b->sets))) {
        e->failed = true;
        return;
    }
    b->sets[b->set_count++] =
        (cbm_envjoin_set_row_t){sqlite3_column_int64(st, 0), delta_col(&b->arena, st, SKIP_ONE),
                                delta_col(&b->arena, st, PAIR_LEN)};
}

static void delta_ej_img(sqlite3_stmt *st, void *ud) {
    delta_ej_t *e = ud;
    cbm_envjoin_base_t *b = e->b;
    if (!delta_room(&b->arena, (void **)&b->imgs, b->img_count, &e->cap, sizeof(*b->imgs))) {
        e->failed = true;
        return;
    }
    b->imgs[b->img_count++] =
        (cbm_envjoin_img_row_t){sqlite3_column_int64(st, 0), sqlite3_column_int64(st, SKIP_ONE),
                                delta_col(&b->arena, st, PAIR_LEN)};
}

static void delta_ej_reader(sqlite3_stmt *st, void *ud) {
    delta_ej_t *e = ud;
    cbm_envjoin_base_t *b = e->b;
    if (!delta_room(&b->arena, (void **)&b->readers, b->reader_count, &e->cap,
                    sizeof(*b->readers))) {
        e->failed = true;
        return;
    }
    b->readers[b->reader_count++] =
        (cbm_envjoin_reader_row_t){sqlite3_column_int64(st, 0), delta_col(&b->arena, st, SKIP_ONE),
                                   delta_col(&b->arena, st, PAIR_LEN)};
}

int cbm_pipeline_test_delta_envjoin_base_c(cbm_store_t *store, const char *project,
                                           cbm_envjoin_base_t *out) {
    *out = (cbm_envjoin_base_t){0};
    cbm_arena_init_lazy(&out->arena, CBM_SZ_4K);
    delta_ej_t sets = {.b = out};
    delta_ej_t imgs = {.b = out};
    delta_ej_t readers = {.b = out};
    if (delta_each_row(store, project,
                       "SELECT id, file_path, properties FROM nodes WHERE project = ?1"
                       " AND label = 'Module' AND instr(properties, '\"image_files\"') > 0"
                       " ORDER BY id",
                       delta_ej_set, &sets) < 0 ||
        delta_each_row(store, project,
                       "SELECT source_id, target_id, properties FROM edges WHERE project = ?1"
                       " AND type = 'USAGE' AND instr(properties, '\"ref\":\"image\"') > 0"
                       " ORDER BY id",
                       delta_ej_img, &imgs) < 0 ||
        delta_each_row(store, project,
                       "SELECT e.source_id, s.file_path, t.name FROM edges e"
                       " JOIN nodes s ON s.id = e.source_id JOIN nodes t ON t.id = e.target_id"
                       " WHERE e.project = ?1 AND e.type = 'CONFIGURES'"
                       " AND instr(e.properties, '\"strategy\":\"env_access\"') > 0"
                       " ORDER BY e.id",
                       delta_ej_reader, &readers) < 0 ||
        sets.failed || imgs.failed || readers.failed) {
        cbm_envjoin_base_free(out);
        return CBM_NOT_FOUND;
    }
    return 0;
}

typedef struct {
    const char *const *paths;
    int path_count;
    bool hit;
} delta_holds_t;

static void delta_holds_row(sqlite3_stmt *st, void *ud) {
    delta_holds_t *h = ud;
    const char *props = (const char *)sqlite3_column_text(st, 0);
    for (int i = 0; props && !h->hit && i < h->path_count; i++) {
        h->hit = cbm_envjoin_props_hold(props, h->paths[i]);
    }
}

int cbm_pipeline_test_delta_image_holds_any_c(cbm_store_t *store, const char *project,
                                              const char *const *paths, int path_count) {
    delta_holds_t h = {paths, path_count, false};
    if (path_count <= 0) {
        return 0;
    }
    if (delta_each_row(store, project,
                       "SELECT properties FROM nodes WHERE project = ?1 AND label = 'Module'"
                       " AND instr(properties, '\"image_files\"') > 0",
                       delta_holds_row, &h) < 0) {
        return CBM_NOT_FOUND;
    }
    return h.hit ? SKIP_ONE : 0;
}

int cbm_pipeline_test_delta_drop_edges_from_label_c(cbm_store_t *store, const char *project,
                                                    const char *type, const char *label) {
    sqlite3 *db = cbm_store_get_db(store);
    if (!db) {
        return CBM_NOT_FOUND;
    }
    sqlite3_stmt *stmt = NULL;
    if (sqlite3_prepare_v2(db,
                           "DELETE FROM edges WHERE project = ?1 AND type = ?2 AND source_id IN"
                           " (SELECT id FROM nodes WHERE project = ?1 AND label = ?3)",
                           CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        return CBM_NOT_FOUND;
    }
    sqlite3_bind_text(stmt, 1, project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_text(stmt, 2, type, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_text(stmt, 3, label, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    int rc = sqlite3_step(stmt);
    sqlite3_finalize(stmt);
    return rc == SQLITE_DONE ? sqlite3_changes(db) : CBM_NOT_FOUND;
}
#endif

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/delta_proxy.rs replaces, for comparison. */
/* Every project node becomes a proxy. The first cut filtered by label and
 * the fail-closed patch immediately found the counterexamples (synthetic
 * Decorator nodes on django; Macro is six of the kernel's 8.5M nodes) — any
 * node the resolvers or restricted post-passes can target as an edge
 * endpoint must carry its real id in RAM, and curating that set by label is
 * guessing. The proxy load stays edge-free and property-free, which is
 * where the old full load actually spent its time. */

/* `qn` and `parent` without the project prefix. */
static const char *delta_rel(const char *project, const char *qn) {
    size_t pl = project ? strlen(project) : 0;
    if (qn && pl && strncmp(qn, project, pl) == 0 && qn[pl] == '.') {
        return qn + pl + 1;
    }
    return qn ? qn : "";
}

/* A proxy's properties carrying `parent` when owner + "." + name is not the
 * node's own (relative) QN, merged with the http client keys if any; NULL
 * when the owner adds nothing (CBM_MEM_CLASS_OTHER; the caller frees). */
static char *delta_owner_props(const char *project, const char *name, const char *qn,
                               const char *parent, const char *client_props) {
    const char *rel = delta_rel(project, qn);
    const char *prel = delta_rel(project, parent);
    size_t pl = strlen(prel);
    size_t nl = name ? strlen(name) : 0;
    if (strlen(rel) == pl + 1 + nl && strncmp(rel, prel, pl) == 0 && rel[pl] == '.' &&
        (nl == 0 || memcmp(rel + pl + 1, name, nl) == 0)) {
        return NULL;
    }
    size_t cap = 2 * strlen(parent) + (client_props ? strlen(client_props) : 0) + 32;
    char *out = (char *)cbm_alloc(CBM_MEM_CLASS_OTHER, cap);
    if (!out) {
        return NULL;
    }
    size_t k = 0;
    k += (size_t)snprintf(out + k, cap - k, "{\"parent_class\":\"");
    for (const char *p = parent; *p && k + 3 < cap; p++) {
        if (*p == '"' || *p == '\\') {
            out[k++] = '\\';
        }
        out[k++] = *p;
    }
    out[k++] = '"';
    if (client_props && client_props[0] == '{' && client_props[1] && client_props[1] != '}') {
        snprintf(out + k, cap - k, ",%s", client_props + 1);
    } else {
        snprintf(out + k, cap - k, "}");
    }
    return out;
}

/* `props` (a JSON object) with a generated member's mark (cbm.h
 * CBM_PROP_GENERATED) added, or NULL when `generated` is NULL/empty
 * (CBM_MEM_CLASS_OTHER; the caller frees). */
static char *delta_generated_props(const char *props, const char *generated) {
    if (!generated || !generated[0]) {
        return NULL;
    }
    size_t pl = props ? strlen(props) : 0;
    bool has_members = pl > PAIR_LEN && props[0] == '{' && props[pl - SKIP_ONE] == '}';
    size_t cap = pl + PAIR_LEN * strlen(generated) + CBM_SZ_32;
    char *out = (char *)cbm_alloc(CBM_MEM_CLASS_OTHER, cap);
    if (!out) {
        return NULL;
    }
    size_t k = 0;
    if (has_members) {
        memcpy(out, props, pl - SKIP_ONE);
        k = pl - SKIP_ONE;
        out[k++] = ',';
    } else {
        out[k++] = '{';
    }
    k += (size_t)snprintf(out + k, cap - k, "\"%s\":\"", CBM_PROP_GENERATED);
    for (const char *p = generated; *p && k + CBM_SZ_3 < cap; p++) {
        if (*p == '"' || *p == '\\') {
            out[k++] = '\\';
        }
        out[k++] = *p;
    }
    snprintf(out + k, cap - k, "\"}");
    return out;
}

/* `props` (a JSON object) with `member` added at its end (CBM_MEM_CLASS_OTHER;
 * the caller frees), NULL on allocation failure. */
static char *delta_with_member(const char *props, const char *member) {
    size_t pl = props ? strlen(props) : 0;
    bool has_members = pl > PAIR_LEN && props[0] == '{' && props[pl - SKIP_ONE] == '}';
    size_t cap = pl + strlen(member) + CBM_SZ_8;
    char *out = (char *)cbm_alloc(CBM_MEM_CLASS_OTHER, cap);
    if (!out) {
        return NULL;
    }
    if (has_members) {
        snprintf(out, cap, "%.*s,%s}", (int)(pl - SKIP_ONE), props, member);
    } else {
        snprintf(out, cap, "{%s}", member);
    }
    return out;
}

int64_t cbm_pipeline_test_delta_preseed_c(cbm_store_t *store, const char *project,
                                          cbm_gbuf_t *gbuf) {
    sqlite3 *db = cbm_store_get_db(store);
    if (!db) {
        return -1;
    }
    int64_t max_id = 0;
    {
        sqlite3_stmt *stmt = NULL;
        /* Global MAX, not project-scoped: node ids are one keyspace for the
         * whole database, and the watermark must clear every row in it. */
        if (sqlite3_prepare_v2(db, "SELECT COALESCE(MAX(id), 0) FROM nodes", CBM_NOT_FOUND, &stmt,
                               NULL) != SQLITE_OK) {
            return -1;
        }
        if (sqlite3_step(stmt) == SQLITE_ROW) {
            max_id = sqlite3_column_int64(stmt, 0);
        }
        sqlite3_finalize(stmt);
    }

    /* Proxy only what resolution can reach by NAME or QN: the registry
     * symbols (cbm_label_is_type_like + Function/Method/Variable/Field, the
     * exact set incr_label_is_registry_symbol admits) plus the structural
     * nodes edges attach to. Everything else -- overwhelmingly Macro, six of
     * the kernel's 8.5M nodes -- is never a lookup target, and a proxy for it
     * would be pure load cost.
     *
     * Safety net for the labels this list does not anticipate: a resolver
     * that upserts an unproxied QN now produces a fresh node that the patch
     * maps back onto its existing row by qualified name, rather than the
     * UNIQUE violation the pre-remap patch would have raised. A resolver that
     * only LOOKS UP still needs its target resident, which is why the list
     * mirrors the registry's own membership rule instead of guessing. */
    /* Preserve the resolver-visible HTTP and Swift signature properties on
     * proxies: an axios instance binding's client + baseURL (#1916).
     * A caller re-resolved alone must
     * compose `api.get('/p')` against its unchanged wrapper exactly as a full
     * build does. Only the two keys, only on the rare Module/Variable rows
     * that carry them; Swift callables retain defaults and parameter counts.
     * Proxies are never written back (cbm_delta_patch skips id <= max_db_id).
     *
     * The other: a node's parent_class where it changes the name the node
     * goes by -- a Go method's QN has no receiver, a class-body variable's QN
     * no class. A document naming `Order.Reset` binds such a node through
     * its owner (doc_links_pdf.c), so a re-resolved document needs it too.
     * Only where owner + name differs from the QN (delta_owner_props).
     *
     * And a generated member's mark (a Java record's implicit accessor, a
     * Method node): the registry seed reads it to register the member by
     * qualified name only, as the full build does (cbm_node_props_generated);
     * without it the proxy came back into the short-name index.
     *
     * And the mark of a Rust method with several implementations: it keeps a
     * re-resolved call to the method weak (cbm_call_confidence).
     *
     * And the signature of a Go method: it tells whether the method fits an
     * interface that is read again.
     *
     * And the extractor's test verdict: the registry seed reads it back
     * (cbm_node_is_test) to rank a test definition below real code, as the
     * full build does with CBMDefinition.is_test; without it every proxy
     * scored as production and a re-resolved caller could bind a test helper
     * the full build ranks last. */
    sqlite3_stmt *stmt = NULL;
    if (sqlite3_prepare_v2(
            db,
            "SELECT id, label, name, qualified_name, file_path,"
            " CASE WHEN label IN ('Module','Variable')"
            " AND instr(properties, '\"http_client\"') > 0"
            " THEN json_object('http_client', json_extract(properties, '$.http_client'),"
            " 'http_base_url', json_extract(properties, '$.http_base_url'))"
            " WHEN instr(properties, '\"param_default_mask\"') > 0"
            " THEN json_object('param_default_mask', json_extract(properties, "
            "'$.param_default_mask'),"
            " 'selector_param_count', json_extract(properties, '$.selector_param_count'),"
            " 'call_selector', json_extract(properties, '$.call_selector'),"
            " 'return_type', json_extract(properties, '$.return_type'))"
            " WHEN instr(properties, '\"swift_type_path\"') > 0"
            " OR instr(properties, '\"swift_extension\"') > 0"
            " THEN json_object('base_classes', json_extract(properties, '$.base_classes'),"
            " 'swift_type_path', json_extract(properties, '$.swift_type_path'),"
            " 'swift_extension', json_extract(properties, '$.swift_extension'),"
            " 'swift_imports', json_extract(properties, '$.swift_imports'))"
            " WHEN label = 'Method'"
            " AND instr(properties, '\"" CBM_PROP_SEVERAL_IMPLS "\"') > 0"
            " THEN json_object('" CBM_PROP_SEVERAL_IMPLS "',"
            " json_extract(properties, '$." CBM_PROP_SEVERAL_IMPLS "'))"
            " WHEN label = 'Method' AND file_path LIKE '%.go'"
            " AND instr(properties, '\"signature\"') > 0"
            " THEN json_object('signature', json_extract(properties, '$.signature'),"
            " 'return_type', json_extract(properties, '$.return_type'))"
            " WHEN instr(properties, '\"base_classes\"') > 0"
            " THEN json_object('base_classes', json_extract(properties, '$.base_classes')) END,"
            " start_line, end_line,"
            " CASE WHEN label IN ('Method','Variable')"
            " AND instr(properties, '\"parent_class\"') > 0"
            " THEN json_extract(properties, '$.parent_class') END,"
            " CASE WHEN label = 'Method'"
            " AND instr(properties, '\"" CBM_PROP_GENERATED "\"') > 0"
            " THEN json_extract(properties, '$." CBM_PROP_GENERATED "') END,"
            " instr(properties, '\"is_test\":true') > 0,"
            " CASE WHEN label IN ('Function','Method')"
            " AND instr(properties, '\"variants\":[') > 0"
            " THEN '\"variants\":' || json_extract(properties, '$.variants') END"
            " FROM nodes"
            " WHERE project = ?1 AND label NOT IN"
            " ('Macro','Comment','Section','Branch','Commit','Tag')"
            " ORDER BY id",
            CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        return -1;
    }
    sqlite3_bind_text(stmt, 1, project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    int step_rc;
    int64_t seeded = 0;
    while ((step_rc = sqlite3_step(stmt)) == SQLITE_ROW) {
        int64_t id = sqlite3_column_int64(stmt, 0);
        const char *label = (const char *)sqlite3_column_text(stmt, 1);
        const char *name = (const char *)sqlite3_column_text(stmt, 2);
        const char *qn = (const char *)sqlite3_column_text(stmt, 3);
        const char *fp = (const char *)sqlite3_column_text(stmt, 4);
        const char *client_props = (const char *)sqlite3_column_text(stmt, 5);
        /* Lines too: a document reference that names a line range binds the
         * definition holding it (markdown_doc_links.rs) during both
         * document re-resolution and a full build. */
        int start_line = sqlite3_column_int(stmt, 6);
        int end_line = sqlite3_column_int(stmt, 7);
        const char *parent = (const char *)sqlite3_column_text(stmt, 8);
        const char *generated = (const char *)sqlite3_column_text(stmt, 9);
        bool is_test = sqlite3_column_int(stmt, 10) != 0;
        char *owner_props =
            parent ? delta_owner_props(project, name, qn, parent, client_props) : NULL;
        const char *props = owner_props ? owner_props : (client_props ? client_props : "{}");
        char *generated_props = delta_generated_props(props, generated);
        const char *seed_props = generated_props ? generated_props : props;
        char *test_props = is_test ? delta_with_member(seed_props, "\"is_test\":true") : NULL;
        seed_props = test_props ? test_props : seed_props;
        /* Every place of a function that its files define several times:
         * another function can lie inside any of them. */
        const char *variants = (const char *)sqlite3_column_text(stmt, 11);
        char *variant_props = variants ? delta_with_member(seed_props, variants) : NULL;
        if ((is_test && !test_props) || (variants && !variant_props)) {
            /* A proxy without its verdict would rank as production code;
             * the run cannot be trusted, as with an id mismatch below. */
            cbm_free(CBM_MEM_CLASS_OTHER, variant_props);
            cbm_free(CBM_MEM_CLASS_OTHER, test_props);
            cbm_free(CBM_MEM_CLASS_OTHER, generated_props);
            cbm_free(CBM_MEM_CLASS_OTHER, owner_props);
            sqlite3_finalize(stmt);
            cbm_log_error("delta.preseed_verdict_alloc_failed", "qn", qn ? qn : "");
            return -1;
        }
        /* Pin the gbuf id to the database id: proxies ARE their rows. */
        cbm_gbuf_set_next_id(gbuf, id);
        int64_t got = cbm_gbuf_upsert_node(gbuf, label, name, qn, fp ? fp : "", start_line,
                                           end_line, variant_props ? variant_props : seed_props);
        cbm_free(CBM_MEM_CLASS_OTHER, variant_props);
        cbm_free(CBM_MEM_CLASS_OTHER, test_props);
        cbm_free(CBM_MEM_CLASS_OTHER, generated_props);
        cbm_free(CBM_MEM_CLASS_OTHER, owner_props);
        if (got != id) {
            /* A QN collision inside the preseed set would silently split
             * identity between RAM and disk; the run cannot be trusted. */
            sqlite3_finalize(stmt);
            cbm_log_error("delta.preseed_id_mismatch", "qn", qn ? qn : "");
            return -1;
        }
        seeded++;
    }
    sqlite3_finalize(stmt);
    if (step_rc != SQLITE_DONE) {
        return -1;
    }
    cbm_gbuf_set_next_id(gbuf, max_id + 1);
    char seeded_buf[32];
    snprintf(seeded_buf, sizeof(seeded_buf), "%lld", (long long)seeded);
    cbm_log_info("delta.preseed", "proxies", seeded_buf);
    return max_id;
}
#endif

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/delta_patch.rs replaces, for comparison. */
/* Patch visitor state: inserts everything above the id watermark. */
typedef struct {
    sqlite3 *db;
    const char *project;
    int64_t max_db_id;
    sqlite3_stmt *node_stmt;
    sqlite3_stmt *edge_stmt;
    sqlite3_stmt *qn_lookup;
    /* gbuf id -> real database id for any fresh node whose qualified
     * name turns out to already exist on disk: a resolver referenced
     * a symbol the narrowed proxy set did not pre-load, so it upserted
     * a stand-in. Mapping it back keeps the existing row authoritative
     * and every edge endpoint database-valid. Appended in ascending
     * gbuf-id order (nodes are visited that way), so lookups binary
     * search -- CBMHashTable stores key POINTERS without copying,
     * which a stack-formatted integer key cannot satisfy. */
    struct {
        int64_t from;
        int64_t to;
    } *remap;
    int remap_count;
    int remap_cap;
    bool failed;
    int64_t nodes;
    int64_t edges;
    int64_t remapped;
} delta_patch_ctx_t;

static void delta_remap_put(delta_patch_ctx_t *ctx, int64_t from, int64_t to) {
    if (ctx->remap_count >= ctx->remap_cap) {
        int ncap = ctx->remap_cap ? ctx->remap_cap * 2 : 256;
        void *grown = realloc(ctx->remap, (size_t)ncap * sizeof(*ctx->remap));
        if (!grown) {
            ctx->failed = true;
            return;
        }
        ctx->remap = grown;
        ctx->remap_cap = ncap;
    }
    ctx->remap[ctx->remap_count].from = from;
    ctx->remap[ctx->remap_count].to = to;
    ctx->remap_count++;
}

static int64_t delta_remap_get(const delta_patch_ctx_t *ctx, int64_t id) {
    if (id <= ctx->max_db_id || ctx->remap_count == 0) {
        return id;
    }
    int lo = 0;
    int hi = ctx->remap_count - 1;
    while (lo <= hi) {
        int mid = lo + (hi - lo) / 2;
        if (ctx->remap[mid].from == id) {
            return ctx->remap[mid].to;
        }
        if (ctx->remap[mid].from < id) {
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }
    return id;
}

static void delta_patch_node(const cbm_gbuf_node_t *node, void *userdata) {
    delta_patch_ctx_t *ctx = (delta_patch_ctx_t *)userdata;
    if (ctx->failed || node->id <= ctx->max_db_id) {
        return;
    }
    if (node->qualified_name) {
        sqlite3_reset(ctx->qn_lookup);
        sqlite3_bind_text(ctx->qn_lookup, 1, ctx->project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
        sqlite3_bind_text(ctx->qn_lookup, 2, node->qualified_name, CBM_NOT_FOUND, SQLITE_TRANSIENT);
        if (sqlite3_step(ctx->qn_lookup) == SQLITE_ROW) {
            /* Already on disk: an unchanged file's symbol. A node from a
             * CHANGED file cannot appear here -- the purge removed it --
             * so repaired files still receive fresh rows. */
            delta_remap_put(ctx, node->id, sqlite3_column_int64(ctx->qn_lookup, 0));
            ctx->remapped++;
            return;
        }
    }
    sqlite3_reset(ctx->node_stmt);
    sqlite3_bind_int64(ctx->node_stmt, 1, node->id);
    sqlite3_bind_text(ctx->node_stmt, 2, ctx->project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_text(ctx->node_stmt, 3, node->label, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_text(ctx->node_stmt, 4, node->name, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_text(ctx->node_stmt, 5, node->qualified_name, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_text(ctx->node_stmt, 6, node->file_path ? node->file_path : "", CBM_NOT_FOUND,
                      SQLITE_TRANSIENT);
    sqlite3_bind_int(ctx->node_stmt, 7, node->start_line);
    sqlite3_bind_int(ctx->node_stmt, 8, node->end_line);
    sqlite3_bind_text(ctx->node_stmt, 9, node->properties_json ? node->properties_json : "{}",
                      CBM_NOT_FOUND, SQLITE_TRANSIENT);
    if (sqlite3_step(ctx->node_stmt) != SQLITE_DONE) {
        ctx->failed = true;
        char id_buf[32];
        snprintf(id_buf, sizeof(id_buf), "%lld", (long long)node->id);
        cbm_log_error("delta.patch_node_failed", "qn",
                      node->qualified_name ? node->qualified_name : "", "err",
                      sqlite3_errmsg(ctx->db));
        cbm_log_error("delta.patch_node_id", "id", id_buf);
        sqlite3_stmt *who = NULL;
        if (sqlite3_prepare_v2(ctx->db, "SELECT label, qualified_name FROM nodes WHERE id = ?1",
                               CBM_NOT_FOUND, &who, NULL) == SQLITE_OK) {
            sqlite3_bind_int64(who, 1, node->id);
            if (sqlite3_step(who) == SQLITE_ROW) {
                cbm_log_error("delta.patch_id_owner", "label",
                              (const char *)sqlite3_column_text(who, 0), "qn",
                              (const char *)sqlite3_column_text(who, 1));
            }
            sqlite3_finalize(who);
        }
        return;
    }
    ctx->nodes++;
}

/* The buffer holds only what this run wrote: the proxies come without edges. An
 * edge between two proxies can be new too: a file that registers a route links
 * the handler of another file to a route that a third file calls. */
static void delta_patch_edge(const cbm_gbuf_edge_t *edge, void *userdata) {
    delta_patch_ctx_t *ctx = (delta_patch_ctx_t *)userdata;
    if (ctx->failed) {
        return;
    }
    int64_t src = delta_remap_get(ctx, edge->source_id);
    int64_t tgt = delta_remap_get(ctx, edge->target_id);
    sqlite3_reset(ctx->edge_stmt);
    sqlite3_bind_text(ctx->edge_stmt, 1, ctx->project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_int64(ctx->edge_stmt, 2, src);
    sqlite3_bind_int64(ctx->edge_stmt, 3, tgt);
    sqlite3_bind_text(ctx->edge_stmt, 4, edge->type, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_text(ctx->edge_stmt, 5, edge->properties_json ? edge->properties_json : "{}",
                      CBM_NOT_FOUND, SQLITE_TRANSIENT);
    if (sqlite3_step(ctx->edge_stmt) != SQLITE_DONE) {
        ctx->failed = true;
        cbm_log_error("delta.patch_edge_failed", "type", edge->type ? edge->type : "");
        return;
    }
    ctx->edges++;
}

/* Re-link the snapshotted inbound edges by qualified name. A target whose QN
 * no longer exists simply matches no row — full-reindex semantics for deleted
 * symbols, dedup by the UNIQUE edge constraint. Returns false on failure.
 *
 * Extracted from cbm_delta_patch to keep that function inside the
 * cognitive-complexity budget; behaviour is unchanged. */
static bool delta_relink_snapshot(sqlite3 *db, const char *project,
                                  const cbm_delta_saved_edge_t *snapshot, int snapshot_count) {
    sqlite3_stmt *relink = NULL;
    if (sqlite3_prepare_v2(db,
                           "INSERT OR IGNORE INTO edges (project, source_id, target_id,"
                           " type, properties)"
                           " SELECT ?1, s.id, t.id, ?2, ?3 FROM nodes s, nodes t"
                           " WHERE s.project = ?1 AND s.qualified_name = ?4"
                           " AND t.project = ?1 AND t.qualified_name = ?5",
                           CBM_NOT_FOUND, &relink, NULL) != SQLITE_OK) {
        return false;
    }
    bool ok = true;
    for (int i = 0; i < snapshot_count && ok; i++) {
        sqlite3_reset(relink);
        sqlite3_bind_text(relink, DELTA_BIND_1, project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_text(relink, DELTA_BIND_2, snapshot[i].type, CBM_NOT_FOUND,
                          DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_text(relink, DELTA_BIND_3, snapshot[i].props, CBM_NOT_FOUND,
                          DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_text(relink, DELTA_BIND_4, snapshot[i].source_qn, CBM_NOT_FOUND,
                          DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_text(relink, DELTA_BIND_5, snapshot[i].target_qn, CBM_NOT_FOUND,
                          DELTA_SQLITE_TRANSIENT);
        ok = sqlite3_step(relink) == SQLITE_DONE;
    }
    sqlite3_finalize(relink);
    return ok;
}

int cbm_pipeline_test_delta_patch_c(cbm_store_t *store, const char *project, cbm_gbuf_t *gbuf,
                                    int64_t max_db_id, const cbm_delta_saved_edge_t *snapshot,
                                    int snapshot_count) {
    sqlite3 *db = cbm_store_get_db(store);
    if (!db) {
        return CBM_NOT_FOUND;
    }
    if (cbm_store_begin(store) != CBM_STORE_OK) {
        return CBM_NOT_FOUND;
    }
    /* This writes the buffer's nodes itself: settle the collision spans first,
     * as the buffer's own dump and flush do. */
    cbm_gbuf_settle_variants(gbuf);
    delta_patch_ctx_t ctx = {.db = db, .project = project, .max_db_id = max_db_id};
    if (sqlite3_prepare_v2(db,
                           "SELECT id FROM nodes WHERE project = ?1"
                           " AND qualified_name = ?2",
                           CBM_NOT_FOUND, &ctx.qn_lookup, NULL) != SQLITE_OK) {
        cbm_store_rollback(store);
        return CBM_NOT_FOUND;
    }
    if (sqlite3_prepare_v2(db,
                           "INSERT INTO nodes (id, project, label, name, qualified_name,"
                           " file_path, start_line, end_line, properties)"
                           " VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                           CBM_NOT_FOUND, &ctx.node_stmt, NULL) != SQLITE_OK ||
        sqlite3_prepare_v2(db,
                           "INSERT OR IGNORE INTO edges (project, source_id, target_id, type,"
                           " properties) VALUES (?1,?2,?3,?4,?5)",
                           CBM_NOT_FOUND, &ctx.edge_stmt, NULL) != SQLITE_OK) {
        sqlite3_finalize(ctx.node_stmt);
        sqlite3_finalize(ctx.edge_stmt);
        sqlite3_finalize(ctx.qn_lookup);
        free(ctx.remap);
        cbm_store_rollback(store);
        return CBM_NOT_FOUND;
    }
    cbm_gbuf_foreach_node(gbuf, delta_patch_node, &ctx);
    if (!ctx.failed) {
        cbm_gbuf_foreach_edge(gbuf, delta_patch_edge, &ctx);
    }
    sqlite3_finalize(ctx.node_stmt);
    sqlite3_finalize(ctx.edge_stmt);
    sqlite3_finalize(ctx.qn_lookup);

    if (!ctx.failed && snapshot_count > 0 &&
        !delta_relink_snapshot(db, project, snapshot, snapshot_count)) {
        ctx.failed = true;
    }

    if (ctx.failed) {
        free(ctx.remap);
        cbm_store_rollback(store);
        return CBM_NOT_FOUND;
    }
    free(ctx.remap);
    if (cbm_store_commit(store) != CBM_STORE_OK) {
        return CBM_NOT_FOUND;
    }
    char nodes_buf[32];
    char edges_buf[32];
    snprintf(nodes_buf, sizeof(nodes_buf), "%lld", (long long)ctx.nodes);
    snprintf(edges_buf, sizeof(edges_buf), "%lld", (long long)ctx.edges);
    char remap_buf[32];
    snprintf(remap_buf, sizeof(remap_buf), "%lld", (long long)ctx.remapped);
    cbm_log_info("delta.patch", "nodes", nodes_buf, "edges", edges_buf, "remapped", remap_buf);
    return 0;
}
#endif

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/delta_load.rs and delta_derived.rs replace, for
 * comparison. */
int cbm_pipeline_test_delta_load_files_c(cbm_store_t *store, const char *project,
                                         cbm_gbuf_t *files) {
    sqlite3 *db = cbm_store_get_db(store);
    sqlite3_stmt *stmt = NULL;
    if (!db ||
        sqlite3_prepare_v2(db,
                           "SELECT id, name, qualified_name, file_path,"
                           " CASE WHEN instr(properties, '\"change_count\"') > 0"
                           " THEN json_remove(properties, '$.last_modified', '$.change_count')"
                           " ELSE properties END"
                           " FROM nodes WHERE project = ?1 AND label = 'File' ORDER BY id",
                           CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        return CBM_NOT_FOUND;
    }
    sqlite3_bind_text(stmt, DELTA_BIND_1, project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
    int rc;
    while ((rc = sqlite3_step(stmt)) == SQLITE_ROW) {
        int64_t id = sqlite3_column_int64(stmt, 0);
        cbm_gbuf_set_next_id(files, id);
        if (cbm_gbuf_upsert_node(files, "File", (const char *)sqlite3_column_text(stmt, 1),
                                 (const char *)sqlite3_column_text(stmt, 2),
                                 (const char *)sqlite3_column_text(stmt, 3), 0, 0,
                                 (const char *)sqlite3_column_text(stmt, 4)) != id) {
            break;
        }
    }
    sqlite3_finalize(stmt);
    return rc == SQLITE_DONE ? 0 : CBM_NOT_FOUND;
}

/* Run one statement that binds `count` texts from ?1. */
static bool delta_exec_texts(sqlite3 *db, const char *sql, const char *const *texts, int count) {
    sqlite3_stmt *stmt = NULL;
    if (sqlite3_prepare_v2(db, sql, CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        return false;
    }
    for (int i = 0; i < count; i++) {
        sqlite3_bind_text(stmt, i + 1, texts[i], CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
    }
    bool ok = sqlite3_step(stmt) == SQLITE_DONE;
    sqlite3_finalize(stmt);
    return ok;
}

/* Edges that the route pass draws from other edges (pass_route_nodes.c). An
 * edge without a source must not make this NULL: NOT NULL drops the row. */
#define DELTA_ROUTE_BRIDGE                                                          \
    "(type = 'DATA_FLOWS' OR (type = 'HANDLES' AND ifnull(json_extract(properties," \
    " '$.source'), '') IN ('infra_match', 'prefix_decorator_bridge')))"

/* The graph as the route, similarity and semantic passes read it, with the
 * stored node ids: every node, and the edges those passes follow. */
int cbm_pipeline_test_delta_load_related_c(cbm_store_t *store, const char *project,
                                           cbm_gbuf_t *gbuf) {
    sqlite3 *db = cbm_store_get_db(store);
    sqlite3_stmt *stmt = NULL;
    if (!db || sqlite3_prepare_v2(db,
                                  /* A full build adds the variants when it saves the graph,
                                   * so its passes do not see them. */
                                  "SELECT id, label, name, qualified_name, file_path, start_line,"
                                  " end_line, CASE WHEN instr(properties, '\"variants\":') > 0"
                                  " THEN json_remove(properties, '$.variants') ELSE properties END"
                                  " FROM nodes WHERE project = ?1 ORDER BY id",
                                  CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        return CBM_NOT_FOUND;
    }
    sqlite3_bind_text(stmt, DELTA_BIND_1, project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
    int rc;
    while ((rc = sqlite3_step(stmt)) == SQLITE_ROW) {
        int64_t id = sqlite3_column_int64(stmt, 0);
        cbm_gbuf_set_next_id(gbuf, id);
        if (cbm_gbuf_upsert_node(gbuf, (const char *)sqlite3_column_text(stmt, 1),
                                 (const char *)sqlite3_column_text(stmt, 2),
                                 (const char *)sqlite3_column_text(stmt, 3),
                                 (const char *)sqlite3_column_text(stmt, 4),
                                 sqlite3_column_int(stmt, 5), sqlite3_column_int(stmt, 6),
                                 (const char *)sqlite3_column_text(stmt, 7)) != id) {
            break;
        }
    }
    sqlite3_finalize(stmt);
    if (rc != SQLITE_DONE ||
        sqlite3_prepare_v2(db,
                           "SELECT source_id, target_id, type, CASE WHEN type IN"
                           " ('HTTP_CALLS', 'ASYNC_CALLS', 'HANDLES', 'INFRA_MAPS')"
                           " THEN properties ELSE '{}' END FROM edges WHERE project = ?1"
                           " AND type IN ('CALLS', 'DEFINES', 'MENTIONS', 'DEFINES_METHOD',"
                           " 'IMPLEMENTS', 'INHERITS', 'HTTP_CALLS', 'ASYNC_CALLS', 'HANDLES',"
                           " 'INFRA_MAPS') AND NOT " DELTA_ROUTE_BRIDGE " ORDER BY id",
                           CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        return CBM_NOT_FOUND;
    }
    sqlite3_bind_text(stmt, DELTA_BIND_1, project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
    while ((rc = sqlite3_step(stmt)) == SQLITE_ROW) {
        cbm_gbuf_insert_edge(gbuf, sqlite3_column_int64(stmt, 0), sqlite3_column_int64(stmt, 1),
                             (const char *)sqlite3_column_text(stmt, 2),
                             (const char *)sqlite3_column_text(stmt, 3));
    }
    sqlite3_finalize(stmt);
    return rc == SQLITE_DONE ? 0 : CBM_NOT_FOUND;
}

static bool delta_insert_edges(sqlite3 *db, const char *project, const cbm_gbuf_t *gbuf,
                               const char *const *types) {
    sqlite3_stmt *stmt = NULL;
    bool ok = sqlite3_prepare_v2(db,
                                 "INSERT OR IGNORE INTO edges (project, source_id, target_id, type,"
                                 " properties) VALUES (?1,?2,?3,?4,?5)",
                                 CBM_NOT_FOUND, &stmt, NULL) == SQLITE_OK;
    for (size_t t = 0; types[t]; t++) {
        const cbm_gbuf_edge_t **edges = NULL;
        int count = 0;
        (void)cbm_gbuf_find_edges_by_type(gbuf, types[t], &edges, &count);
        for (int i = 0; ok && i < count; i++) {
            sqlite3_reset(stmt);
            sqlite3_bind_text(stmt, 1, project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
            sqlite3_bind_int64(stmt, 2, edges[i]->source_id);
            sqlite3_bind_int64(stmt, 3, edges[i]->target_id);
            sqlite3_bind_text(stmt, 4, types[t], CBM_NOT_FOUND, SQLITE_STATIC);
            sqlite3_bind_text(stmt, 5, edges[i]->properties_json, CBM_NOT_FOUND,
                              DELTA_SQLITE_TRANSIENT);
            ok = sqlite3_step(stmt) == SQLITE_DONE;
        }
    }
    sqlite3_finalize(stmt);
    return ok;
}

static bool delta_insert_vectors(sqlite3 *db, const char *project, const cbm_gbuf_t *gbuf) {
    int nodes = 0;
    int tokens = 0;
    const CBMDumpVector *node = cbm_gbuf_vectors(gbuf, &nodes);
    const CBMDumpTokenVec *token = cbm_gbuf_token_vectors(gbuf, &tokens);
    sqlite3_stmt *stmt = NULL;
    bool ok = sqlite3_prepare_v2(db,
                                 "INSERT INTO node_vectors (node_id, project, vector)"
                                 " VALUES (?1,?2,?3)",
                                 CBM_NOT_FOUND, &stmt, NULL) == SQLITE_OK;
    for (int i = 0; ok && i < nodes; i++) {
        sqlite3_reset(stmt);
        sqlite3_bind_int64(stmt, 1, node[i].node_id);
        sqlite3_bind_text(stmt, 2, project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_blob(stmt, 3, node[i].vector, node[i].vector_len, SQLITE_STATIC);
        ok = sqlite3_step(stmt) == SQLITE_DONE;
    }
    sqlite3_finalize(stmt);
    stmt = NULL;
    /* idf in thousandths, as in the dump (sqlite_writer.c). */
    ok = ok && sqlite3_prepare_v2(db,
                                  "INSERT INTO token_vectors (id, project, token, vector, idf)"
                                  " VALUES (?1,?2,?3,?4,?5)",
                                  CBM_NOT_FOUND, &stmt, NULL) == SQLITE_OK;
    for (int i = 0; ok && i < tokens; i++) {
        sqlite3_reset(stmt);
        sqlite3_bind_int64(stmt, 1, token[i].id);
        sqlite3_bind_text(stmt, 2, project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_text(stmt, 3, token[i].token, CBM_NOT_FOUND, SQLITE_STATIC);
        sqlite3_bind_blob(stmt, 4, token[i].vector, token[i].vector_len, SQLITE_STATIC);
        sqlite3_bind_int64(stmt, 5, (int64_t)(token[i].idf * 1000));
        ok = sqlite3_step(stmt) == SQLITE_DONE;
    }
    sqlite3_finalize(stmt);
    return ok;
}

/* Store what the route pass made: Routes with a new id, and their edges. */
int cbm_pipeline_test_delta_write_routes_c(cbm_store_t *store, const char *project,
                                           const cbm_gbuf_t *gbuf, int64_t first_new_id) {
    static const char *const types[] = {"HTTP_CALLS", "ASYNC_CALLS", "HANDLES",
                                        "INFRA_MAPS", "DATA_FLOWS",  NULL};
    sqlite3 *db = cbm_store_get_db(store);
    if (!db || cbm_store_begin(store) != CBM_STORE_OK) {
        return CBM_NOT_FOUND;
    }
    sqlite3_stmt *stmt = NULL;
    bool ok = delta_exec_texts(db, "DELETE FROM edges WHERE project = ?1 AND " DELTA_ROUTE_BRIDGE,
                               &project, DELTA_BIND_1) &&
              sqlite3_prepare_v2(db,
                                 "INSERT INTO nodes (id, project, label, name, qualified_name,"
                                 " file_path, start_line, end_line, properties)"
                                 " VALUES (?1,?2,'Route',?3,?4,?5,?6,?7,?8)",
                                 CBM_NOT_FOUND, &stmt, NULL) == SQLITE_OK;
    const cbm_gbuf_node_t **routes = NULL;
    int count = 0;
    (void)cbm_gbuf_find_by_label(gbuf, "Route", &routes, &count);
    for (int i = 0; ok && i < count; i++) {
        const cbm_gbuf_node_t *n = routes[i];
        if (n->id < first_new_id) {
            continue;
        }
        sqlite3_reset(stmt);
        sqlite3_bind_int64(stmt, 1, n->id);
        sqlite3_bind_text(stmt, 2, project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_text(stmt, 3, n->name, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_text(stmt, 4, n->qualified_name, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_text(stmt, 5, n->file_path ? n->file_path : "", CBM_NOT_FOUND,
                          DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_int(stmt, 6, n->start_line);
        sqlite3_bind_int(stmt, 7, n->end_line);
        sqlite3_bind_text(stmt, 8, n->properties_json, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
        ok = sqlite3_step(stmt) == SQLITE_DONE;
    }
    sqlite3_finalize(stmt);
    if (!ok || !delta_insert_edges(db, project, gbuf, types)) {
        cbm_store_rollback(store);
        return CBM_NOT_FOUND;
    }
    return cbm_store_commit(store) == CBM_STORE_OK ? 0 : CBM_NOT_FOUND;
}

/* Replace what the similarity and semantic passes store, as a whole. */
typedef struct {
    sqlite3_stmt *stmt;
    bool ok;
} delta_tags_t;

static void delta_update_tags(const cbm_gbuf_node_t *node, void *userdata) {
    delta_tags_t *tags = userdata;
    if (!tags->ok || !node->properties_json || !strstr(node->properties_json, "\"decorators\":")) {
        return;
    }
    sqlite3_reset(tags->stmt);
    sqlite3_bind_text(tags->stmt, 1, node->properties_json, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
    sqlite3_bind_int64(tags->stmt, 2, node->id);
    tags->ok = sqlite3_step(tags->stmt) == SQLITE_DONE;
}

/* The tags of a node count the words of all others (decorator_tags/mod.rs). */
static bool delta_write_decorator_tags(sqlite3 *db, const cbm_gbuf_t *gbuf) {
    delta_tags_t tags = {0};
    tags.ok = sqlite3_prepare_v2(db,
                                 "UPDATE nodes SET properties = CASE"
                                 " WHEN json_extract(?1, '$.decorator_tags') IS NULL"
                                 " THEN json_remove(properties, '$.decorator_tags')"
                                 " ELSE json_set(properties, '$.decorator_tags',"
                                 " json(json_extract(?1, '$.decorator_tags'))) END"
                                 " WHERE id = ?2 AND json_extract(properties, '$.decorator_tags')"
                                 " IS NOT json_extract(?1, '$.decorator_tags')",
                                 CBM_NOT_FOUND, &tags.stmt, NULL) == SQLITE_OK;
    cbm_gbuf_foreach_node(gbuf, delta_update_tags, &tags);
    sqlite3_finalize(tags.stmt);
    return tags.ok;
}

int cbm_pipeline_test_delta_write_related_c(cbm_store_t *store, const char *project,
                                            const cbm_gbuf_t *gbuf) {
    static const char *const types[] = {"SIMILAR_TO", "SEMANTICALLY_RELATED", "OVERRIDE", NULL};
    sqlite3 *db = cbm_store_get_db(store);
    if (!db || cbm_store_begin(store) != CBM_STORE_OK) {
        return CBM_NOT_FOUND;
    }
    bool ok = sqlite3_exec(db,
                           "CREATE TABLE IF NOT EXISTS node_vectors (node_id INTEGER PRIMARY KEY,"
                           " project TEXT NOT NULL, vector BLOB NOT NULL);"
                           "CREATE TABLE IF NOT EXISTS token_vectors (id INTEGER PRIMARY KEY,"
                           " project TEXT NOT NULL, token TEXT NOT NULL, vector BLOB NOT NULL,"
                           " idf INTEGER NOT NULL);",
                           NULL, NULL, NULL) == SQLITE_OK &&
              delta_exec_texts(db,
                               "DELETE FROM edges WHERE project = ?1"
                               " AND type IN ('SIMILAR_TO', 'SEMANTICALLY_RELATED')",
                               &project, DELTA_BIND_1) &&
              /* Go and Kubernetes have their own passes for these. */
              delta_exec_texts(db,
                               "DELETE FROM edges WHERE project = ?1 AND type = 'OVERRIDE'"
                               " AND source_id IN (SELECT id FROM nodes WHERE project = ?1"
                               " AND label = 'Method' AND file_path NOT LIKE '%.go')",
                               &project, DELTA_BIND_1) &&
              delta_exec_texts(db, "DELETE FROM node_vectors WHERE project = ?1", &project,
                               DELTA_BIND_1) &&
              delta_exec_texts(db, "DELETE FROM token_vectors WHERE project = ?1", &project,
                               DELTA_BIND_1) &&
              delta_insert_edges(db, project, gbuf, types) &&
              delta_write_decorator_tags(db, gbuf) && delta_insert_vectors(db, project, gbuf);
    if (!ok) {
        cbm_store_rollback(store);
        return CBM_NOT_FOUND;
    }
    return cbm_store_commit(store) == CBM_STORE_OK ? 0 : CBM_NOT_FOUND;
}

int cbm_pipeline_test_delta_file_defines_c(cbm_store_t *store, const char *project,
                                           const char *path, bool *stored) {
    sqlite3 *db = cbm_store_get_db(store);
    sqlite3_stmt *stmt = NULL;
    /* Function, Method, and DEFINITION_LABELS of semantic_edges/docs.rs */
    if (!db || sqlite3_prepare_v2(db,
                                  "SELECT COALESCE(MAX(label = 'File'), 0), COALESCE(MAX(label IN"
                                  " ('Function','Method','Class','Struct','Interface','Enum',"
                                  "'Type','Trait','Field','Variable','Constant','Macro')), 0)"
                                  " FROM nodes WHERE project = ?1 AND file_path = ?2",
                                  CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        return CBM_NOT_FOUND;
    }
    sqlite3_bind_text(stmt, DELTA_BIND_1, project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
    sqlite3_bind_text(stmt, DELTA_BIND_2, path, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
    int defines = CBM_NOT_FOUND;
    if (sqlite3_step(stmt) == SQLITE_ROW) {
        *stored = sqlite3_column_int(stmt, 0) != 0;
        defines = sqlite3_column_int(stmt, 1);
    }
    sqlite3_finalize(stmt);
    return defines;
}

int cbm_pipeline_test_delta_merge_candidates_c(cbm_store_t *store, const char *project,
                                               const char *const *paths, int path_count,
                                               const cbm_doc_candidate_t *rows, int row_count) {
    sqlite3 *db = cbm_store_get_db(store);
    if (!db || cbm_store_begin(store) != CBM_STORE_OK) {
        return CBM_NOT_FOUND;
    }
    bool ok = delta_exec_texts(db,
                               "DELETE FROM doc_link_candidates WHERE project = ?1 AND section_qn"
                               " NOT IN (SELECT qualified_name FROM nodes WHERE project = ?1)",
                               &project, DELTA_BIND_1);
    for (int i = 0; ok && i < path_count; i++) {
        const char *texts[] = {project, paths[i]};
        ok = delta_exec_texts(db,
                              "DELETE FROM doc_link_candidates WHERE project = ?1 AND section_qn IN"
                              " (SELECT qualified_name FROM nodes WHERE project = ?1"
                              " AND file_path = ?2)",
                              texts, DELTA_BIND_2);
    }
    sqlite3_stmt *stmt = NULL;
    ok = ok && sqlite3_prepare_v2(db,
                                  "INSERT INTO doc_link_candidates (project, section_qn,"
                                  " target_qn, rank, score, p, evidence)"
                                  " VALUES (?1,?2,?3,?4,?5,?6,?7)",
                                  CBM_NOT_FOUND, &stmt, NULL) == SQLITE_OK;
    for (int i = 0; ok && i < row_count; i++) {
        if (!rows[i].section_qn || !rows[i].target_qn) {
            continue;
        }
        sqlite3_reset(stmt);
        sqlite3_bind_text(stmt, 1, project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_text(stmt, 2, rows[i].section_qn, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_text(stmt, 3, rows[i].target_qn, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
        sqlite3_bind_int(stmt, 4, rows[i].rank);
        sqlite3_bind_double(stmt, 5, rows[i].score);
        sqlite3_bind_double(stmt, 6, rows[i].p);
        sqlite3_bind_text(stmt, 7, rows[i].evidence ? rows[i].evidence : "", CBM_NOT_FOUND,
                          DELTA_SQLITE_TRANSIENT);
        ok = sqlite3_step(stmt) == SQLITE_DONE;
    }
    sqlite3_finalize(stmt);
    if (!ok) {
        cbm_store_rollback(store);
        return CBM_NOT_FOUND;
    }
    return cbm_store_commit(store) == CBM_STORE_OK ? 0 : CBM_NOT_FOUND;
}

typedef struct {
    sqlite3_stmt *stmt;
    const char *project;
    bool failed;
} delta_git_ctx_t;

static void delta_write_file_props(const cbm_gbuf_node_t *node, void *userdata) {
    delta_git_ctx_t *ctx = userdata;
    sqlite3_reset(ctx->stmt);
    sqlite3_bind_int64(ctx->stmt, DELTA_BIND_1, node->id);
    sqlite3_bind_text(ctx->stmt, DELTA_BIND_2, node->properties_json, CBM_NOT_FOUND,
                      DELTA_SQLITE_TRANSIENT);
    ctx->failed = ctx->failed || sqlite3_step(ctx->stmt) != SQLITE_DONE;
}

static void delta_write_coupling(const cbm_gbuf_edge_t *edge, void *userdata) {
    delta_git_ctx_t *ctx = userdata;
    sqlite3_reset(ctx->stmt);
    sqlite3_bind_text(ctx->stmt, DELTA_BIND_1, ctx->project, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
    sqlite3_bind_int64(ctx->stmt, DELTA_BIND_2, edge->source_id);
    sqlite3_bind_int64(ctx->stmt, DELTA_BIND_3, edge->target_id);
    sqlite3_bind_text(ctx->stmt, DELTA_BIND_4, edge->type, CBM_NOT_FOUND, DELTA_SQLITE_TRANSIENT);
    sqlite3_bind_text(ctx->stmt, DELTA_BIND_5, edge->properties_json, CBM_NOT_FOUND,
                      DELTA_SQLITE_TRANSIENT);
    ctx->failed = ctx->failed || sqlite3_step(ctx->stmt) != SQLITE_DONE;
}

int cbm_pipeline_test_delta_write_git_c(cbm_store_t *store, const char *project,
                                        const cbm_gbuf_t *files, const char *branch_name,
                                        const char *branch_qn, const char *branch_props) {
    sqlite3 *db = cbm_store_get_db(store);
    if (!db || cbm_store_begin(store) != CBM_STORE_OK) {
        return CBM_NOT_FOUND;
    }
    const char *branch[] = {project, branch_name, branch_qn, branch_props};
    const char *branch_edge[] = {project, branch_props};
    bool ok = delta_exec_texts(db,
                               "UPDATE nodes SET name = ?2, qualified_name = ?3, properties = ?4"
                               " WHERE project = ?1 AND label = 'Branch'",
                               branch, DELTA_BIND_4) &&
              delta_exec_texts(db,
                               "UPDATE edges SET properties = ?2"
                               " WHERE project = ?1 AND type = 'HAS_BRANCH'",
                               branch_edge, DELTA_BIND_2) &&
              delta_exec_texts(db,
                               "INSERT OR IGNORE INTO edges (project, source_id, target_id, type,"
                               " properties) SELECT ?1, top.id, n.id, CASE n.label"
                               " WHEN 'File' THEN 'CONTAINS_FILE' ELSE 'CONTAINS_FOLDER' END, '{}'"
                               " FROM nodes top CROSS JOIN nodes n WHERE top.project = ?1"
                               " AND top.label = 'Branch' AND n.project = ?1"
                               " AND n.label IN ('File', 'Folder') AND instr(n.file_path, '/') = 0",
                               &project, DELTA_BIND_1) &&
              delta_exec_texts(db,
                               "DELETE FROM edges WHERE project = ?1"
                               " AND type = 'FILE_CHANGES_WITH'",
                               &project, DELTA_BIND_1);
    delta_git_ctx_t ctx = {.project = project};
    if (ok && sqlite3_prepare_v2(db,
                                 "UPDATE nodes SET properties = ?2"
                                 " WHERE id = ?1 AND properties <> ?2",
                                 CBM_NOT_FOUND, &ctx.stmt, NULL) == SQLITE_OK) {
        cbm_gbuf_foreach_node(files, delta_write_file_props, &ctx);
    } else {
        ok = false;
    }
    sqlite3_finalize(ctx.stmt);
    ctx.stmt = NULL;
    if (ok && sqlite3_prepare_v2(db,
                                 "INSERT INTO edges (project, source_id, target_id, type,"
                                 " properties) VALUES (?1,?2,?3,?4,?5)",
                                 CBM_NOT_FOUND, &ctx.stmt, NULL) == SQLITE_OK) {
        cbm_gbuf_foreach_edge(files, delta_write_coupling, &ctx);
    } else {
        ok = false;
    }
    sqlite3_finalize(ctx.stmt);
    if (!ok || ctx.failed) {
        cbm_store_rollback(store);
        return CBM_NOT_FOUND;
    }
    return cbm_store_commit(store) == CBM_STORE_OK ? 0 : CBM_NOT_FOUND;
}
#endif
