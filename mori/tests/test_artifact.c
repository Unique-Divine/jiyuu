/*
 * test_artifact.c — Tests for persistent artifact export/import.
 */
#include "test_framework.h"
#include "test_helpers.h"
#include "sqlite3.h" /* vendored/sqlite3 — seed a legacy project_summaries row in ADR tests */
#include "store/store.h"
#include "pipeline/artifact.h"
#include "pipeline/pipeline.h"
#include "foundation/compat.h"
#include "foundation/compat_fs.h"
#include "foundation/log.h"
#include "foundation/platform.h"

#include <sys/stat.h>
#include <stdio.h>
#ifndef _WIN32
#include <unistd.h> /* symlink for the checked-in artifact-dir link */
#endif
#include <stdarg.h>
#include <string.h>

/* ── Helpers ─────────────────────────────────────────────────────── */

static char g_tmpdir[1024];
static char g_repo[1024];
static char g_db[1024];
enum { ART_TEST_LOG_BUF = 32768 };
static char g_log_capture[ART_TEST_LOG_BUF];
static CBMLogLevel g_prev_log_level;

static void setup_artifact_test(void) {
    snprintf(g_tmpdir, sizeof(g_tmpdir), "%s/cbm_test_artifact_XXXXXX", cbm_tmpdir());
    cbm_mkdtemp(g_tmpdir);

    snprintf(g_repo, sizeof(g_repo), "%s/repo", g_tmpdir);
    cbm_mkdir_p(g_repo, 0755);

    snprintf(g_db, sizeof(g_db), "%s/test.db", g_tmpdir);
}

/* Create a minimal but valid DB with some nodes and edges. */
static void create_test_db(const char *path) {
    cbm_store_t *s = cbm_store_open_path(path);
    if (!s) {
        return;
    }

    cbm_store_exec(s, "INSERT OR IGNORE INTO projects(name, indexed_at, root_path) "
                      "VALUES('test-proj', '2026-01-01', '/tmp/test');");

    cbm_store_exec(s, "INSERT INTO nodes(project, label, name, qualified_name, file_path) "
                      "VALUES('test-proj', 'Function', 'foo', 'test-proj.foo', 'main.c');");
    cbm_store_exec(s, "INSERT INTO nodes(project, label, name, qualified_name, file_path) "
                      "VALUES('test-proj', 'Function', 'bar', 'test-proj.bar', 'main.c');");

    cbm_store_exec(s, "INSERT INTO edges(project, source_id, target_id, type) "
                      "VALUES('test-proj', 1, 2, 'CALLS');");

    cbm_store_close(s);
}

static void cleanup_dir(const char *path) {
    char cmd[2048];
    snprintf(cmd, sizeof(cmd), "rm -rf '%s'", path);
    (void)system(cmd);
}

/* Remove a destination graph DB (+ its -wal/-shm/-journal) while leaving the ADR
 * sidecar "<db>.adr.db" in place. Import only runs when the graph DB is missing
 * (try_artifact_bootstrap); this mirrors that shape so the import rename does not
 * hit an existing file (which Windows refuses, unlike POSIX). */
static void remove_graph_db_keep_sidecar(const char *db) {
    char p[1200];
    (void)cbm_unlink(db);
    snprintf(p, sizeof(p), "%s-wal", db);
    (void)cbm_unlink(p);
    snprintf(p, sizeof(p), "%s-shm", db);
    (void)cbm_unlink(p);
    snprintf(p, sizeof(p), "%s-journal", db);
    (void)cbm_unlink(p);
}

static void write_text_file(const char *path, const char *text) {
    FILE *fp = fopen(path, "w");
    if (!fp) {
        return;
    }
    fputs(text, fp);
    fclose(fp);
}

static void capture_log_sink(const char *line) {
    size_t used = strlen(g_log_capture);
    size_t avail = sizeof(g_log_capture) - used;
    if (avail <= 1) {
        return;
    }
    int n = snprintf(g_log_capture + used, avail, "%s\n", line);
    if (n < 0 || (size_t)n >= avail) {
        g_log_capture[sizeof(g_log_capture) - 1] = '\0';
    }
}

static void capture_logs_start(void) {
    g_log_capture[0] = '\0';
    g_prev_log_level = cbm_log_get_level();
    cbm_log_set_level(CBM_LOG_DEBUG);
    cbm_log_set_sink(capture_log_sink);
}

static const char *capture_logs_end(void) {
    cbm_log_set_sink(NULL);
    cbm_log_set_level(g_prev_log_level);
    return g_log_capture;
}

/* ── Tests ───────────────────────────────────────────────────────── */

/* Rewrite the "original_size" number in an artifact.json in place, adding
 * `delta` to it. Returns false if the field / a digit run isn't found. */
static bool bump_artifact_original_size(const char *meta_path, long delta) {
    FILE *fp = fopen(meta_path, "rb");
    if (!fp) {
        return false;
    }
    char buf[4096];
    size_t n = fread(buf, 1, sizeof(buf) - 1, fp);
    fclose(fp);
    buf[n] = '\0';
    char *key = strstr(buf, "\"original_size\"");
    if (!key) {
        return false;
    }
    char *colon = strchr(key, ':');
    if (!colon) {
        return false;
    }
    char *ds = colon + 1;
    while (*ds == ' ' || *ds == '\t') {
        ds++;
    }
    char *de = ds;
    while (*de >= '0' && *de <= '9') {
        de++;
    }
    if (de == ds) {
        return false;
    }
    long val = strtol(ds, NULL, 10) + delta;
    char out[4096];
    int pre = (int)(ds - buf);
    snprintf(out, sizeof(out), "%.*s%ld%s", pre, buf, val, de);
    fp = fopen(meta_path, "wb");
    if (!fp) {
        return false;
    }
    fwrite(out, 1, strlen(out), fp);
    fclose(fp);
    return true;
}

/* The decompressed size is driven by the zstd frame's own content-size header,
 * not the separately-stored original_size field (which travels in plaintext
 * artifact.json and is trivially editable). A mismatch between the two must be
 * rejected — this is the check that keeps the destination allocation and the
 * decoder capacity pinned to the same verified size, so a doctored size can
 * never make the decoder write past the buffer. */
TEST(artifact_import_rejects_size_mismatch) {
    setup_artifact_test();
    create_test_db(g_db);
    ASSERT_EQ(cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST), 0);

    char meta[1024];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", g_repo);
    ASSERT_TRUE(
        bump_artifact_original_size(meta, 4096)); /* claim 4 KiB more than the frame holds */

    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", g_tmpdir);
    int rc = cbm_artifact_import(g_repo, import_db, NULL);
    ASSERT_NEQ(rc, 0); /* must reject the mismatch, not import on the doctored size */

    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_export_fast_roundtrip) {
    setup_artifact_test();
    create_test_db(g_db);

    /* Export with fast quality (zstd -3, no index stripping) */
    int rc = cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST);
    ASSERT_EQ(rc, 0);

    /* Verify artifact files exist */
    char zst[1024];
    snprintf(zst, sizeof(zst), "%s/.codebase-memory/graph.db.zst", g_repo);
    struct stat st;
    ASSERT_EQ(stat(zst, &st), 0);
    ASSERT_GT((int)st.st_size, 0);

    char meta[1024];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", g_repo);
    ASSERT_EQ(stat(meta, &st), 0);

    /* Import to a new path */
    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", g_tmpdir);
    rc = cbm_artifact_import(g_repo, import_db, NULL);
    ASSERT_EQ(rc, 0);

    /* Verify imported DB has correct data */
    cbm_store_t *s = cbm_store_open_path(import_db);
    ASSERT_NOT_NULL(s);
    int nodes = cbm_store_count_nodes(s, "test-proj");
    int edges = cbm_store_count_edges(s, "test-proj");
    ASSERT_EQ(nodes, 2);
    ASSERT_EQ(edges, 1);
    cbm_store_close(s);

    cleanup_dir(g_tmpdir);
    PASS();
}

/* Byte 18 of an SQLite file: 1 in delete mode, 2 in WAL mode. Reading the byte
 * cannot change the mode, as opening the store does. */
static int journal_byte(const char *path) {
    FILE *f = fopen(path, "rb");
    if (!f) {
        return -1;
    }
    int byte = fseek(f, 18, SEEK_SET) == 0 ? fgetc(f) : -1;
    (void)fclose(f);
    return byte;
}

/* The ADR travels with the exported artifact: it lives in the "<db>.adr.db"
 * sidecar, and export must carry it into graph.db.zst so an import restores it
 * into the destination's sidecar (round-2 review item 7d). */
TEST(artifact_export_roundtrip_keeps_adr) {
    setup_artifact_test();
    create_test_db(g_db);

    const char *adr_text = "# Decision\nThe team chose the sidecar design.";
    cbm_store_t *src = cbm_store_open_path(g_db);
    ASSERT_NOT_NULL(src);
    ASSERT_EQ(cbm_store_adr_store(src, "test-proj", adr_text), CBM_STORE_OK);
    cbm_store_close(src);

    ASSERT_EQ(cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST), 0);

    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", g_tmpdir);
    ASSERT_EQ(cbm_artifact_import(g_repo, import_db, NULL), 0);
    ASSERT_EQ(journal_byte(import_db), 1);

    /* The imported project starts with the team's ADR (restored into the
     * destination sidecar by import). */
    cbm_store_t *dst = cbm_store_open_path(import_db);
    ASSERT_NOT_NULL(dst);
    cbm_adr_t adr = {0};
    ASSERT_EQ(cbm_store_adr_get(dst, "test-proj", &adr), CBM_STORE_OK);
    ASSERT_NOT_NULL(adr.content);
    ASSERT_STR_EQ(adr.content, adr_text);
    cbm_store_adr_free(&adr);
    cbm_store_close(dst);

    /* The fresh destination sidecar is marked migrated after the import, so a
     * later reindex's migrate-before-delete is a no-op. Opening the sidecar for
     * the restore already commits the marker; the restore itself adds none. */
    char side[1100];
    snprintf(side, sizeof(side), "%s.adr.db", import_db);
    sqlite3 *raw = NULL;
    ASSERT_EQ(sqlite3_open_v2(side, &raw, SQLITE_OPEN_READONLY, NULL), SQLITE_OK);
    sqlite3_stmt *st = NULL;
    ASSERT_EQ(
        sqlite3_prepare_v2(raw, "SELECT value FROM adr_meta WHERE key='migrated';", -1, &st, NULL),
        SQLITE_OK);
    ASSERT_EQ(sqlite3_step(st), SQLITE_ROW);
    sqlite3_finalize(st);
    sqlite3_close(raw);

    cleanup_dir(g_tmpdir);
    PASS();
}

/* Regression: a stale legacy `project_summaries` row that lingers in the graph DB
 * after its ADR was migrated then DELETED must NOT resurrect through an export.
 * With the sidecar empty, the snapshot must ship an empty table, so an import
 * finds no ADR. (Before the DELETE-first fix, VACUUM INTO copied the stale row
 * and import restored a deleted decision record.) */
TEST(artifact_export_without_adr_does_not_resurrect_legacy_row) {
    setup_artifact_test();
    create_test_db(g_db);

    /* Pre-sidecar layout: an ADR lingering only in the graph DB. */
    sqlite3 *raw = NULL;
    ASSERT_EQ(sqlite3_open(g_db, &raw), SQLITE_OK);
    char *sql = sqlite3_mprintf(
        "INSERT INTO project_summaries (project, summary, source_hash, created_at, updated_at) "
        "VALUES (%Q, %Q, '', '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z');",
        "test-proj", "# Decision\nstale, later deleted");
    ASSERT_NOT_NULL(sql);
    ASSERT_EQ(sqlite3_exec(raw, sql, NULL, NULL, NULL), SQLITE_OK);
    sqlite3_free(sql);
    sqlite3_close(raw);

    /* Migrate it into the sidecar (marker set), then DELETE it. The graph row
     * still lingers; the sidecar is now migrated-but-empty. */
    cbm_store_t *s = cbm_store_open_path(g_db);
    ASSERT_NOT_NULL(s);
    ASSERT_EQ(cbm_store_adr_migrate_once(s), CBM_STORE_OK);
    ASSERT_EQ(cbm_store_adr_delete(s, "test-proj"), CBM_STORE_OK);
    cbm_store_close(s);

    ASSERT_EQ(cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST), 0);

    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", g_tmpdir);
    ASSERT_EQ(cbm_artifact_import(g_repo, import_db, NULL), 0);

    cbm_store_t *dst = cbm_store_open_path(import_db);
    ASSERT_NOT_NULL(dst);
    cbm_adr_t adr = {0};
    ASSERT_EQ(cbm_store_adr_get(dst, "test-proj", &adr), CBM_STORE_NOT_FOUND);
    cbm_store_adr_free(&adr);
    cbm_store_close(dst);

    cleanup_dir(g_tmpdir);
    PASS();
}

/* An import must not clobber an ADR already present locally: the restore uses
 * INSERT OR IGNORE, so the teammate's own decision record survives importing a
 * shared artifact. */
TEST(artifact_import_does_not_clobber_local_adr) {
    setup_artifact_test();
    create_test_db(g_db);

    /* The shared artifact carries ADR "A". */
    cbm_store_t *src = cbm_store_open_path(g_db);
    ASSERT_NOT_NULL(src);
    ASSERT_EQ(cbm_store_adr_store(src, "test-proj", "# Decision\nshared A"), CBM_STORE_OK);
    cbm_store_close(src);
    ASSERT_EQ(cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST), 0);

    /* The importing machine already has its own local ADR "B" for this project. */
    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", g_tmpdir);
    cbm_store_t *local = cbm_store_open_path(import_db);
    ASSERT_NOT_NULL(local);
    ASSERT_EQ(cbm_store_adr_store(local, "test-proj", "# Decision\nlocal B"), CBM_STORE_OK);
    cbm_store_close(local);

    /* Import only runs when the graph DB is missing (try_artifact_bootstrap), and
     * Windows cannot rename over an existing file. Remove the destination graph DB
     * (keeping the sidecar + its marker) to match production. */
    remove_graph_db_keep_sidecar(import_db);
    ASSERT_EQ(cbm_artifact_import(g_repo, import_db, NULL), 0);

    /* Local B is preserved — the import did not overwrite it with shared A. */
    cbm_store_t *dst = cbm_store_open_path(import_db);
    ASSERT_NOT_NULL(dst);
    cbm_adr_t adr = {0};
    ASSERT_EQ(cbm_store_adr_get(dst, "test-proj", &adr), CBM_STORE_OK);
    ASSERT_NOT_NULL(adr.content);
    ASSERT_STR_EQ(adr.content, "# Decision\nlocal B");
    cbm_store_adr_free(&adr);
    cbm_store_close(dst);

    cleanup_dir(g_tmpdir);
    PASS();
}

/* The shared ADR must reach a teammate who has ALREADY indexed the project: their
 * sidecar is marked migrated but has no ADR row, so the marker-gated migrate-once
 * would skip it. Import restores-if-absent (ungated), so the artifact's ADR "A"
 * arrives. (On main, import replaced the whole DB, so the ADR always came through;
 * the sidecar must preserve that.) */
TEST(artifact_import_restores_adr_when_local_absent) {
    setup_artifact_test();
    create_test_db(g_db);

    /* The shared artifact carries ADR "A". */
    cbm_store_t *src = cbm_store_open_path(g_db);
    ASSERT_NOT_NULL(src);
    ASSERT_EQ(cbm_store_adr_store(src, "test-proj", "# Decision\nshared A"), CBM_STORE_OK);
    cbm_store_close(src);
    ASSERT_EQ(cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST), 0);

    /* The destination is already indexed: a marked sidecar with NO ADR row. */
    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", g_tmpdir);
    create_test_db(import_db);
    cbm_store_t *pre = cbm_store_open_path(import_db);
    ASSERT_NOT_NULL(pre);
    ASSERT_EQ(cbm_store_adr_migrate_once(pre), CBM_STORE_OK); /* marks the sidecar, no ADR */
    cbm_adr_t none = {0};
    ASSERT_EQ(cbm_store_adr_get(pre, "test-proj", &none), CBM_STORE_NOT_FOUND);
    cbm_store_adr_free(&none);
    cbm_store_close(pre);

    /* Import only runs when the graph DB is missing; remove it (keep the marked
     * sidecar) so the rename succeeds on Windows too. */
    remove_graph_db_keep_sidecar(import_db);
    ASSERT_EQ(cbm_artifact_import(g_repo, import_db, NULL), 0);

    /* The shared ADR "A" is restored despite the pre-existing marker. */
    cbm_store_t *dst = cbm_store_open_path(import_db);
    ASSERT_NOT_NULL(dst);
    cbm_adr_t adr = {0};
    ASSERT_EQ(cbm_store_adr_get(dst, "test-proj", &adr), CBM_STORE_OK);
    ASSERT_NOT_NULL(adr.content);
    ASSERT_STR_EQ(adr.content, "# Decision\nshared A");
    cbm_store_adr_free(&adr);
    cbm_store_close(dst);

    cleanup_dir(g_tmpdir);
    PASS();
}

/* A failed ADR restore must not be silent (#2315 follow-up). A DIRECTORY at
 * "<db>.adr.db" makes the sidecar open fail deterministically (no hook). The
 * graph DB is already installed when the restore runs, so the import still
 * succeeds (best-effort, unchanged), but the team ADR that did not arrive is
 * logged with the store's reason instead of being dropped without a trace. */
TEST(artifact_import_logs_failed_adr_restore) {
    setup_artifact_test();
    create_test_db(g_db);

    cbm_store_t *src = cbm_store_open_path(g_db);
    ASSERT_NOT_NULL(src);
    ASSERT_EQ(cbm_store_adr_store(src, "test-proj", "# Decision\nshared A"), CBM_STORE_OK);
    cbm_store_close(src);
    ASSERT_EQ(cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST), 0);

    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", g_tmpdir);
    char adr_dir[1100];
    snprintf(adr_dir, sizeof(adr_dir), "%s.adr.db", import_db);
    ASSERT_EQ(cbm_mkdir(adr_dir), 0);

    capture_logs_start();
    int rc = cbm_artifact_import(g_repo, import_db, NULL);
    const char *logs = capture_logs_end();

    ASSERT_EQ(rc, 0); /* the graph DB is installed; the restore stays best-effort */
    ASSERT_TRUE(cbm_file_exists(import_db));
    const char *line = strstr(logs, "level=warn msg=artifact.import err=adr_restore");
    ASSERT_NOT_NULL(line);
    /* The store's reason is carried (the text log format maps spaces to '_'). */
    ASSERT(strstr(line, "detail=adr_sidecar_open") != NULL);

    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_export_best_roundtrip) {
    setup_artifact_test();
    create_test_db(g_db);

    /* Export with best quality (zstd -9, index stripping + VACUUM) */
    int rc = cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_BEST);
    ASSERT_EQ(rc, 0);

    /* Source DB should be untouched (VACUUM INTO doesn't modify source) */
    cbm_store_t *src = cbm_store_open_path(g_db);
    ASSERT_NOT_NULL(src);
    ASSERT_EQ(cbm_store_count_nodes(src, "test-proj"), 2);
    cbm_store_close(src);

    /* Import and verify */
    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", g_tmpdir);
    rc = cbm_artifact_import(g_repo, import_db, NULL);
    ASSERT_EQ(rc, 0);

    cbm_store_t *s = cbm_store_open_path(import_db);
    ASSERT_NOT_NULL(s);
    ASSERT_EQ(cbm_store_count_nodes(s, "test-proj"), 2);
    ASSERT_EQ(cbm_store_count_edges(s, "test-proj"), 1);
    cbm_store_close(s);

    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_exists_check) {
    setup_artifact_test();
    create_test_db(g_db);

    /* No artifact yet */
    ASSERT_FALSE(cbm_artifact_exists(g_repo));

    /* Export creates the artifact */
    cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST);
    ASSERT_TRUE(cbm_artifact_exists(g_repo));

    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_commit_hash) {
    setup_artifact_test();
    create_test_db(g_db);

    cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST);

    /* commit hash may be empty if repo is not a git repo, but should not crash */
    char *commit = cbm_artifact_commit(g_repo);
    /* For a non-git directory, commit will be NULL (git rev-parse HEAD fails) */
    free(commit);

    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_write_file_matches_c) {
    /* Each name is prepared by its case: a new file, a file to replace, a
     * directory in its place, a directory in place of the temporary file, and
     * a missing parent. */
    static const char *const names[] = {"new", "old", "taken", "blocked", "missing/file"};
    static const char *const steps[] = {NULL, NULL, "rename_temp", "open_temp", "open_temp"};
    static const char data[] = "caf\xc3\xa9\0more";
    setup_artifact_test();
    for (size_t n = 0; n < sizeof(names) / sizeof(names[0]); n++) {
        cbm_artifact_file_error_t error[2] = {{NULL, 0}, {NULL, 0}};
        for (int side = 0; side < 2; side++) {
            char path[1024];
            char temp[1040];
            snprintf(path, sizeof(path), "%s/side%d", g_tmpdir, side);
            cbm_mkdir_p(path, 0755);
            snprintf(path, sizeof(path), "%s/side%d/%s", g_tmpdir, side, names[n]);
            snprintf(temp, sizeof(temp), "%s.tmp", path);
            if (n == 1) {
                write_text_file(path, "an older and much longer content");
            } else if (n == 2 || n == 3) {
                cbm_mkdir_p(n == 2 ? path : temp, 0755);
            }
            int rc = side == 0
                         ? cbm_rust_artifact_write_file(path, data, sizeof(data), &error[0])
                         : cbm_artifact_test_write_file_c(path, data, sizeof(data), &error[1]);
            ASSERT_EQ(rc, steps[n] ? -1 : 0);
            char content[64] = "";
            FILE *file = steps[n] ? NULL : cbm_fopen(path, "rb");
            size_t len = file ? fread(content, 1, sizeof(content), file) : 0;
            if (file) {
                (void)fclose(file);
            }
            ASSERT_EQ(len, steps[n] ? 0 : sizeof(data));
            ASSERT_EQ(memcmp(content, data, len), 0);
            struct stat st;
            ASSERT_EQ(stat(temp, &st) == 0, n == 3);
        }
        ASSERT_STR_EQ(error[0].err ? error[0].err : "", steps[n] ? steps[n] : "");
        ASSERT_STR_EQ(error[0].err ? error[0].err : "", error[1].err ? error[1].err : "");
        /* Rust fails when it removes the directory, C when it opens it. */
        ASSERT_TRUE(n == 3 || error[0].err_no == error[1].err_no);
        ASSERT_EQ(error[0].err_no != 0, steps[n] != NULL);
    }
    cleanup_dir(g_tmpdir);
    PASS();
}

typedef struct {
    bool clean;
    int rows_rc;
    int disk_rc;
    int64_t mtime_ns;
    int64_t size;
    char trace[16]; /* which questions were asked, in order */
} basis_case_t;

static void basis_note(basis_case_t *basis, const char *what) {
    strncat(basis->trace, what, sizeof(basis->trace) - strlen(basis->trace) - 1);
}

static bool basis_tree_clean(void *data) {
    basis_note(data, "T");
    return ((basis_case_t *)data)->clean;
}

static int basis_rows(void *data, const cbm_file_hash_t **rows, int *count) {
    static const cbm_file_hash_t stored[] = {
        {"shop", ".codebase-memory/.semantic-input/x", "", 1, 1},
        {"shop", "caf\xc3\xa9.py", "", 5, 9},
        {"shop", "b.py", "", INT64_MAX, -1},
    };
    basis_note(data, "R");
    *rows = stored;
    *count = 3;
    return ((basis_case_t *)data)->rows_rc;
}

static int basis_disk(void *data, const char *rel_path, int64_t *mtime_ns, int64_t *size) {
    basis_case_t *basis = data;
    bool last = strcmp(rel_path, "b.py") == 0;
    basis_note(basis, last ? "b" : rel_path[0] == 'c' ? "c" : "?");
    *mtime_ns = last ? INT64_MAX : basis->mtime_ns;
    *size = last ? -1 : basis->size;
    return basis->disk_rc;
}

typedef struct {
    int rows_rc;
    int save_rc;
    char trace[256]; /* the files asked for, and the rows saved */
} reuse_case_t;

static int reuse_rows(void *data, const cbm_file_hash_t **rows, int *count) {
    static const cbm_file_hash_t stored[] = {
        {"other", "a.py", "1", 1, 1},      {"other", ".codebase-memory/x", "2", 1, 1},
        {"other", "gone.py", "3", 1, 1},   {"other", "caf\xc3\xa9.py", "4", 1, 1},
        {"other", "ignored.py", "", 1, 1}, {"other", "two\nlines.py", "5", 1, 1},
    };
    *rows = stored;
    *count = (int)(sizeof(stored) / sizeof(stored[0]));
    return ((reuse_case_t *)data)->rows_rc;
}

static int reuse_disk(void *data, const char *rel_path, int64_t *mtime_ns, int64_t *size) {
    reuse_case_t *run = data;
    size_t used = strlen(run->trace);
    snprintf(run->trace + used, sizeof(run->trace) - used, "?%s", rel_path);
    *mtime_ns = (int64_t)strlen(rel_path);
    *size = INT64_MAX;
    return strcmp(rel_path, "gone.py") == 0;
}

static int reuse_save(void *data, const cbm_file_hash_t *rows, int count) {
    reuse_case_t *run = data;
    for (int i = 0; i < count; i++) {
        size_t used = strlen(run->trace);
        snprintf(run->trace + used, sizeof(run->trace) - used, "=%s,%s,%s,%d,%d", rows[i].project,
                 rows[i].rel_path, rows[i].sha256, (int)rows[i].mtime_ns,
                 rows[i].size == INT64_MAX);
    }
    return run->save_rc;
}

TEST(artifact_reuse_matches_c) {
    static const cbm_artifact_reuse_ops_t ops = {
        .rows = reuse_rows,
        .disk = reuse_disk,
        .save = reuse_save,
    };
#define REUSE_LIST(text) \
    { text, sizeof(text) - 1 }
    static const cbm_artifact_list_t lists[] = {
        {NULL, 0},
        REUSE_LIST("a.py\0"),
        REUSE_LIST("caf\xc3\xa9.py\0\0a.py\0a.py\0"),
        REUSE_LIST("a.py\0gone.py\0caf\xc3\xa9.py\0two\nlines.py\0.codebase-memory/x\0"),
        REUSE_LIST("a.py\0caf"),
    };
#undef REUSE_LIST
    enum { LISTS = sizeof(lists) / sizeof(lists[0]) };
    int results[3] = {0, 0, 0};
    for (int n = 0; n < LISTS * LISTS * LISTS * 3; n++) {
        cbm_artifact_lists_t asked = {lists[n % LISTS], lists[n / LISTS % LISTS],
                                      lists[n / (LISTS * LISTS) % LISTS]};
        int fault = n / (LISTS * LISTS * LISTS);
        reuse_case_t run[2] = {{fault == 1, fault == 2, ""}, {fault == 1, fault == 2, ""}};
        cbm_artifact_reuse_counts_t counts[2] = {{-1, -1, -1}, {-1, -1, -1}};
        int rc = cbm_rust_artifact_reuse(&run[0], &ops, &asked, "shop", &counts[0]);
        ASSERT_EQ(rc, cbm_artifact_test_reuse_c(&run[1], &ops, &asked, "shop", &counts[1]));
        ASSERT_STR_EQ(run[0].trace, run[1].trace);
        ASSERT_EQ(memcmp(&counts[0], &counts[1], sizeof(counts[0])), 0);
        results[rc]++;
    }
    ASSERT_TRUE(results[0] > 0 && results[1] > 0 && results[2] > 0);
    PASS();
}

TEST(artifact_basis_matches_c) {
    static const cbm_artifact_basis_ops_t ops = {
        .tree_clean = basis_tree_clean,
        .rows = basis_rows,
        .disk = basis_disk,
    };
    static const char sha1[] = "0123456789abcdefABCDEF012345678901234567";
    static const char *const commits[] = {"", "main", "0123456789abcdefABCDEF01234567890123456g",
                                          sha1};
    static const basis_case_t cases[] = {
        {true, 0, 0, 5, 9, ""},  {false, 0, 0, 5, 9, ""}, {true, 1, 0, 5, 9, ""},
        {true, 2, 0, 5, 9, ""},  {true, 0, 1, 5, 9, ""},  {true, 0, 2, 5, 9, ""},
        {true, 0, 0, -6, 9, ""}, {true, 0, 0, 5, 8, ""},  {true, 0, 0, 6, 8, ""},
    };
    int trusted = 0;
    for (size_t m = 0; m < sizeof(commits) / sizeof(commits[0]); m++) {
        for (size_t c = 0; c < sizeof(cases) / sizeof(cases[0]); c++) {
            basis_case_t basis[2] = {cases[c], cases[c]};
            char reason[2][512];
            bool ok = cbm_rust_artifact_basis(&basis[0], &ops, commits[m], "shop", reason[0],
                                              sizeof(reason[0]));
            ASSERT_EQ(ok, cbm_artifact_test_basis_c(&basis[1], &ops, commits[m], "shop", reason[1],
                                                    sizeof(reason[1])));
            ASSERT_STR_EQ(reason[0], reason[1]);
            ASSERT_STR_EQ(basis[0].trace, basis[1].trace);
            ASSERT_EQ(ok, reason[0][0] == '\0');
            trusted += ok;
        }
    }
    ASSERT_EQ(trusted, 1);
    PASS();
}

typedef struct {
    int fault; /* the step that fails, or -1 */
    char trace[24];
} export_trace_t;

static int export_trace_step(void *data, cbm_artifact_step_t step) {
    export_trace_t *run = data;
    size_t len = strlen(run->trace);
    if (len + 1 < sizeof(run->trace)) {
        run->trace[len] = "FCZSNBDXAPR"[step];
    }
    return run->fault == (int)step ? -7 : 0;
}

TEST(artifact_export_order_matches_c) {
    for (int fault = -1; fault <= CBM_ARTIFACT_STEP_RELEASE; fault++) {
        export_trace_t run[2] = {{.fault = fault}, {.fault = fault}};
        int rc = cbm_rust_artifact_export(&run[0], export_trace_step);
        ASSERT_EQ(rc, cbm_artifact_test_export_c(&run[1], export_trace_step));
        ASSERT_STR_EQ(run[0].trace, run[1].trace);
        if (fault == -1) {
            ASSERT_EQ(rc, 0);
            ASSERT_STR_EQ(run[0].trace, "FCZSNBDAPR");
        }
    }
    PASS();
}

static int import_trace_step(void *data, cbm_artifact_import_step_t step) {
    export_trace_t *run = data;
    size_t len = strlen(run->trace);
    if (len + 1 < sizeof(run->trace)) {
        run->trace[len] = "DLSVCIXTAPR"[step];
    }
    return run->fault == (int)step ? -7 : 0;
}

TEST(artifact_import_order_matches_c) {
    for (int fault = -1; fault <= CBM_IMPORT_STEP_RELEASE; fault++) {
        export_trace_t run[2] = {{.fault = fault}, {.fault = fault}};
        int rc = cbm_rust_artifact_import(&run[0], import_trace_step);
        ASSERT_EQ(rc, cbm_artifact_test_import_c(&run[1], import_trace_step));
        ASSERT_STR_EQ(run[0].trace, run[1].trace);
        if (fault == -1) {
            ASSERT_EQ(rc, 0);
            ASSERT_STR_EQ(run[0].trace, "DLSVCITAPR");
        }
    }
    PASS();
}

/* The new index is in place when its description cannot be written. The old
 * description does not fit it, so the export takes the index back. */
TEST(artifact_export_without_description_leaves_no_index) {
    setup_artifact_test();
    create_test_db(g_db);
    char meta[1024];
    char zst[1024];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", g_repo);
    snprintf(zst, sizeof(zst), "%s/.codebase-memory/graph.db.zst", g_repo);
    cbm_mkdir_p(meta, 0755);
    ASSERT_NEQ(cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST), 0);
    ASSERT_NOT_NULL(strstr(cbm_artifact_export_last_error(), "write_metadata"));
    struct stat st;
    ASSERT_NEQ(stat(zst, &st), 0);
    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_metadata_matches_c) {
    static const char *const projects[] = {"shop", "caf\xc3\xa9 \"x\"\\/y\n\t\x01", "", "bad\xff"};
    int refused = 0;
    for (size_t p = 0; p < sizeof(projects) / sizeof(projects[0]); p++) {
        for (int trusted = 0; trusted < 2; trusted++) {
            const cbm_artifact_metadata_write_t meta = {
                .schema_version = CBM_ARTIFACT_SCHEMA_VERSION,
                .commit = p == 0 ? "" : "0123456789012345678901234567890123456789",
                .indexed_at = "2026-01-02T03:04:05Z",
                .project = projects[p],
                .nodes = 12,
                .edges = -1,
                .original_size = UINT64_MAX,
                .compressed_size = 0,
                .compression_level = 9,
                .reconcile_trusted = trusted,
            };
            char *rust = cbm_rust_artifact_metadata_write(&meta);
            char *c = cbm_artifact_test_metadata_write_c(&meta);
            ASSERT_EQ(rust == NULL, c == NULL);
            if (rust && c) {
                ASSERT_STR_EQ(rust, c);
            }
            refused += rust == NULL;
            free(rust);
            free(c);
        }
    }
    ASSERT_EQ(refused, 2);

    static const char *const stored[] = {
        ("{\"schema_version\":2,\"original_size\":1000,\"commit\":\"ab\","
         "\"reconcile_basis\":\"git-clean-head\"}"),
        "{\"schema_version\":2.0,\"original_size\":1e3,\"commit\":\"\"}",
        "{\"schema_version\":-3,\"original_size\":18446744073709551615}",
        "{\"schema_version\":4294967298,\"original_size\":18446744073709551616}",
        "{\"schema_version\":\"2\",\"original_size\":null,\"commit\":7,\"reconcile_basis\":true}",
        "{\"reconcile_basis\":\"git-clean-head \",\"commit\":\"a\\u0000b\"}",
        "{}",
        "[2]",
        "2",
        " ",
        "{\"schema_version\":2",
        "{\"schema_version\":2}x",
        "{\"commit\":\"\xff\"}",
    };
    int parsed = 0;
    for (size_t i = 0; i < sizeof(stored) / sizeof(stored[0]); i++) {
        cbm_artifact_metadata_t out[2] = {{0}, {0}};
        char *commit[2] = {NULL, NULL};
        size_t len = strlen(stored[i]);
        bool ok = cbm_rust_artifact_metadata_read(stored[i], len, &out[0], &commit[0]);
        ASSERT_EQ(ok, cbm_artifact_test_metadata_read_c(stored[i], len, &out[1], &commit[1]));
        ASSERT_EQ(out[0].schema_version, out[1].schema_version);
        ASSERT_TRUE(out[0].original_size == out[1].original_size);
        ASSERT_EQ(out[0].reconcile_trusted, out[1].reconcile_trusted);
        ASSERT_STR_EQ(commit[0] ? commit[0] : "(none)", commit[1] ? commit[1] : "(none)");
        parsed += ok;
        free(commit[0]);
        free(commit[1]);
    }
    ASSERT_EQ(parsed, 9);
    PASS();
}

/* One text for the schema, the records and the row counts of a copy. */
static char *snapshot_text(const char *path) {
    static const char sql[] =
        "SELECT (SELECT group_concat(type||' '||name, char(10)) FROM"
        " (SELECT type, name FROM sqlite_master ORDER BY type, name))||char(10)||"
        "(SELECT count(*) FROM nodes)||'|'||(SELECT count(*) FROM edges)||char(10)||"
        "COALESCE((SELECT group_concat(project||'|'||summary||'|'||source_hash||'|'||created_at"
        "||'|'||updated_at) FROM project_summaries), 'no record')";
    sqlite3 *db = NULL;
    sqlite3_stmt *stmt = NULL;
    char *text = NULL;
    if (sqlite3_open_v2(path, &db, SQLITE_OPEN_READONLY, NULL) == SQLITE_OK &&
        sqlite3_prepare_v2(db, sql, -1, &stmt, NULL) == SQLITE_OK &&
        sqlite3_step(stmt) == SQLITE_ROW && sqlite3_column_text(stmt, 0)) {
        text = strdup((const char *)sqlite3_column_text(stmt, 0));
    }
    sqlite3_finalize(stmt);
    sqlite3_close(db);
    return text;
}

TEST(artifact_snapshot_matches_c) {
    setup_artifact_test();
    create_test_db(g_db);
    sqlite3 *db = NULL;
    ASSERT_EQ(sqlite3_open(g_db, &db), SQLITE_OK);
    ASSERT_EQ(sqlite3_exec(db,
                           "CREATE TABLE IF NOT EXISTS project_summaries (project TEXT PRIMARY KEY,"
                           " summary TEXT NOT NULL, source_hash TEXT NOT NULL,"
                           " created_at TEXT NOT NULL, updated_at TEXT NOT NULL);"
                           "INSERT INTO project_summaries VALUES ('gone','deleted','','1','2');",
                           NULL, NULL, NULL),
              SQLITE_OK);
    sqlite3_close(db);
    static const cbm_adr_t record = {"shop", "caf\xc3\xa9 'x'\n", "2026-01-01", NULL};
    static const cbm_adr_t empty = {"shop", NULL, NULL, NULL};
    const cbm_adr_t *const adrs[] = {NULL, &record, &empty};
    for (size_t a = 0; a < sizeof(adrs) / sizeof(adrs[0]); a++) {
        for (int strip = 0; strip < 2; strip++) {
            char *text[2];
            for (int side = 0; side < 2; side++) {
                char copy[1024];
                char *error = NULL;
                snprintf(copy, sizeof(copy), "%s/copy-%zu-%d-%d.db", g_tmpdir, a, strip, side);
                int rc = side == 0 ? cbm_rust_artifact_snapshot(g_db, copy, strip, adrs[a], &error)
                                   : cbm_artifact_test_snapshot_c(g_db, copy, strip, adrs[a]);
                free(error);
                ASSERT_EQ(rc, 0);
                text[side] = snapshot_text(copy);
                ASSERT_NOT_NULL(text[side]);
            }
            ASSERT_STR_EQ(text[0], text[1]);
            ASSERT_NULL(strstr(text[0], "deleted"));
            ASSERT_EQ(strstr(text[0], "caf\xc3\xa9 'x'") != NULL, a == 1);
            ASSERT_EQ(strstr(text[0], "idx_nodes_label") != NULL, !strip);
            free(text[0]);
            free(text[1]);
        }
    }

    char missing[1024];
    char taken[1024];
    snprintf(missing, sizeof(missing), "%s/missing.db", g_tmpdir);
    snprintf(taken, sizeof(taken), "%s/copy-0-0-0.db", g_tmpdir);
    char *error = NULL;
    ASSERT_EQ(cbm_rust_artifact_snapshot(missing, "unused", false, NULL, &error), 1);
    ASSERT_NOT_NULL(error);
    free(error);
    error = NULL;
    ASSERT_EQ(cbm_artifact_test_snapshot_c(missing, "unused", false, NULL), 1);
    ASSERT_EQ(cbm_rust_artifact_snapshot(g_db, taken, false, NULL, &error), 2);
    ASSERT_NOT_NULL(error);
    free(error);
    ASSERT_EQ(cbm_artifact_test_snapshot_c(g_db, taken, false, NULL), 2);
    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_schema_version_mismatch) {
    setup_artifact_test();
    create_test_db(g_db);
    cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST);

    /* Overwrite artifact.json with incompatible schema version */
    char meta[1024];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", g_repo);
    FILE *fp = fopen(meta, "w");
    ASSERT_NOT_NULL(fp);
    fprintf(fp, "{\"schema_version\": 999, \"original_size\": 1000}");
    fclose(fp);

    /* exists should return false for incompatible version */
    ASSERT_FALSE(cbm_artifact_exists(g_repo));

    /* Import should fail */
    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", g_tmpdir);
    int rc = cbm_artifact_import(g_repo, import_db, NULL);
    ASSERT_NEQ(rc, 0);

    cleanup_dir(g_tmpdir);
    PASS();
}

/* Leaves no zero bytes where the locals of the next call go. */
static __attribute__((noinline)) void fill_stack(void) {
    volatile unsigned char used[CBM_SZ_64K];
    for (size_t i = 0; i < sizeof(used); i++) {
        used[i] = 0xA5;
    }
}

/* Both cases end before the database is opened, so nothing was read that could be freed. */
TEST(artifact_describes_nothing_without_a_readable_description) {
    setup_artifact_test();
    create_test_db(g_db);
    fill_stack();
    ASSERT_FALSE(cbm_artifact_describes(g_db, g_repo, "test-proj"));

    ASSERT_EQ(cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST), 0);
    char meta[1024];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", g_repo);
    ASSERT_EQ(th_write_file(meta, "{\"schema_version\": 999, \"original_size\": 1000}"), 0);
    fill_stack();
    ASSERT_FALSE(cbm_artifact_describes(g_db, g_repo, "test-proj"));

    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_import_missing) {
    setup_artifact_test();

    /* Import from repo without artifact should fail gracefully */
    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", g_tmpdir);
    int rc = cbm_artifact_import(g_repo, import_db, NULL);
    ASSERT_NEQ(rc, 0);

    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_gitattributes_created) {
    setup_artifact_test();
    create_test_db(g_db);

    cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST);

    char ga[1024];
    snprintf(ga, sizeof(ga), "%s/.codebase-memory/.gitattributes", g_repo);
    struct stat st;
    ASSERT_EQ(stat(ga, &st), 0);

    /* Attribute ORDER is load-bearing: gitattributes apply left to right and
     * the `binary` macro expands to `-diff -merge -text`, so a trailing
     * `binary` unsets a preceding `merge=ours` (git check-attr merge reports
     * "unset" and concurrent artifact refreshes produce binary conflicts
     * instead of auto-resolving). The driver must come after the macro. */
    FILE *gaf = fopen(ga, "r");
    ASSERT_NOT_NULL(gaf);
    char content[512] = {0};
    size_t rd = fread(content, 1, sizeof(content) - 1, gaf);
    (void)fclose(gaf);
    ASSERT_TRUE(rd > 0);
    ASSERT_NOT_NULL(strstr(content, CBM_ARTIFACT_FILENAME " binary merge=ours"));
    ASSERT_TRUE(strstr(content, "merge=ours binary") == NULL);

    cleanup_dir(g_tmpdir);
    PASS();
}

/* Read a small file through the UTF-8 path layer (wide on Windows), so a
 * non-ASCII path is never misread by the test's own ANSI CRT call. Returns the
 * byte count, or 0 when the file cannot be opened or is empty. */
static size_t read_small_file_utf8(const char *path, char *buf, size_t cap) {
    buf[0] = '\0';
    FILE *fp = cbm_fopen(path, "rb");
    if (!fp) {
        return 0;
    }
    size_t rd = fread(buf, 1, cap - 1, fp);
    (void)fclose(fp);
    buf[rd] = '\0';
    return rd;
}

/* #1171: a repository (and a cache directory) under a non-ASCII path must
 * export, report the artifact present, and import — also onto an existing
 * cache db. On Windows the atomic writer used the ANSI CRT fopen + MoveFileExA
 * and the existence check the ANSI stat, so CJK characters outside the active
 * code page made every step fail. The same export also writes the
 * .gitattributes merge=ours protection, which ensure_gitattributes created
 * with the ANSI CRT open(): on Windows it was silently missing. The bytes are
 * escaped UTF-8 for a CJK repo directory name and a CJK cache directory name
 * (kept ASCII in source). */
#define ART_CJK_REPO "\xe6\x8c\x81\xe4\xb9\x85\xe5\x8c\x96\xe5\xa4\x8d\xe7\x8e\xb0"
#define ART_CJK_CACHE "\xe5\xaf\xbc\xe5\x85\xa5"
TEST(artifact_roundtrip_non_ascii_paths) {
    setup_artifact_test();
    create_test_db(g_db);

    char repo[1024];
    snprintf(repo, sizeof(repo), "%s/cbm-" ART_CJK_REPO, g_tmpdir);
    ASSERT_TRUE(cbm_mkdir_p(repo, 0755));

    ASSERT_EQ(cbm_artifact_export(g_db, repo, "test-proj", CBM_ARTIFACT_FAST), 0);
    char zst[1024];
    snprintf(zst, sizeof(zst), "%s/.codebase-memory/graph.db.zst", repo);
    ASSERT_TRUE(cbm_file_exists(zst));
    ASSERT_TRUE(cbm_artifact_exists(repo));

    char ga[1024];
    snprintf(ga, sizeof(ga), "%s/.codebase-memory/.gitattributes", repo);
    char ga_content[512];
    ASSERT_TRUE(read_small_file_utf8(ga, ga_content, sizeof(ga_content)) > 0);
    ASSERT_NOT_NULL(strstr(ga_content, CBM_ARTIFACT_FILENAME " binary merge=ours"));

    /* Create-only-if-absent: a re-export never rewrites an existing
     * .gitattributes the user may have edited. */
    static const char user_ga[] = "# user-owned\n";
    FILE *uga = cbm_fopen(ga, "wb");
    ASSERT_NOT_NULL(uga);
    ASSERT_TRUE(fputs(user_ga, uga) >= 0);
    ASSERT_EQ(fclose(uga), 0);
    ASSERT_EQ(cbm_artifact_export(g_db, repo, "test-proj", CBM_ARTIFACT_FAST), 0);
    ASSERT_EQ(read_small_file_utf8(ga, ga_content, sizeof(ga_content)), strlen(user_ga));
    ASSERT_STR_EQ(ga_content, user_ga);

    char cache_dir[1024];
    snprintf(cache_dir, sizeof(cache_dir), "%s/" ART_CJK_CACHE, g_tmpdir);
    ASSERT_TRUE(cbm_mkdir_p(cache_dir, 0755));
    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported.db", cache_dir);
    ASSERT_EQ(cbm_artifact_import(repo, import_db, NULL), 0);
    /* Re-import replaces the existing cache db (the second-session path). */
    ASSERT_EQ(cbm_artifact_import(repo, import_db, NULL), 0);

    cbm_store_t *s = cbm_store_open_path(import_db);
    ASSERT_NOT_NULL(s);
    ASSERT_EQ(cbm_store_count_nodes(s, "test-proj"), 2);
    ASSERT_EQ(cbm_store_count_edges(s, "test-proj"), 1);
    cbm_store_close(s);

    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_export_rename_failure_logs_specific_error) {
    setup_artifact_test();
    create_test_db(g_db);

    char art_dir[1024];
    snprintf(art_dir, sizeof(art_dir), "%s/.codebase-memory", g_repo);
    cbm_mkdir_p(art_dir, 0755);

    char zst[1024];
    snprintf(zst, sizeof(zst), "%s/graph.db.zst", art_dir);
    cbm_mkdir_p(zst, 0755);

    capture_logs_start();
    int rc = cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST);
    const char *logs = capture_logs_end();

    ASSERT_NEQ(rc, 0);
    ASSERT_FALSE(cbm_artifact_exists(g_repo));
    ASSERT_NOT_NULL(cbm_artifact_export_last_error());
    ASSERT(strstr(cbm_artifact_export_last_error(), "write_artifact") != NULL);
    ASSERT(strstr(cbm_artifact_export_last_error(), "rename_temp") != NULL);
    ASSERT(strstr(logs, "msg=artifact.export") != NULL);
    ASSERT(strstr(logs, "stage=write_artifact") != NULL);
    ASSERT(strstr(logs, "err=rename_temp") != NULL);

    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(pipeline_persistence_export_failure_returns_error) {
    setup_artifact_test();

    char src[1024];
    snprintf(src, sizeof(src), "%s/main.c", g_repo);
    write_text_file(src, "int main(void) { return 0; }\n");

    char art_dir[1024];
    snprintf(art_dir, sizeof(art_dir), "%s/.codebase-memory", g_repo);
    cbm_mkdir_p(art_dir, 0755);

    char zst[1024];
    snprintf(zst, sizeof(zst), "%s/graph.db.zst", art_dir);
    cbm_mkdir_p(zst, 0755);

    cbm_pipeline_t *p = cbm_pipeline_new(g_repo, g_db, CBM_MODE_FAST);
    ASSERT_NOT_NULL(p);
    cbm_pipeline_set_persistence(p, true);

    capture_logs_start();
    int rc = cbm_pipeline_run(p);
    const char *logs = capture_logs_end();
    cbm_pipeline_free(p);

    ASSERT_NEQ(rc, 0);
    ASSERT_FALSE(cbm_artifact_exists(g_repo));
    ASSERT(strstr(logs, "msg=pipeline.err") != NULL);
    ASSERT(strstr(logs, "phase=artifact_export") != NULL);

    cleanup_dir(g_tmpdir);
    PASS();
}

/* A checkout can ship `.codebase-memory` as a symlink. Git creates it owned by
 * whoever cloned, so it is user-owned without being user-intended, and the
 * export uses the plain walk that does not follow user-owned links: nothing
 * may land behind the link, and the failure names the stage. With the link
 * gone the same export succeeds, so the refusal was the link and nothing
 * else. */
TEST(artifact_export_refuses_symlinked_artifact_dir) {
#ifdef _WIN32
    SKIP_PLATFORM("POSIX symlink contract");
#else
    setup_artifact_test();
    create_test_db(g_db);

    char outside[1024];
    char artifact_link[1024];
    snprintf(outside, sizeof(outside), "%s/outside", g_tmpdir);
    snprintf(artifact_link, sizeof(artifact_link), "%s/%s", g_repo, CBM_ARTIFACT_DIR);
    ASSERT_TRUE(cbm_mkdir_p(outside, 0755));
    ASSERT_EQ(symlink(outside, artifact_link), 0);
    /* Git creates the link owned by whoever cloned. A root run must model
     * that account as non-root: root-owned links are trusted infrastructure
     * for every walk, which is the pre-existing contract. */
    if (geteuid() == 0) {
        enum { CLONING_UID = 65533 };
        ASSERT_EQ(lchown(artifact_link, CLONING_UID, CLONING_UID), 0);
    }

    int rc = cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST);
    ASSERT_NEQ(rc, 0);
    const char *err = cbm_artifact_export_last_error();
    ASSERT_NOT_NULL(err);
    ASSERT_NOT_NULL(strstr(err, "prepare_artifact_dir"));

    /* Nothing landed behind the link: not the artifact, not its metadata,
     * not the .gitattributes the export writes first, nothing at all. */
    char leaked[1024];
    snprintf(leaked, sizeof(leaked), "%s/%s", outside, CBM_ARTIFACT_FILENAME);
    ASSERT_FALSE(cbm_file_exists(leaked));
    snprintf(leaked, sizeof(leaked), "%s/%s", outside, CBM_ARTIFACT_META);
    ASSERT_FALSE(cbm_file_exists(leaked));
    snprintf(leaked, sizeof(leaked), "%s/.gitattributes", outside);
    ASSERT_FALSE(cbm_file_exists(leaked));
    cbm_dir_t *listing = cbm_opendir(outside);
    ASSERT_NOT_NULL(listing);
    int entries = 0;
    for (cbm_dirent_t *entry = cbm_readdir(listing); entry; entry = cbm_readdir(listing)) {
        if (strcmp(entry->name, ".") != 0 && strcmp(entry->name, "..") != 0) {
            entries++;
        }
    }
    cbm_closedir(listing);
    ASSERT_EQ(entries, 0);

    ASSERT_EQ(cbm_unlink(artifact_link), 0);
    ASSERT_EQ(cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST), 0);

    cleanup_dir(g_tmpdir);
    PASS();
#endif
}

TEST(artifact_null_safety) {
    ASSERT_NEQ(cbm_artifact_export(NULL, "/tmp", "p", 0), 0);
    ASSERT_NEQ(cbm_artifact_export("/tmp/x.db", NULL, "p", 0), 0);
    ASSERT_NEQ(cbm_artifact_import(NULL, "/tmp/x.db", NULL), 0);
    ASSERT_NEQ(cbm_artifact_import("/tmp", NULL, NULL), 0);
    ASSERT_FALSE(cbm_artifact_exists(NULL));
    ASSERT_NULL(cbm_artifact_commit(NULL));
    ASSERT_EQ(cbm_artifact_reconcile_hashes(NULL, "/tmp/x.db", "p"), -1);
    ASSERT_EQ(cbm_artifact_reconcile_hashes("/tmp", NULL, "p"), -1);
    ASSERT_EQ(cbm_artifact_reconcile_hashes("/tmp", "/tmp/x.db", NULL), -1);
    PASS();
}

/* ── git shell-out path safety ────────────────────────────────────────────────
 *
 * artifact.c shells out to git via cbm_popen with the repo path interpolated into
 * the command. It previously used single quotes (`git -C '%s'`) with NO validation
 * — but cmd.exe does not honor single quotes, so on Windows a repo path with a space
 * broke argument grouping, and an embedded quote/metacharacter could break out of the
 * intended argument entirely. The hardening validates the path and switches to double
 * quotes; cbm_artifact_repo_path_is_shell_safe() is the guard. Rejecting quotes and
 * shell/cmd.exe metacharacters is the contract; spaces must stay allowed (double
 * quotes handle them) — that is the concrete regression the single-quote form caused. */
TEST(artifact_repo_path_shell_safe_accepts_plain_and_spaced) {
    ASSERT_TRUE(cbm_artifact_repo_path_is_shell_safe("/home/user/repo"));
    ASSERT_TRUE(cbm_artifact_repo_path_is_shell_safe("C:/Users/me/repo"));
    ASSERT_TRUE(cbm_artifact_repo_path_is_shell_safe("/home/user/my repo")); /* space OK */
    PASS();
}

TEST(artifact_repo_path_shell_safe_rejects_injection) {
    ASSERT_FALSE(cbm_artifact_repo_path_is_shell_safe(NULL));
    ASSERT_FALSE(cbm_artifact_repo_path_is_shell_safe("it's"));        /* single quote */
    ASSERT_FALSE(cbm_artifact_repo_path_is_shell_safe("a\"b"));        /* double quote */
    ASSERT_FALSE(cbm_artifact_repo_path_is_shell_safe("x; rm -rf /")); /* command sep */
    ASSERT_FALSE(cbm_artifact_repo_path_is_shell_safe("$(whoami)"));   /* substitution */
    ASSERT_FALSE(cbm_artifact_repo_path_is_shell_safe("a`id`b"));      /* backtick */
    ASSERT_FALSE(cbm_artifact_repo_path_is_shell_safe("a|b"));         /* pipe */
    PASS();
}

TEST(artifact_repo_path_shell_safe_rejects_cmd_metachars_on_windows) {
#ifdef _WIN32
    /* cmd.exe expands %VAR%, delayed !VAR!, and escapes with ^ even inside double
     * quotes — git_context.c rejects these on Windows and this must match. */
    ASSERT_FALSE(cbm_artifact_repo_path_is_shell_safe("C:/a%USERPROFILE%b"));
    ASSERT_FALSE(cbm_artifact_repo_path_is_shell_safe("C:/a!b"));
    ASSERT_FALSE(cbm_artifact_repo_path_is_shell_safe("C:/a^b"));
#else
    /* POSIX shells treat % ! ^ literally inside double quotes — allowed. */
    ASSERT_TRUE(cbm_artifact_repo_path_is_shell_safe("/a%b"));
    ASSERT_TRUE(cbm_artifact_repo_path_is_shell_safe("/a^b"));
#endif
    PASS();
}

/* #895: the FAST export path (watcher/incremental auto-update) read the
 * raw main-file bytes of a live WAL-mode store — committed rows still in
 * the -wal were missing and mid-checkpoint reads produced torn snapshots
 * that imported as page-corrupted caches. Export must snapshot
 * consistently (VACUUM INTO) on BOTH quality levels. */
TEST(artifact_fast_export_snapshots_live_wal_store) {
    setup_artifact_test();
    enum { WAL_NODES = 60 };

    /* Live store: rows committed but NOT checkpointed into the main file —
     * exactly the state the watcher export runs against. */
    cbm_store_t *s = cbm_store_open_path(g_db);
    ASSERT_NOT_NULL(s);
    cbm_store_upsert_project(s, "test-proj", "/tmp/test");
    for (int i = 0; i < WAL_NODES; i++) {
        char name[64];
        char qn[128];
        snprintf(name, sizeof(name), "walnode_%03d", i);
        snprintf(qn, sizeof(qn), "test-proj.mod.%s", name);
        cbm_node_t n = {.project = "test-proj",
                        .label = "Function",
                        .name = name,
                        .qualified_name = qn,
                        .file_path = "mod.py",
                        .start_line = i + 1,
                        .end_line = i + 2};
        ASSERT_TRUE(cbm_store_upsert_node(s, &n) > 0);
    }

    /* Export WHILE the writer connection is still open. */
    ASSERT_EQ(cbm_artifact_export(g_db, g_repo, "test-proj", CBM_ARTIFACT_FAST), 0);
    cbm_store_close(s);

    char import_db[1024];
    snprintf(import_db, sizeof(import_db), "%s/imported_wal.db", g_tmpdir);
    ASSERT_EQ(cbm_artifact_import(g_repo, import_db, NULL), 0);

    cbm_store_t *imp = cbm_store_open_path(import_db);
    ASSERT_NOT_NULL(imp);
    /* Torn snapshot = the WAL-resident rows are missing. */
    ASSERT_EQ(cbm_store_count_nodes(imp, "test-proj"), WAL_NODES);
    cbm_store_close(imp);
    PASS();
}

/* #895 (import half): page-level corruption must be refused at import.
 * The shallow integrity check only sanity-checks the projects table; the
 * deep variant runs PRAGMA quick_check and catches corrupt pages. */
TEST(store_deep_integrity_detects_page_corruption) {
    setup_artifact_test();
    enum { DEEP_NODES = 800, PAGE = 4096, ZERO_PAGES = 10 };
    char db2[1024];
    snprintf(db2, sizeof(db2), "%s/deep.db", g_tmpdir);
    cbm_store_t *s = cbm_store_open_path(db2);
    ASSERT_NOT_NULL(s);
    cbm_store_upsert_project(s, "deep", "/tmp/deep");
    for (int i = 0; i < DEEP_NODES; i++) {
        char name[64];
        char qn[192];
        snprintf(name, sizeof(name), "deep_probe_%04d", i);
        snprintf(qn, sizeof(qn), "deep.rather.long.module.path.for.page.fill.%s_pad_pad_pad",
                 name);
        cbm_node_t n = {.project = "deep",
                        .label = "Function",
                        .name = name,
                        .qualified_name = qn,
                        .file_path = "deep.py",
                        .start_line = i + 1,
                        .end_line = i + 2};
        ASSERT_TRUE(cbm_store_upsert_node(s, &n) > 0);
    }
    cbm_store_close(s);

    /* Healthy file passes the deep check. */
    cbm_store_t *ok = cbm_store_open_path(db2);
    ASSERT_NOT_NULL(ok);
    ASSERT_TRUE(cbm_store_check_integrity_deep(ok));
    cbm_store_close(ok);

    /* Zero a mid-file band and the deep check must refuse. */
    FILE *f = fopen(db2, "rb+");
    ASSERT_NOT_NULL(f);
    (void)fseek(f, 0, SEEK_END);
    long pages = ftell(f) / PAGE;
    ASSERT_TRUE(pages > ZERO_PAGES + 6);
    char zero[PAGE];
    memset(zero, 0, sizeof(zero));
    (void)fseek(f, (pages / 2) * (long)PAGE, SEEK_SET);
    for (int i = 0; i < ZERO_PAGES; i++) {
        ASSERT_EQ(fwrite(zero, 1, PAGE, f), (size_t)PAGE);
    }
    (void)fclose(f);

    cbm_store_t *bad = cbm_store_open_path(db2);
    ASSERT_NOT_NULL(bad);
    ASSERT_FALSE(cbm_store_check_integrity_deep(bad));
    cbm_store_close(bad);
    PASS();
}


/* ── Bootstrap reconciliation ─────────────────────────────────────────────────
 *
 * Ported from the contributor's stack (#868). Every git command below uses
 * DOUBLE quotes, matching the production rule stated in artifact.c: cmd.exe
 * does not honor single quotes, so `git -C '%s'` breaks on Windows. The same
 * rule that fixes production applies to this harness. */

/* printf-formatted system() wrapper; returns the exit status. */
static int runf(const char *fmt, ...) {
    char cmd[4096];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(cmd, sizeof(cmd), fmt, ap);
    va_end(ap);
    if (n < 0 || (size_t)n >= sizeof(cmd)) {
        return -1;
    }
    return system(cmd);
}

static void git_init(const char *repo) {
    runf("git -C \"%s\" init -q", repo);
    runf("git -C \"%s\" config user.email t@t.com", repo);
    runf("git -C \"%s\" config user.name t", repo);
    runf("git -C \"%s\" config commit.gpgsign false", repo);
}

/* Portable local mtime_ns for assertions (mirrors artifact.c's art_stat_mtime_ns
 * and pipeline_incremental.c's stat_mtime_ns — all three must agree or a
 * restamped row would never match the incremental classifier). */
static int64_t t_mtime_ns(const char *path) {
    struct stat st;
    if (stat(path, &st) != 0) {
        return -1;
    }
#ifdef __APPLE__
    return (int64_t)st.st_mtimespec.tv_sec * 1000000000LL + (int64_t)st.st_mtimespec.tv_nsec;
#elif defined(_WIN32)
    return (int64_t)st.st_mtime * 1000000000LL;
#else
    return (int64_t)st.st_mtim.tv_sec * 1000000000LL + (int64_t)st.st_mtim.tv_nsec;
#endif
}

/* True iff <repo>/.codebase-memory/artifact.json contains substr. */
static bool meta_contains(const char *repo, const char *substr) {
    char path[1024];
    snprintf(path, sizeof(path), "%s/.codebase-memory/artifact.json", repo);
    FILE *fp = fopen(path, "r");
    if (!fp) {
        return false;
    }
    char buf[4096];
    size_t n = fread(buf, 1, sizeof(buf) - 1, fp);
    fclose(fp);
    buf[n] = '\0';
    return strstr(buf, substr) != NULL;
}

static int64_t row_mtime(cbm_file_hash_t *rows, int n, const char *rel) {
    for (int i = 0; i < n; i++) {
        if (strcmp(rows[i].rel_path, rel) == 0) {
            return rows[i].mtime_ns;
        }
    }
    return -1;
}

/* Overwrite one file_hashes row's mtime with a caller-chosen sentinel.
 * Tests assert against this sentinel rather than against "a different
 * wall-clock time": on Windows mtime_ns has ONE-SECOND resolution, so two
 * writes in the same second are indistinguishable and an inequality
 * assertion would be a coin flip (O9 — a verdict must not depend on
 * filesystem timestamp granularity). */
static bool stamp_row_mtime(const char *db, const char *proj, const char *rel, int64_t sentinel,
                            const char *sha) {
    cbm_store_t *s = cbm_store_open_path(db);
    if (!s) {
        return false;
    }
    int rc = cbm_store_upsert_file_hash(s, proj, rel, sha ? sha : "", sentinel, 1);
    cbm_store_close(s);
    return rc == CBM_STORE_OK;
}

/* Why the last build_trusted_artifact_repo() call returned NULL. Read by the
 * BUILD_TRUSTED_REPO_OR_FAIL() call sites.
 *
 * A setup helper whose only failure signal is "NULL" is untestable on a
 * platform nobody can attach to: six distinct exits (git commit, pipeline
 * construction, pipeline run, marker absence, artifact commit, project-name
 * derivation) all reported the same thing, and CI could not tell a failed
 * `git commit` from a missing reconcile_basis marker. Every exit now names
 * itself and carries the number that decided it. */
static char g_build_repo_err[4096];

static void build_repo_errf(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(g_build_repo_err, sizeof(g_build_repo_err), fmt, ap);
    va_end(ap);
}

/* Report which of export's four clean-basis preconditions denied the marker.
 * Read straight from export's recorded blocker rather than recomputed: export's
 * own ensure_gitattributes leaves an untracked .gitattributes behind, so any
 * later evaluation answers tree_not_clean whatever the real cause was. Must run
 * on the thread that ran the pipeline (cbm_pipeline_run exports inline). */
static void describe_missing_marker(const char *repo) {
    const char *blocker = cbm_artifact_reconcile_basis_last_blocker();
    char meta[1152];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", repo);
    struct stat st;
    build_repo_errf(
        "step=reconcile_basis: marker absent from %s (artifact.json %s); export blocked by: %s",
        meta, stat(meta, &st) == 0 ? "present" : "MISSING",
        blocker ? blocker
                : "<nothing — export believed it wrote the marker, so the file read here is not "
                  "the file export wrote>");
}

/* Build a git repo at g_repo with 5 .rs files, full-index + export (clean tree
 * -> reconcile_basis marker set), and commit .codebase-memory so a clone receives
 * the artifact. Returns the derived project name (caller frees) or NULL, with
 * g_build_repo_err naming the failing step. */
static char *build_trusted_artifact_repo(void) {
    g_build_repo_err[0] = '\0';
    git_init(g_repo);
    const char *names[] = {"a.rs", "b.rs", "c.rs", "d.rs", "e.rs"};
    for (int i = 0; i < 5; i++) {
        char p[1024];
        snprintf(p, sizeof(p), "%s/%s", g_repo, names[i]);
        char body[128];
        snprintf(body, sizeof(body), "pub fn f%d() {}\n", i);
        write_text_file(p, body);
    }
    int git_rc = runf("git -C \"%s\" add -A && git -C \"%s\" commit -qm init", g_repo, g_repo);
    if (git_rc != 0) {
        build_repo_errf("step=commit_sources: `git add -A && git commit -qm init` in %s "
                        "exited status=%d",
                        g_repo, git_rc);
        return NULL;
    }
    cbm_pipeline_t *p = cbm_pipeline_new(g_repo, g_db, CBM_MODE_FAST);
    if (!p) {
        build_repo_errf("step=pipeline_new: cbm_pipeline_new(repo=%s, db=%s) returned NULL", g_repo,
                        g_db);
        return NULL;
    }
    cbm_pipeline_set_persistence(p, true);
    int rc = cbm_pipeline_run(p);
    cbm_pipeline_free(p);
    if (rc != 0) {
        build_repo_errf("step=pipeline_run: cbm_pipeline_run(repo=%s) rc=%d", g_repo, rc);
        return NULL;
    }
    char *project = cbm_project_name_from_path(g_repo);
    if (!project) {
        build_repo_errf("step=project_name: cbm_project_name_from_path(%s) returned NULL", g_repo);
        return NULL;
    }
    /* Clean source tree at export -> marker must be present. */
    if (!meta_contains(g_repo, "\"reconcile_basis\"")) {
        describe_missing_marker(g_repo);
        free(project);
        return NULL;
    }
    git_rc = runf("git -C \"%s\" add -A && git -C \"%s\" commit -qm artifact", g_repo, g_repo);
    if (git_rc != 0) {
        build_repo_errf("step=commit_artifact: `git add -A && git commit -qm artifact` in %s "
                        "exited status=%d",
                        g_repo, git_rc);
        free(project);
        return NULL;
    }
    return project;
}

/* Call-site form: keeps file:line on the failing TEST while printing the step
 * that actually failed inside the helper. */
#define BUILD_TRUSTED_REPO_OR_FAIL(var)        \
    do {                                       \
        (var) = build_trusted_artifact_repo(); \
        if (!(var)) {                          \
            FAIL(g_build_repo_err);            \
        }                                      \
    } while (0)

/* Clones g_repo (A) into <tmp>/work/repo (B) so both share the basename "repo"
 * and thus the derived project name — required for artifact bootstrap. */
static bool clone_to_b(char *repoB_out, size_t repoB_sz) {
    char work[1024];
    snprintf(work, sizeof(work), "%s/work", g_tmpdir);
    cbm_mkdir_p(work, 0755);
    snprintf(repoB_out, repoB_sz, "%s/repo", work);
    if (runf("git clone -q \"%s\" \"%s\"", g_repo, repoB_out) != 0) {
        return false;
    }
    /* A clone does NOT inherit the source repo's local user config, and CI
     * runners have no global identity -- `git commit` then exits 128. Set it
     * on the clone the same way git_init() does for the source repo. */
    return runf("git -C \"%s\" config user.email t@t.com", repoB_out) == 0 &&
           runf("git -C \"%s\" config user.name t", repoB_out) == 0;
}

TEST(artifact_export_marks_clean_basis) {
    setup_artifact_test();
    git_init(g_repo);
    char src[1024];
    snprintf(src, sizeof(src), "%s/a.rs", g_repo);
    write_text_file(src, "pub fn f0() {}\n");
    ASSERT_EQ(runf("git -C \"%s\" add -A && git -C \"%s\" commit -qm init", g_repo, g_repo), 0);

    char *proj = cbm_project_name_from_path(g_repo);
    ASSERT_NOT_NULL(proj);

    /* Full index + export on a clean source tree -> clean-basis marker set.
     * This assert is the one that failed on Windows CI for the original patch:
     * the single-quoted `:(exclude)` pathspec made tree_clean_for_reconcile
     * always report dirty under cmd.exe, so the marker was never written. It is
     * a PRODUCTION assert, not a harness artifact. */
    cbm_pipeline_t *p = cbm_pipeline_new(g_repo, g_db, CBM_MODE_FAST);
    ASSERT_NOT_NULL(p);
    cbm_pipeline_set_persistence(p, true);
    ASSERT_EQ(cbm_pipeline_run(p), 0);
    cbm_pipeline_free(p);
    if (!meta_contains(g_repo, "\"reconcile_basis\"")) {
        describe_missing_marker(g_repo);
        free(proj);
        FAIL(g_build_repo_err);
    }

    /* Dirty the source tree (uncommitted edit). Re-export must omit the marker:
     * the tree is non-clean outside .codebase-memory (and the a.rs hash row no
     * longer matches disk). */
    write_text_file(src, "pub fn dirty() {}\n");
    ASSERT_EQ(cbm_artifact_export(g_db, g_repo, proj, CBM_ARTIFACT_FAST), 0);
    ASSERT_FALSE(meta_contains(g_repo, "\"reconcile_basis\""));

    free(proj);
    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_reconcile_restamps_unchanged) {
    setup_artifact_test();
    char *proj = NULL;
    BUILD_TRUSTED_REPO_OR_FAIL(proj);

    char repoB[1024];
    ASSERT(clone_to_b(repoB, sizeof(repoB)));

    /* B: modify 2 files + add 1, commit. (Clone gave B fresh mtimes.) */
    char m1[1152], m2[1152], add[1152];
    snprintf(m1, sizeof(m1), "%s/a.rs", repoB);
    snprintf(m2, sizeof(m2), "%s/b.rs", repoB);
    snprintf(add, sizeof(add), "%s/added.rs", repoB);
    write_text_file(m1, "pub fn f0() { /* changed */ }\n");
    write_text_file(m2, "pub fn f1() { /* changed */ }\n");
    write_text_file(add, "pub fn new_fn() {}\n");
    ASSERT_EQ(runf("git -C \"%s\" add -A && git -C \"%s\" commit -qm edits", repoB, repoB), 0);

    /* Import A's artifact into a fresh cache DB for B. */
    char dbB[1152];
    snprintf(dbB, sizeof(dbB), "%s/b.db", g_tmpdir);
    ASSERT_EQ(cbm_artifact_import(repoB, dbB, NULL), 0);

    /* Pin a.rs's row to a sentinel so "changed rows stay foreign" is a
     * deterministic assertion instead of an mtime-granularity race. */
    const int64_t foreign_mtime = 12345;
    ASSERT(stamp_row_mtime(dbB, proj, "a.rs", foreign_mtime, ""));

    /* Reconcile: 5 rows; a.rs+b.rs changed (left foreign), 3 unchanged restamped. */
    int restamped = cbm_artifact_reconcile_hashes(repoB, dbB, proj);
    ASSERT_EQ(restamped, 3);

    /* Unchanged row (c.rs) now carries B's local mtime; the changed row (a.rs)
     * still carries its foreign stamp — untouched. */
    cbm_store_t *s = cbm_store_open_path(dbB);
    ASSERT_NOT_NULL(s);
    cbm_file_hash_t *rows = NULL;
    int n = 0;
    ASSERT_EQ(cbm_store_get_file_hashes(s, proj, &rows, &n), 0);
    char c_path[1152];
    snprintf(c_path, sizeof(c_path), "%s/c.rs", repoB);
    ASSERT_EQ(row_mtime(rows, n, "c.rs"), t_mtime_ns(c_path));
    ASSERT_EQ(row_mtime(rows, n, "a.rs"), foreign_mtime);
    cbm_store_free_file_hashes(rows, n);
    cbm_store_close(s);

    free(proj);
    cleanup_dir(g_tmpdir);
    PASS();
}

/* Index a clone from its committed index, as the index tool does. Returns 1 if
 * the description of that index was written again, 0 if not and -1 on an error. */
static int index_imported_clone(const char *repo, const char *db, bool imported, bool persistence) {
    char meta[1152];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", repo);
    /* Blanks that JSON allows and that no export writes. */
    static const char mark[] = "\n\n \n";
    FILE *out = fopen(meta, "ab");
    if (!out) {
        return -1;
    }
    bool marked = fputs(mark, out) >= 0;
    marked = fclose(out) == 0 && marked;
    char *project = cbm_project_name_from_path(repo);
    cbm_pipeline_t *p = cbm_pipeline_new(repo, db, CBM_MODE_FAST);
    int rc = -1;
    if (marked && project && p && cbm_artifact_import(repo, db, project) == 0 &&
        cbm_artifact_reconcile_hashes(repo, db, project) >= 0) {
        if (imported) {
            cbm_artifact_mark_imported(repo, db, project);
        }
        cbm_pipeline_set_persistence(p, persistence);
        if (cbm_pipeline_run(p) == 0) {
            rc = meta_contains(repo, mark) ? 0 : 1;
        }
    }
    cbm_pipeline_free(p);
    free(project);
    return rc;
}

/* The commit of the index itself moves the commit, so each import saw a change
 * and wrote the same index again, into a file that is under version control. */
TEST(artifact_import_leaves_the_files_alone_when_only_the_commit_moved) {
    setup_artifact_test();
    char *project = NULL;
    BUILD_TRUSTED_REPO_OR_FAIL(project);
    free(project);
    char repo[1024];
    ASSERT(clone_to_b(repo, sizeof(repo)));
    static const struct {
        const char *name;
        bool imported, persistence, edit;
        int written;
    } cases[] = {
        {"imported", true, false, false, 0},
        {"imported, export asked for", true, true, false, 1},
        {"index was there before", false, false, false, 1},
        {"imported, a file changed", true, false, true, 1},
    };
    for (size_t i = 0; i < sizeof(cases) / sizeof(cases[0]); i++) {
        ASSERT_EQ(runf("git -C \"%s\" checkout -q -- .", repo), 0);
        if (cases[i].edit) {
            char path[1152];
            snprintf(path, sizeof(path), "%s/a.rs", repo);
            write_text_file(path, "pub fn f0() { /* changed */ }\n");
        }
        char db[1152];
        snprintf(db, sizeof(db), "%s/import%zu.db", g_tmpdir, i);
        int written = index_imported_clone(repo, db, cases[i].imported, cases[i].persistence);
        printf("  %s: written %d\n", cases[i].name, written);
        ASSERT_EQ(written, cases[i].written);
    }
    cleanup_dir(g_tmpdir);
    PASS();
}

/* Whether a further run in the same clone writes the shared files. */
static int index_again(const char *repo, const char *db, bool persistence) {
    char meta[1152];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", repo);
    int64_t before = t_mtime_ns(meta);
    cbm_pipeline_t *p = cbm_pipeline_new(repo, db, CBM_MODE_FAST);
    cbm_pipeline_set_persistence(p, persistence);
    int rc = cbm_pipeline_run(p);
    cbm_pipeline_free(p);
    return rc == 0 ? t_mtime_ns(meta) != before : -1;
}

static bool change_index(const char *db, const char *project, bool record) {
    cbm_store_t *store = cbm_store_open_path(db);
    int rc = !store   ? CBM_STORE_ERR
             : record ? cbm_store_adr_store(store, project, "## PURPOSE\nNew.\n")
                      : cbm_store_meta_put(store, "test_links", "1");
    cbm_store_close(store);
    return rc == CBM_STORE_OK;
}

/* Only the run that imported left the files alone, and the next one wrote them. */
TEST(artifact_stays_as_it_is_while_it_describes_the_index) {
    setup_artifact_test();
    char *first = NULL;
    BUILD_TRUSTED_REPO_OR_FAIL(first);
    free(first);
    char repo[1024], db[1152], note[1200], source[1152];
    ASSERT(clone_to_b(repo, sizeof(repo)));
    snprintf(db, sizeof(db), "%s/later.db", g_tmpdir);
    snprintf(note, sizeof(note), "%s.shared", db);
    snprintf(source, sizeof(source), "%s/a.rs", repo);
    char *project = cbm_project_name_from_path(repo);
    ASSERT_NOT_NULL(project);
    ASSERT_EQ(index_imported_clone(repo, db, true, false), 0);
    ASSERT_EQ(index_again(repo, db, false), 0);
    /* Twice, so the note of a run that skipped the export is used as well. */
    for (int i = 0; i < 2; i++) {
        ASSERT_EQ(runf("git -C \"%s\" commit -q --allow-empty -m later", repo), 0);
        ASSERT_EQ(index_again(repo, db, false), 0);
    }

    static const char *const changes[] = {"decision record",   "links",           "older files",
                                          "older description", "no note",         "broken note",
                                          "source file",       "export asked for"};
    for (int i = 0; i < 8; i++) {
        switch (i) {
        case 0:
        case 1:
            ASSERT(change_index(db, project, i == 0));
            break;
        case 2:
        case 3:
            ASSERT_EQ(runf("git -C \"%s\" checkout -q -- .codebase-memory%s", repo,
                           i == 3 ? "/artifact.json" : ""),
                      0);
            break;
        case 4:
            ASSERT_EQ(remove(note), 0);
            break;
        case 5:
            write_text_file(note, "1 2\n");
            break;
        case 6:
            write_text_file(source, "pub fn f0() { /* changed */ }\n");
            break;
        default:
            break;
        }
        int written = index_again(repo, db, i == 7);
        int then = index_again(repo, db, false);
        printf("  %s: written %d, then %d\n", changes[i], written, then);
        ASSERT_EQ(written, 1);
        ASSERT_EQ(then, 0);
    }

    /* A write during a read stays in the -wal file, and the index file keeps its time. */
    sqlite3 *reader = NULL;
    ASSERT_EQ(sqlite3_open(db, &reader), SQLITE_OK);
    ASSERT_EQ(sqlite3_exec(reader, "PRAGMA journal_mode=WAL;", NULL, NULL, NULL), SQLITE_OK);
    ASSERT_GTE(index_again(repo, db, false), 0);
    ASSERT_EQ(index_again(repo, db, false), 0);
    ASSERT_EQ(sqlite3_exec(reader, "BEGIN; SELECT count(*) FROM nodes;", NULL, NULL, NULL),
              SQLITE_OK);
    int64_t before = t_mtime_ns(db);
    ASSERT(change_index(db, project, false));
    ASSERT_EQ(t_mtime_ns(db), before);
    ASSERT_EQ(index_again(repo, db, false), 1);
    ASSERT_EQ(sqlite3_exec(reader, "COMMIT;", NULL, NULL, NULL), SQLITE_OK);
    sqlite3_close(reader);
    free(project);
    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_reconcile_skips_untracked_rows) {
    setup_artifact_test();
    char *proj = NULL;
    BUILD_TRUSTED_REPO_OR_FAIL(proj);
    char repoB[1024];
    ASSERT(clone_to_b(repoB, sizeof(repoB)));

    /* B: a gitignored-yet-indexed file (the .cbmignore-negation shape, #500).
     * git diff/ls-files are both blind to it, so without the tracked-at-commit
     * gate it would be restamped as "unchanged" even though git cannot vouch
     * for its content. */
    char gen[1152], gi[1152];
    snprintf(gen, sizeof(gen), "%s/gen.rs", repoB);
    snprintf(gi, sizeof(gi), "%s/.gitignore", repoB);
    write_text_file(gen, "pub fn generated_local() {}\n");
    write_text_file(gi, "gen.rs\n");
    ASSERT_EQ(runf("git -C \"%s\" add .gitignore && git -C \"%s\" commit -qm ignore", repoB, repoB),
              0);

    char dbB[1152];
    snprintf(dbB, sizeof(dbB), "%s/b.db", g_tmpdir);
    ASSERT_EQ(cbm_artifact_import(repoB, dbB, NULL), 0);

    /* Simulate the exporter having indexed gen.rs: insert a foreign-mtime row. */
    const int64_t foreign_mtime = 12345;
    ASSERT(stamp_row_mtime(dbB, proj, "gen.rs", foreign_mtime, ""));

    /* Reconcile: the 5 tracked unchanged rows restamp; gen.rs must not. */
    ASSERT_EQ(cbm_artifact_reconcile_hashes(repoB, dbB, proj), 5);

    cbm_store_t *s = cbm_store_open_path(dbB);
    ASSERT_NOT_NULL(s);
    cbm_file_hash_t *rows = NULL;
    int n = 0;
    ASSERT_EQ(cbm_store_get_file_hashes(s, proj, &rows, &n), CBM_STORE_OK);
    ASSERT_EQ(row_mtime(rows, n, "gen.rs"), foreign_mtime);
    char c_path[1152];
    snprintf(c_path, sizeof(c_path), "%s/c.rs", repoB);
    ASSERT_EQ(row_mtime(rows, n, "c.rs"), t_mtime_ns(c_path));
    cbm_store_free_file_hashes(rows, n);
    cbm_store_close(s);

    free(proj);
    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_reconcile_skips_untrusted_metadata) {
    setup_artifact_test();
    char *proj = NULL;
    BUILD_TRUSTED_REPO_OR_FAIL(proj);
    char repoB[1024];
    ASSERT(clone_to_b(repoB, sizeof(repoB)));

    char dbB[1152];
    snprintf(dbB, sizeof(dbB), "%s/b.db", g_tmpdir);
    ASSERT_EQ(cbm_artifact_import(repoB, dbB, NULL), 0);

    /* Snapshot one foreign mtime, then strip the trust marker. */
    cbm_store_t *s = cbm_store_open_path(dbB);
    ASSERT_NOT_NULL(s);
    cbm_file_hash_t *rows = NULL;
    int n = 0;
    ASSERT_EQ(cbm_store_get_file_hashes(s, proj, &rows, &n), CBM_STORE_OK);
    int64_t before = row_mtime(rows, n, "c.rs");
    cbm_store_free_file_hashes(rows, n);
    cbm_store_close(s);

    char meta[1152];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", repoB);
    /* Rewrite artifact.json without reconcile_basis (schema_version preserved). */
    FILE *fp = fopen(meta, "w");
    ASSERT_NOT_NULL(fp);
    fprintf(fp, "{\"schema_version\":2,\"commit\":\"deadbeef\","
                "\"original_size\":1000,\"indexed_at\":\"2026-01-01T00:00:00Z\"}");
    fclose(fp);

    ASSERT_EQ(cbm_artifact_reconcile_hashes(repoB, dbB, proj), -1);

    /* Rows untouched: still the foreign value captured before. */
    s = cbm_store_open_path(dbB);
    ASSERT_NOT_NULL(s);
    ASSERT_EQ(cbm_store_get_file_hashes(s, proj, &rows, &n), CBM_STORE_OK);
    ASSERT_EQ(row_mtime(rows, n, "c.rs"), before);
    cbm_store_free_file_hashes(rows, n);
    cbm_store_close(s);

    free(proj);
    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_reconcile_skips_unknown_commit) {
    setup_artifact_test();
    char *proj = NULL;
    BUILD_TRUSTED_REPO_OR_FAIL(proj);
    char repoB[1024];
    ASSERT(clone_to_b(repoB, sizeof(repoB)));

    char dbB[1152];
    snprintf(dbB, sizeof(dbB), "%s/b.db", g_tmpdir);
    ASSERT_EQ(cbm_artifact_import(repoB, dbB, NULL), 0);

    /* Rewrite artifact.json: keep the marker but point commit at a hex-valid
     * SHA that does not exist locally -> the object-existence gate fails. */
    char meta[1152];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", repoB);
    FILE *fp = fopen(meta, "w");
    ASSERT_NOT_NULL(fp);
    fprintf(fp,
            "{\"schema_version\":2,\"commit\":\"%s\","
            "\"original_size\":1000,\"reconcile_basis\":\"git-clean-head\"}",
            "1111111111111111111111111111111111111111");
    fclose(fp);

    ASSERT_EQ(cbm_artifact_reconcile_hashes(repoB, dbB, proj), -1);

    free(proj);
    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_reconcile_skips_non_hex_commit) {
    setup_artifact_test();
    char *proj = NULL;
    BUILD_TRUSTED_REPO_OR_FAIL(proj);
    char repoB[1024];
    ASSERT(clone_to_b(repoB, sizeof(repoB)));

    char dbB[1152];
    snprintf(dbB, sizeof(dbB), "%s/b.db", g_tmpdir);
    ASSERT_EQ(cbm_artifact_import(repoB, dbB, NULL), 0);

    /* A commit field carrying shell metacharacters must never reach a command
     * string: is_hex_oid is the hard gate in front of every interpolation. */
    char meta[1152];
    snprintf(meta, sizeof(meta), "%s/.codebase-memory/artifact.json", repoB);
    FILE *fp = fopen(meta, "w");
    ASSERT_NOT_NULL(fp);
    fprintf(fp, "{\"schema_version\":2,\"commit\":\"a$(touch pwned)b\","
                "\"original_size\":1000,\"reconcile_basis\":\"git-clean-head\"}");
    fclose(fp);

    ASSERT_EQ(cbm_artifact_reconcile_hashes(repoB, dbB, proj), -1);

    char pwned[1152];
    snprintf(pwned, sizeof(pwned), "%s/pwned", repoB);
    struct stat st;
    ASSERT_NEQ(stat(pwned, &st), 0);

    free(proj);
    cleanup_dir(g_tmpdir);
    PASS();
}

TEST(artifact_reconcile_skips_without_git) {
    setup_artifact_test();
    char *proj = NULL;
    BUILD_TRUSTED_REPO_OR_FAIL(proj);
    char repoB[1024];
    ASSERT(clone_to_b(repoB, sizeof(repoB)));

    char dbB[1152];
    snprintf(dbB, sizeof(dbB), "%s/b.db", g_tmpdir);
    ASSERT_EQ(cbm_artifact_import(repoB, dbB, NULL), 0);

    /* Disable the repo by renaming .git (portable; `rm -rf` is not a cmd.exe
     * builtin). Marker + commit still present, but every git call now fails. */
    char gitdir[1152], disabled[1152];
    snprintf(gitdir, sizeof(gitdir), "%s/.git", repoB);
    snprintf(disabled, sizeof(disabled), "%s/.git-disabled", repoB);
    ASSERT_EQ(cbm_rename_replace(gitdir, disabled), 0);

    ASSERT_EQ(cbm_artifact_reconcile_hashes(repoB, dbB, proj), -1);

    free(proj);
    cleanup_dir(g_tmpdir);
    PASS();
}

SUITE(artifact) {
    RUN_TEST(artifact_fast_export_snapshots_live_wal_store);
    RUN_TEST(store_deep_integrity_detects_page_corruption);
    RUN_TEST(artifact_repo_path_shell_safe_accepts_plain_and_spaced);
    RUN_TEST(artifact_repo_path_shell_safe_rejects_injection);
    RUN_TEST(artifact_repo_path_shell_safe_rejects_cmd_metachars_on_windows);
    RUN_TEST(artifact_export_fast_roundtrip);
    RUN_TEST(artifact_export_roundtrip_keeps_adr);
    RUN_TEST(artifact_export_without_adr_does_not_resurrect_legacy_row);
    RUN_TEST(artifact_import_does_not_clobber_local_adr);
    RUN_TEST(artifact_import_restores_adr_when_local_absent);
    RUN_TEST(artifact_import_logs_failed_adr_restore);
    RUN_TEST(artifact_export_best_roundtrip);
    RUN_TEST(artifact_exists_check);
    RUN_TEST(artifact_commit_hash);
    RUN_TEST(artifact_write_file_matches_c);
    RUN_TEST(artifact_export_order_matches_c);
    RUN_TEST(artifact_import_order_matches_c);
    RUN_TEST(artifact_export_without_description_leaves_no_index);
    RUN_TEST(artifact_reuse_matches_c);
    RUN_TEST(artifact_basis_matches_c);
    RUN_TEST(artifact_metadata_matches_c);
    RUN_TEST(artifact_snapshot_matches_c);
    RUN_TEST(artifact_schema_version_mismatch);
    RUN_TEST(artifact_describes_nothing_without_a_readable_description);
    RUN_TEST(artifact_import_missing);
    RUN_TEST(artifact_gitattributes_created);
    RUN_TEST(artifact_roundtrip_non_ascii_paths);
    RUN_TEST(artifact_export_rename_failure_logs_specific_error);
    RUN_TEST(pipeline_persistence_export_failure_returns_error);
    RUN_TEST(artifact_import_rejects_size_mismatch);
    RUN_TEST(artifact_export_refuses_symlinked_artifact_dir);
    RUN_TEST(artifact_null_safety);
    RUN_TEST(artifact_export_marks_clean_basis);
    RUN_TEST(artifact_import_leaves_the_files_alone_when_only_the_commit_moved);
    RUN_TEST(artifact_stays_as_it_is_while_it_describes_the_index);
    RUN_TEST(artifact_reconcile_restamps_unchanged);
    RUN_TEST(artifact_reconcile_skips_untracked_rows);
    RUN_TEST(artifact_reconcile_skips_untrusted_metadata);
    RUN_TEST(artifact_reconcile_skips_unknown_commit);
    RUN_TEST(artifact_reconcile_skips_non_hex_commit);
    RUN_TEST(artifact_reconcile_skips_without_git);
}
