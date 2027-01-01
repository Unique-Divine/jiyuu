/*
 * pipeline_incremental.c — Disk-based incremental re-indexing.
 *
 * Operates on the existing SQLite DB directly (not RAM-first graph buffer).
 * Compares file mtime+size against stored hashes to classify changed/unchanged.
 * Deletes changed files' nodes (edges cascade via ON DELETE CASCADE),
 * re-parses only changed files through passes into a temp graph buffer,
 * then merges new nodes/edges into the disk DB. Persists updated hashes.
 *
 * Called from pipeline.c when a DB with stored hashes already exists.
 */
#include "foundation/source_text.h"
#include "foundation/constants.h"

enum { INCR_RING_BUF = 4, INCR_RING_MASK = 3, INCR_TS_BUF = 24 };
#include "pipeline/pipeline.h"
#include <stdio.h>
#include <time.h>
#include "pipeline/lsp_surface.h"
#include "foundation/mem_core.h"
#include "pipeline/pass_lsp_cross.h"
#include "sqlite3.h"
#include "yyjson/yyjson.h"
#include "pipeline/pipeline_internal.h"
#include "helpers.h" /* cbm_fqn_module */
#include "pipeline/doc_links.h"
#include "store/store.h"
#include "graph_buffer/graph_buffer.h"
#include "discover/discover.h"
#include "cbm.h" /* CBM_LANG_GO, CBM_LANG_GRAPHQL */
#include "foundation/log.h"
#include "foundation/hash_table.h"
#include "foundation/mem_core.h"
#include "foundation/compat.h"
#include "foundation/compat_fs.h"
#include "foundation/compat_thread.h"
#include "foundation/limits.h" /* cbm_max_file_bytes */
#include "foundation/platform.h"
#include "foundation/sanitized.h"
#include "foundation/sha256.h"
#include "result_spill.h"

#include <ctype.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <stdatomic.h>
#include <stdint.h>
#include <limits.h>

/* ── Constants ───────────────────────────────────────────────────── */

#define CBM_MS_PER_SEC 1000.0
#define CBM_NS_PER_MS 1000000.0
#define CBM_NS_PER_SEC 1000000000LL

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* One-shot fault injection for the parallel incremental result cache. The
 * production build has no hook or branch at this allocation site. */
static atomic_bool g_incr_test_fail_result_cache_alloc = false;
static atomic_bool g_incr_test_fatal_plan = false;
static atomic_bool g_incr_test_fail_purge_sql;
static atomic_bool g_incr_test_purge_sql_failed;
static atomic_int g_incr_test_fail_deleted_copy_after = -1;
static atomic_bool g_incr_test_deleted_copy_failed;
static atomic_int g_incr_test_last_route = CBM_INCREMENTAL_ROUTE_NONE;

typedef struct {
    int fail_worker;
    cbm_pipeline_test_rehydrate_fn observe;
    void *userdata;
} incr_test_rehydrate_t;

static atomic_bool g_incr_test_rehydrate_pending = false;
static incr_test_rehydrate_t g_incr_test_rehydrate;

typedef struct {
    const char *clone_from;
    cbm_pipeline_test_stage_step_fn observe;
    void *userdata;
} incr_test_open_stage_t;

static atomic_bool g_incr_test_open_stage_pending;
static incr_test_open_stage_t g_incr_test_open_stage;

void cbm_pipeline_incremental_test_open_stage_once(const char *clone_from,
                                                   cbm_pipeline_test_stage_step_fn observe,
                                                   void *userdata) {
    g_incr_test_open_stage = (incr_test_open_stage_t){clone_from, observe, userdata};
    atomic_store(&g_incr_test_open_stage_pending, true);
}

typedef struct {
    char fault;
    cbm_pipeline_test_rehydrate_step_fn observe;
    void *userdata;
} incr_test_rehydrate_schedule_t;

static atomic_bool g_incr_test_rehydrate_schedule_pending;
static incr_test_rehydrate_schedule_t g_incr_test_rehydrate_schedule;

void cbm_pipeline_incremental_test_rehydrate_schedule_once(
    char fault, cbm_pipeline_test_rehydrate_step_fn observe, void *userdata) {
    g_incr_test_rehydrate_schedule = (incr_test_rehydrate_schedule_t){fault, observe, userdata};
    atomic_store(&g_incr_test_rehydrate_schedule_pending, true);
}

typedef struct {
    char fault;
    cbm_pipeline_test_rebuild_step_fn observe;
    void *userdata;
} incr_test_rebuild_t;

static atomic_bool g_incr_test_rebuild_pending;
static incr_test_rebuild_t g_incr_test_rebuild;

void cbm_pipeline_incremental_test_rebuild_once(char fault,
                                                cbm_pipeline_test_rebuild_step_fn observe,
                                                void *userdata) {
    g_incr_test_rebuild = (incr_test_rebuild_t){fault, observe, userdata};
    atomic_store(&g_incr_test_rebuild_pending, true);
}

typedef struct {
    cbm_pipeline_test_patch_step_fn observe;
    void *userdata;
} incr_test_patch_t;

static atomic_bool g_incr_test_patch_pending;
static incr_test_patch_t g_incr_test_patch;

void cbm_pipeline_incremental_test_patch_once(cbm_pipeline_test_patch_step_fn observe,
                                              void *userdata) {
    g_incr_test_patch = (incr_test_patch_t){observe, userdata};
    atomic_store(&g_incr_test_patch_pending, true);
}

void cbm_pipeline_incremental_test_rehydrate_once(int fail_worker,
                                                  cbm_pipeline_test_rehydrate_fn observe,
                                                  void *userdata) {
    g_incr_test_rehydrate = (incr_test_rehydrate_t){fail_worker, observe, userdata};
    atomic_store(&g_incr_test_rehydrate_pending, true);
}

static incr_test_rehydrate_t incr_test_take_rehydrate(void) {
    return atomic_exchange(&g_incr_test_rehydrate_pending, false)
               ? g_incr_test_rehydrate
               : (incr_test_rehydrate_t){.fail_worker = -1};
}

void cbm_pipeline_incremental_test_fail_result_cache_alloc_once(void) {
    atomic_store(&g_incr_test_fail_result_cache_alloc, true);
}

void cbm_pipeline_incremental_test_fatal_plan_once(void) {
    atomic_store(&g_incr_test_fatal_plan, true);
}

void cbm_pipeline_incremental_test_fail_purge_sql_once(void) {
    atomic_store(&g_incr_test_purge_sql_failed, false);
    atomic_store(&g_incr_test_fail_purge_sql, true);
}

bool cbm_pipeline_incremental_test_purge_sql_failed(void) {
    return atomic_load(&g_incr_test_purge_sql_failed);
}

void cbm_pipeline_incremental_test_fail_deleted_copy_once(int fail_after) {
    atomic_store(&g_incr_test_deleted_copy_failed, false);
    atomic_store(&g_incr_test_fail_deleted_copy_after, fail_after);
}

bool cbm_pipeline_incremental_test_deleted_copy_failed(void) {
    return atomic_load(&g_incr_test_deleted_copy_failed);
}

cbm_incremental_route_t cbm_pipeline_incremental_test_last_route(void) {
    return (cbm_incremental_route_t)atomic_load(&g_incr_test_last_route);
}

void cbm_pipeline_incremental_test_reset_faults(void) {
    atomic_store(&g_incr_test_fail_result_cache_alloc, false);
    atomic_store(&g_incr_test_fatal_plan, false);
    atomic_store(&g_incr_test_fail_purge_sql, false);
    atomic_store(&g_incr_test_purge_sql_failed, false);
    atomic_store(&g_incr_test_fail_deleted_copy_after, -1);
    atomic_store(&g_incr_test_deleted_copy_failed, false);
    atomic_store(&g_incr_test_last_route, CBM_INCREMENTAL_ROUTE_NONE);
    atomic_store(&g_incr_test_rehydrate_pending, false);
    atomic_store(&g_incr_test_rehydrate_schedule_pending, false);
    atomic_store(&g_incr_test_rebuild_pending, false);
    atomic_store(&g_incr_test_patch_pending, false);
    atomic_store(&g_incr_test_open_stage_pending, false);
    cbm_pipeline_persist_test_reset_faults();
}

static bool incr_test_take_result_cache_alloc_failure(void) {
    return atomic_exchange(&g_incr_test_fail_result_cache_alloc, false);
}

static void incr_test_set_last_route(cbm_incremental_route_t route) {
    atomic_store(&g_incr_test_last_route, route);
}
#endif

/* ── Timing helper (same as pipeline.c) ──────────────────────────── */

static double elapsed_ms(struct timespec start) {
    struct timespec now;
    cbm_clock_gettime(CLOCK_MONOTONIC, &now);
    double s = (double)(now.tv_sec - start.tv_sec);
    double ns = (double)(now.tv_nsec - start.tv_nsec);
    return (s * CBM_MS_PER_SEC) + (ns / CBM_NS_PER_MS);
}

/* itoa into static buffer — matches pipeline.c helper */
static const char *itoa_buf(int v) {
    static _Thread_local char buf[INCR_RING_BUF][INCR_TS_BUF];
    static _Thread_local int idx = 0;
    idx = (idx + SKIP_ONE) & INCR_RING_MASK;
    snprintf(buf[idx], sizeof(buf[idx]), "%d", v);
    return buf[idx];
}

static const char *incr_mode_name(int mode) {
    switch (mode) {
    case CBM_MODE_FULL:
        return "full";
    case CBM_MODE_MODERATE:
        return "moderate";
    case CBM_MODE_FAST:
        return "fast";
    default:
        return "unknown";
    }
}

/* ── Exact semantic manifest ───────────────────────────────────── */

void cbm_pipeline_mark_semantic_manifest_written(const cbm_file_hash_t *manifest, size_t count) {
#if __has_feature(memory_sanitizer)
    for (size_t i = 0; i < count; i++) {
        const cbm_file_hash_t *row = &manifest[i];
        CBM_MSAN_WRITTEN(&row->project, sizeof(row->project));
        CBM_MSAN_WRITTEN(&row->rel_path, sizeof(row->rel_path));
        CBM_MSAN_WRITTEN(&row->sha256, sizeof(row->sha256));
        CBM_MSAN_WRITTEN(&row->mtime_ns, sizeof(row->mtime_ns));
        CBM_MSAN_WRITTEN(&row->size, sizeof(row->size));
    }
#else
    (void)manifest;
    (void)count;
#endif
}

void cbm_pipeline_free_semantic_manifest(cbm_file_hash_t *manifest, int count) {
    if (!manifest) {
        return;
    }
    for (int i = 0; i < count; i++) {
        free((void *)manifest[i].project);
        free((void *)manifest[i].rel_path);
        free((void *)manifest[i].sha256);
    }
    free(manifest);
}

static void semantic_manifest_git_digest(const cbm_git_context_t *git_ctx,
                                         char out[CBM_SHA256_HEX_LEN + 1]) {
    static const cbm_git_context_t none = {0};
    const cbm_git_context_t *git = git_ctx ? git_ctx : &none;
    const bool flags[] = {git->is_git, git->is_worktree, git->is_detached, git->root_exists};
    const char *const texts[] = {git->branch, git->branch_slug, git->head_sha, git->base_sha};
    cbm_rust_git_digest(flags, texts, out);
}

int cbm_pipeline_build_semantic_manifest(const cbm_pipeline_t *p, const char *project,
                                         const char *repo_path, const cbm_file_info_t *files,
                                         int file_count, char **excluded_dirs, int excluded_count,
                                         const cbm_git_context_t *git_ctx,
                                         const cbm_userconfig_t *userconfig, cbm_file_hash_t **out,
                                         int *out_count) {
    if (!project || !repo_path || !out || !out_count || file_count < 0 ||
        (file_count > 0 && !files)) {
        return CBM_NOT_FOUND;
    }
    *out = NULL;
    *out_count = 0;
    char git_digest[CBM_SHA256_HEX_LEN + 1];
    semantic_manifest_git_digest(git_ctx, git_digest);
    const cbm_manifest_inputs_t inputs = {
        .project = project,
        .root = repo_path,
        .files = files,
        .file_count = file_count,
        .workers = cbm_pipeline_worker_count(p),
        .excluded = excluded_dirs,
        .excluded_count = excluded_count,
        .git_digest = git_digest,
        .global_config = userconfig ? userconfig->global_source_sha256 : NULL,
        .project_config = userconfig ? userconfig->project_source_sha256 : NULL,
        .stopped_by = cbm_pipeline_stopped_by((cbm_pipeline_t *)p),
    };
    return cbm_rust_build_manifest(&inputs, out, out_count);
}

int cbm_pipeline_build_frozen_manifest(cbm_pipeline_t *p, const cbm_file_info_t *files,
                                       int file_count, char **excluded, int excluded_count,
                                       cbm_file_hash_t **out, int *out_count) {
    if (!out || !out_count)
        return CBM_NOT_FOUND;
    *out = NULL;
    *out_count = 0;
    if (!cbm_pipeline_is_frozen(p) || file_count < 0 || (file_count && !files))
        return CBM_NOT_FOUND;
    const cbm_userconfig_t *config = cbm_pipeline_frozen_config(p);
    char git_digest[CBM_SHA256_HEX_LEN + 1];
    semantic_manifest_git_digest(cbm_pipeline_frozen_git(p), git_digest);
    /* The configuration and the Git state are those of the frozen run. */
    const cbm_manifest_inputs_t inputs = {
        .project = cbm_pipeline_project_name(p),
        .root = cbm_pipeline_repo_path(p),
        .files = files,
        .file_count = file_count,
        .excluded = excluded,
        .excluded_count = excluded_count,
        .git_digest = git_digest,
        .global_config = config->global_source_sha256,
        .project_config = config->project_source_sha256,
        .frozen = p,
    };
    return cbm_rust_build_manifest(&inputs, out, out_count);
}

bool cbm_pipeline_frozen_manifests_equal(cbm_pipeline_t *p, const cbm_file_hash_t *left,
                                         int left_count, const cbm_file_hash_t *right,
                                         int right_count) {
    if (left_count < 0 || left_count != right_count || (left_count && (!left || !right)))
        return false;
    for (int i = 0; i < left_count; i++) {
        if (cbm_pipeline_frozen_checkpoint(p) || strcmp(left[i].rel_path, right[i].rel_path) != 0 ||
            strcmp(left[i].sha256, right[i].sha256) != 0)
            return false;
    }
    return cbm_pipeline_frozen_checkpoint(p) == 0;
}

static int frozen_fresh_manifest(cbm_pipeline_t *p, cbm_file_hash_t **out, int *out_count) {
    *out = NULL;
    *out_count = 0;
    if (cbm_pipeline_frozen_checkpoint(p))
        return CBM_NOT_FOUND;
    cbm_discover_opts_t opts = {.mode = CBM_MODE_FULL,
                                .resource_policy = cbm_pipeline_resource_policy(p),
                                .resource_violation = cbm_pipeline_resource_violation(p)};
    cbm_file_info_t *files = NULL;
    int count = 0;
    char **excluded = NULL;
    int excluded_count = 0;
    cbm_ignored_file_t *ignored = NULL;
    int ignored_count = 0;
    int ignored_total = 0;
    const cbm_userconfig_t *previous = cbm_get_user_lang_config();
    cbm_set_user_lang_config(cbm_pipeline_frozen_config(p));
    /* With a classified file list the reconciliation re-hashes exactly the
     * listed files: a file added to the source root since is not compared,
     * because it is not indexed either. */
    const bool listed = cbm_pipeline_frozen_has_file_list(p);
    cbm_log_debug("pipeline.discovery_backend", "phase", "fresh_manifest", "backend",
                  listed ? "frozen_list" : "rust");
    int rc = listed ? cbm_pipeline_frozen_listed_files(p, &files, &count)
                    : cbm_discover_ex2(cbm_pipeline_repo_path(p), &opts, &files, &count, &excluded,
                                       &excluded_count, &ignored, &ignored_count, &ignored_total);
    if (rc == 0)
        rc = cbm_pipeline_build_frozen_manifest(p, files, count, excluded, excluded_count, out,
                                                out_count);
    cbm_set_user_lang_config(previous);
    cbm_discover_free(files, count);
    cbm_discover_free_excluded(excluded, excluded_count);
    cbm_discover_free_ignored(ignored, ignored_count);
    return rc;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
static bool closure_is_alias_config(const cbm_path_alias_collection_t *aliases,
                                    const char *rel_path);

static bool semantic_manifest_is_virtual_path(const char *rel_path) {
    return rel_path &&
           strncmp(rel_path, CBM_SEMANTIC_INPUT_PREFIX, strlen(CBM_SEMANTIC_INPUT_PREFIX)) == 0;
}

/* The C code that input_digest.rs replaces, for comparison. */
/* Hash a stable file generation. A concurrent edit is retried once; a second
 * race fails closed so a mixed-generation manifest can never be published. */
static bool semantic_manifest_read_digest(const char *path, cbm_sha256_ctx *sha,
                                          cbm_pipeline_t *frozen) {
    FILE *file = cbm_fopen(path, "rb");
    if (!file)
        return false;
    (void)setvbuf(file, NULL, _IONBF, 0);
    unsigned char buf[CBM_SZ_64K];
    size_t len;
    bool valid = true;
    while ((len = fread(buf, 1, sizeof(buf), file)) > 0) {
        if (cbm_pipeline_frozen_checkpoint(frozen)) {
            valid = false;
            break;
        }
        cbm_sha256_update(sha, buf, len);
    }
    valid = valid && !ferror(file);
    if (fclose(file) != 0)
        valid = false;
    return valid;
}

static bool semantic_manifest_regular(const char *path, cbm_path_info_t *info) {
    return cbm_path_info_utf8(path, info) == 0 && info->is_regular && !info->is_symlink;
}

static void semantic_manifest_finish_digest(cbm_sha256_ctx *sha, char out[CBM_SHA256_HEX_LEN + 1]) {
    uint8_t digest[CBM_SHA256_DIGEST_LEN];
    cbm_sha256_final(sha, digest);
    static const char hex[] = "0123456789abcdef";
    for (int i = 0; i < CBM_SHA256_DIGEST_LEN; i++) {
        out[i * 2] = hex[digest[i] >> 4];
        out[i * 2 + 1] = hex[digest[i] & 0x0f];
    }
    out[CBM_SHA256_HEX_LEN] = '\0';
}

static int hash_input_c(const char *abs_path, char out[CBM_SHA256_HEX_LEN + 1], int64_t *mtime_ns,
                        int64_t *size, cbm_pipeline_t *frozen) {
    for (int attempt = 0; attempt < 2; attempt++) {
        cbm_path_info_t before, after;
        if (!semantic_manifest_regular(abs_path, &before))
            return CBM_NOT_FOUND;
        cbm_sha256_ctx sha;
        cbm_sha256_init(&sha);
        if (!semantic_manifest_read_digest(abs_path, &sha, frozen) ||
            !semantic_manifest_regular(abs_path, &after))
            return CBM_NOT_FOUND;
        if (before.size != after.size || before.mtime_ns != after.mtime_ns)
            continue;
        semantic_manifest_finish_digest(&sha, out);
        *mtime_ns = after.mtime_ns;
        *size = after.size;
        return 0;
    }
    cbm_log_warn("semantic_manifest.raced", "path", abs_path);
    return CBM_NOT_FOUND;
}

static void git_digest_c(const cbm_git_context_t *git_ctx, char out[CBM_SHA256_HEX_LEN + 1]) {
    static const char domain[] = "cbm-semantic-git-context-v1";
    cbm_sha256_ctx sha;
    cbm_sha256_init(&sha);
    cbm_sha256_update(&sha, domain, sizeof(domain));
#define HASH_GIT_BOOL(field)                                      \
    do {                                                          \
        const char value = git_ctx && git_ctx->field ? '1' : '0'; \
        cbm_sha256_update(&sha, #field, sizeof(#field));          \
        cbm_sha256_update(&sha, &value, sizeof(value));           \
    } while (0)
#define HASH_GIT_STRING(field)                                               \
    do {                                                                     \
        const char *value = git_ctx && git_ctx->field ? git_ctx->field : ""; \
        cbm_sha256_update(&sha, #field, sizeof(#field));                     \
        cbm_sha256_update(&sha, value, strlen(value) + 1);                   \
    } while (0)
    HASH_GIT_BOOL(is_git);
    HASH_GIT_BOOL(is_worktree);
    HASH_GIT_BOOL(is_detached);
    HASH_GIT_BOOL(root_exists);
    HASH_GIT_STRING(branch);
    HASH_GIT_STRING(branch_slug);
    HASH_GIT_STRING(head_sha);
    HASH_GIT_STRING(base_sha);
#undef HASH_GIT_BOOL
#undef HASH_GIT_STRING
    uint8_t digest[CBM_SHA256_DIGEST_LEN];
    cbm_sha256_final(&sha, digest);
    static const char hex[] = "0123456789abcdef";
    for (int i = 0; i < CBM_SHA256_DIGEST_LEN; i++) {
        out[i * 2] = hex[digest[i] >> 4];
        out[i * 2 + 1] = hex[digest[i] & 0x0f];
    }
    out[CBM_SHA256_HEX_LEN] = '\0';
}

int cbm_pipeline_test_hash_input(bool rust, const char *path, char *out, int64_t *mtime_ns,
                                 int64_t *size) {
    return rust ? cbm_rust_hash_input(path, out, mtime_ns, size)
                : hash_input_c(path, out, mtime_ns, size, NULL);
}

/* The C code that index_manifest_files.rs replaces, for comparison. */
typedef struct mori_manifest mori_manifest_t;

typedef int (*mori_manifest_collect_fn)(void *context, mori_manifest_t *rows);
extern int mori_manifest_build(void *context, mori_manifest_collect_fn collect,
                               cbm_pipeline_t *frozen, cbm_file_hash_t **out, int *out_count);
extern bool mori_manifest_contains(const mori_manifest_t *rows, const char *rel_path);
extern int mori_manifest_add_digest(mori_manifest_t *rows, const char *project,
                                    const char *rel_path, const char *sha, int64_t mtime_ns,
                                    int64_t size);
typedef struct {
    mori_manifest_t *rows;
    const char *project;
    cbm_pipeline_t *frozen; /* optional cooperative frozen checkpoint */
} semantic_manifest_builder_t;

static int manifest_add_file_c(mori_manifest_t *rows, const char *project, const char *rel_path,
                               const char *abs_path, cbm_pipeline_t *frozen) {
    if (cbm_pipeline_frozen_checkpoint(frozen))
        return CBM_NOT_FOUND;
    if (!rel_path || !rel_path[0]) {
        return 0;
    }
    /* Reserved rows are synthetic and can never be supplied by discovery. */
    if (semantic_manifest_is_virtual_path(rel_path)) {
        return CBM_NOT_FOUND;
    }
    if (mori_manifest_contains(rows, rel_path)) {
        return 0;
    }
    char sha[CBM_SHA256_HEX_LEN + 1];
    int64_t mtime_ns = 0;
    int64_t size = 0;
    if (hash_input_c(abs_path, sha, &mtime_ns, &size, frozen) != 0) {
        cbm_log_error("semantic_manifest.err", "path", abs_path);
        return CBM_NOT_FOUND;
    }
    return mori_manifest_add_digest(rows, project, rel_path, sha, mtime_ns, size);
}

/* Parallel pre-hash of the discovery list. Hashing dominates manifest cost
 * (tens of thousands of file reads; single-threaded it was the second-
 * largest block of a kernel-scale incremental run after publication), and
 * hash_input_c is pure per-file work, so the files fan out
 * across workers while ASSEMBLY stays serial and in discovery order — the
 * manifest bytes are identical to the serial build's, only sooner. */
typedef struct {
    const cbm_file_info_t *files;
    int file_count;
    int worker_id;
    int worker_count;
    char (*shas)[CBM_SHA256_HEX_LEN + 1];
    int64_t *mtimes;
    int64_t *sizes;
    int8_t *rcs;
} manifest_hash_worker_t;

static void *manifest_hash_worker(void *arg) {
    manifest_hash_worker_t *w = (manifest_hash_worker_t *)arg;
    for (int i = w->worker_id; i < w->file_count; i += w->worker_count) {
        if (!w->files[i].rel_path || !w->files[i].rel_path[0]) {
            w->rcs[i] = 1; /* assembly skips exactly as the serial path did */
            continue;
        }
        w->rcs[i] =
            hash_input_c(w->files[i].path, w->shas[i], &w->mtimes[i], &w->sizes[i], NULL) == 0 ? 0
                                                                                               : -1;
    }
    return NULL;
}

static int manifest_add_files_c(mori_manifest_t *rows, const char *project,
                                const cbm_file_info_t *files, int file_count, int hash_workers) {
    enum { MANIFEST_PARALLEL_MIN_FILES = 64 };
    int rc = 0;
    if (file_count < MANIFEST_PARALLEL_MIN_FILES || hash_workers <= SKIP_ONE) {
        for (int i = 0; rc == 0 && i < file_count; i++) {
            rc = manifest_add_file_c(rows, project, files[i].rel_path, files[i].path, NULL);
        }
        return rc;
    }
    char(*shas)[CBM_SHA256_HEX_LEN + 1] = malloc((size_t)file_count * sizeof(*shas));
    int64_t *mtimes = calloc((size_t)file_count, sizeof(int64_t));
    int64_t *sizes = calloc((size_t)file_count, sizeof(int64_t));
    int8_t *rcs = calloc((size_t)file_count, sizeof(int8_t));
    cbm_thread_t *threads = calloc((size_t)hash_workers, sizeof(cbm_thread_t));
    manifest_hash_worker_t *workers = calloc((size_t)hash_workers, sizeof(*workers));
    if (shas && mtimes && sizes && rcs && threads && workers) {
        int spawned = 0;
        for (int w = 0; w < hash_workers; w++) {
            workers[w] = (manifest_hash_worker_t){
                .files = files,
                .file_count = file_count,
                .worker_id = w,
                .worker_count = hash_workers,
                .shas = shas,
                .mtimes = mtimes,
                .sizes = sizes,
                .rcs = rcs,
            };
        }
        while (spawned < hash_workers &&
               cbm_thread_create(&threads[spawned], 0, manifest_hash_worker, &workers[spawned]) ==
                   0) {
            spawned++;
        }
        for (int w = spawned; w < hash_workers; w++) {
            (void)manifest_hash_worker(&workers[w]);
        }
        for (int w = 0; w < spawned; w++) {
            cbm_thread_join(&threads[w]);
        }
        for (int i = 0; rc == 0 && i < file_count; i++) {
            if (rcs[i] == 1) {
                continue;
            }
            if (rcs[i] != 0) {
                cbm_log_error("semantic_manifest.err", "path", files[i].path);
                rc = CBM_NOT_FOUND;
                break;
            }
            if (mori_manifest_contains(rows, files[i].rel_path)) {
                continue;
            }
            rc = mori_manifest_add_digest(rows, project, files[i].rel_path, shas[i], mtimes[i],
                                          sizes[i]);
        }
    } else {
        rc = CBM_NOT_FOUND;
    }
    free(shas);
    free(mtimes);
    free(sizes);
    free(rcs);
    free(threads);
    free(workers);
    return rc;
}

/* The C code that settings_walk.rs replaces, for comparison. */
static int semantic_manifest_walk_controls(semantic_manifest_builder_t *builder,
                                           const char *project, const char *abs_dir,
                                           const char *rel_dir, int depth, char **excluded_dirs,
                                           int excluded_count);

/* True when the directory listing alone shows that the entry is not a
 * directory. A Windows listing always carries the attributes; on POSIX a
 * d_type of DT_UNKNOWN (0), which readdir could not resolve, proves nothing. */
static bool semantic_manifest_listed_non_directory(const cbm_dirent_t *entry) {
#ifdef _WIN32
    return !entry->is_dir;
#else
    return entry->d_type != 0 && !entry->is_dir;
#endif
}

static int semantic_manifest_control_entry(semantic_manifest_builder_t *builder,
                                           const char *project, const char *abs_dir,
                                           const char *rel_dir, int depth, char **excluded_dirs,
                                           int excluded_count, const cbm_dirent_t *entry) {
    const char *name = entry->name;
    if (strcmp(name, ".") == 0 || strcmp(name, "..") == 0)
        return 0;
    char abs_path[CBM_SZ_4K], rel_path[CBM_SZ_4K];
    int abs_n = snprintf(abs_path, sizeof(abs_path), "%s/%s", abs_dir, name);
    int rel_n = rel_dir && rel_dir[0] ? snprintf(rel_path, sizeof(rel_path), "%s/%s", rel_dir, name)
                                      : snprintf(rel_path, sizeof(rel_path), "%s", name);
    if (abs_n < 0 || (size_t)abs_n >= sizeof(abs_path) || rel_n < 0 ||
        (size_t)rel_n >= sizeof(rel_path))
        return CBM_NOT_FOUND;
    /* Only directories and control files contribute, so an entry the listing
     * already shows to be neither is skipped without reading its metadata.
     * That read can fail on such an entry: on Windows the plain path of a file
     * named nul names the NUL device (#2646), and the plain path of a name
     * ending in a dot or a space does not reach the file. */
    bool control = cbm_rust_manifest_control_name(rel_dir, name);
    if (!control && semantic_manifest_listed_non_directory(entry)) {
        return 0;
    }
    cbm_path_info_t info;
    if (cbm_path_info_utf8(abs_path, &info) != 0)
        return CBM_NOT_FOUND;
    if (info.is_symlink)
        return 0;
    if (info.is_directory) {
        if (cbm_should_skip_dir(name, CBM_MODE_FULL) ||
            cbm_pipeline_relpath_is_excluded(rel_path, excluded_dirs, excluded_count))
            return 0;
        return semantic_manifest_walk_controls(builder, project, abs_path, rel_path, depth + 1,
                                               excluded_dirs, excluded_count);
    }
    if (!info.is_regular || !control) {
        return 0;
    }
    /* The scan reports a setting that Mori may not read, and the run goes on
     * without it. Without an ignore file it would index too much. */
    if (!builder->frozen && !cbm_rust_is_ignore_file(name) && cbm_rust_file_denied(abs_path)) {
        return 0;
    }
    return manifest_add_file_c(builder->rows, project, rel_path, abs_path, builder->frozen);
}

static int semantic_manifest_walk_controls(semantic_manifest_builder_t *builder,
                                           const char *project, const char *abs_dir,
                                           const char *rel_dir, int depth, char **excluded_dirs,
                                           int excluded_count) {
    enum { MANIFEST_WALK_MAX_DEPTH = 64 };
    if (depth >= MANIFEST_WALK_MAX_DEPTH)
        return 0;
    /* The scan names a folder that Mori may not enter, also if Mori may list
     * it, and the run goes on without it. */
    if (depth > 0 && !builder->frozen && cbm_rust_folder_denied(abs_dir)) {
        return 0;
    }
    cbm_dir_t *dir = cbm_opendir(abs_dir);
    if (!dir) {
        /* A nested directory we can't open has no control files to
         * contribute; skip it like discover.c's walk_dir already does.
         * The root call (depth 0) still fails closed. */
        return depth == 0 ? CBM_NOT_FOUND : 0;
    }
    int rc = 0;
    cbm_dirent_t *entry;
    while (rc == 0 && (entry = cbm_readdir(dir)) != NULL) {
        rc = cbm_pipeline_frozen_checkpoint(builder->frozen);
        if (rc == 0)
            rc = semantic_manifest_control_entry(builder, project, abs_dir, rel_dir, depth,
                                                 excluded_dirs, excluded_count, entry);
    }
    cbm_closedir(dir);
    return rc;
}
/* The C code that index_manifest_collect.rs replaces, for comparison. */
static int manifest_aliases_c(const cbm_manifest_inputs_t *in, mori_manifest_t *rows) {
    cbm_path_alias_collection_t *aliases =
        cbm_load_path_aliases_excluded(in->root, in->excluded, in->excluded_count);
    int rc = cbm_pipeline_frozen_checkpoint(in->frozen);
    if (!aliases)
        return rc; /* Existing API conflates no aliases with unavailable aliases. */
    for (int i = 0; rc == 0 && i < aliases->count; i++) {
        /* C looked for a cancel here and at once again in manifest_add_file_c. */
        const char *rel = aliases->scopes[i].source_rel_path;
        if (!rel)
            continue;
        char abs_path[CBM_SZ_4K];
        int n = snprintf(abs_path, sizeof(abs_path), "%s/%s", in->root, rel);
        rc = n < 0 || (size_t)n >= sizeof(abs_path)
                 ? CBM_NOT_FOUND
                 : manifest_add_file_c(rows, in->project, rel, abs_path, in->frozen);
    }
    cbm_path_alias_collection_free(aliases);
    return rc;
}

static int manifest_collect_c(void *context, mori_manifest_t *rows) {
    const cbm_manifest_inputs_t *in = context;
    semantic_manifest_builder_t builder = {
        .rows = rows, .project = in->project, .frozen = in->frozen};
    char absent[CBM_SHA256_HEX_LEN + 1];
    cbm_sha256_hex("cbm-userconfig-unavailable-v1", strlen("cbm-userconfig-unavailable-v1"),
                   absent);
    int rc = cbm_pipeline_frozen_checkpoint(in->frozen);
    if (rc == 0)
        rc = mori_manifest_add_digest(rows, in->project, CBM_SEMANTIC_INPUT_GIT_CONTEXT,
                                      in->git_digest, 0, 0);
    if (rc == 0)
        rc = mori_manifest_add_digest(rows, in->project, CBM_SEMANTIC_INPUT_GLOBAL_CONFIG,
                                      in->global_config ? in->global_config : absent, 0, 0);
    if (rc == 0)
        rc = mori_manifest_add_digest(rows, in->project, CBM_SEMANTIC_INPUT_PROJECT_CONFIG,
                                      in->project_config ? in->project_config : absent, 0, 0);
    if (in->frozen) {
        if (rc == 0 && in->file_count > 0)
            cbm_pipeline_frozen_manifest_dispatch(in->frozen);
        for (int i = 0; rc == 0 && i < in->file_count; i++) {
            rc = manifest_add_file_c(rows, in->project, in->files[i].rel_path, in->files[i].path,
                                     in->frozen);
        }
    } else if (rc == 0) {
        rc = manifest_add_files_c(rows, in->project, in->files, in->file_count, in->workers);
    }
    if (rc == 0)
        rc = semantic_manifest_walk_controls(&builder, in->project, in->root, "", 0, in->excluded,
                                             in->excluded_count);
    if (rc == 0)
        rc = manifest_aliases_c(in, rows);
    return rc;
}

int cbm_pipeline_test_manifest(bool rust, const cbm_manifest_inputs_t *inputs,
                               cbm_file_hash_t **out, int *out_count) {
    return rust ? cbm_rust_build_manifest(inputs, out, out_count)
                : mori_manifest_build((void *)inputs, manifest_collect_c, inputs->frozen, out,
                                      out_count);
}

void cbm_pipeline_test_git_digest(bool rust, const cbm_git_context_t *git, char *out) {
    (rust ? semantic_manifest_git_digest : git_digest_c)(git, out);
}

/* The C code that settled_manifest.rs replaces, for comparison. */
static bool semantic_manifest_package_control(const char *name) {
    if (!name) {
        return false;
    }
    size_t len = strlen(name);
    return strcmp(name, "package.json") == 0 || strcmp(name, "go.mod") == 0 ||
           strcmp(name, "Cargo.toml") == 0 || strcmp(name, "pyproject.toml") == 0 ||
           strcmp(name, "composer.json") == 0 || strcmp(name, "pubspec.yaml") == 0 ||
           strcmp(name, "pom.xml") == 0 || strcmp(name, "build.gradle") == 0 ||
           strcmp(name, "build.gradle.kts") == 0 || strcmp(name, "mix.exs") == 0 ||
           strcmp(name, "Package.swift") == 0 ||
           (len >= 8 && strcmp(name + len - 8, ".gemspec") == 0);
}

static bool semantic_manifest_control_name(const char *rel_dir, const char *name) {
    bool root_control = (!rel_dir || !rel_dir[0]) && (strcmp(name, ".cbmignore") == 0 ||
                                                      strcmp(name, ".codebase-memory.json") == 0);
    /* A build context's ignore file (or BuildKit's <Dockerfile>.dockerignore)
     * shapes which files an image holds (pass_docker.c image_ignore), and
     * discovery indexes neither. */
    static const char DOCKERIGNORE[] = ".dockerignore";
    size_t nl = strlen(name);
    bool dockerignore = nl >= sizeof(DOCKERIGNORE) - SKIP_ONE &&
                        strcmp(name + nl - (sizeof(DOCKERIGNORE) - SKIP_ONE), DOCKERIGNORE) == 0;
    return strcmp(name, ".gitignore") == 0 || root_control ||
           semantic_manifest_package_control(name) || dockerignore;
}

/* May the index be published although this input moved during the run? Settings
 * decide how other files resolve, so the run may have mixed two states of them. */
static bool settle_allows(const char *path, char *const *fixed, int fixed_count) {
    const char *slash = strrchr(path, '/');
    char dir[CBM_SZ_4K];
    int n = snprintf(dir, sizeof(dir), "%.*s", slash ? (int)(slash - path) : 0, path);
    if (n < 0 || (size_t)n >= sizeof(dir) || semantic_manifest_is_virtual_path(path) ||
        semantic_manifest_control_name(dir, slash ? slash + SKIP_ONE : path) ||
        closure_is_alias_config(NULL, path)) {
        return false;
    }
    for (int i = 0; i < fixed_count; i++) {
        if (strcmp(fixed[i], path) == 0) {
            return false;
        }
    }
    return true;
}

static bool settle_copy_row(cbm_file_hash_t *out, const cbm_file_hash_t *row, const char *sha256) {
    *out = (cbm_file_hash_t){.project = strdup(row->project),
                             .rel_path = strdup(row->rel_path),
                             .sha256 = strdup(sha256),
                             .mtime_ns = row->mtime_ns,
                             .size = row->size};
    return out->project && out->rel_path && out->sha256;
}

static int settle_manifest_c(const cbm_file_hash_t *baseline, int baseline_count,
                             cbm_file_hash_t **fresh, int *fresh_count, char *const *fixed,
                             int fixed_count) {
    CBMHashTable *before = cbm_ht_create((uint32_t)baseline_count + SKIP_ONE);
    CBMHashTable *after = cbm_ht_create((uint32_t)*fresh_count + SKIP_ONE);
    cbm_file_hash_t *rows = calloc((size_t)baseline_count + SKIP_ONE, sizeof(*rows));
    bool ok = before && after && rows;
    for (int i = 0; ok && i < baseline_count; i++) {
        (void)cbm_ht_set(before, baseline[i].rel_path, (void *)&baseline[i]);
    }
    int moved = 0;
    for (int i = 0; ok && i < *fresh_count; i++) {
        const char *path = (*fresh)[i].rel_path;
        (void)cbm_ht_set(after, path, &(*fresh)[i]);
        /* A new file is left out: the next run finds it. */
        if (!cbm_ht_get(before, path)) {
            ok = settle_allows(path, fixed, fixed_count);
            moved++;
        }
    }
    for (int i = 0; ok && i < baseline_count; i++) {
        const cbm_file_hash_t *old = &baseline[i];
        const cbm_file_hash_t *now = cbm_ht_get(after, old->rel_path);
        const char *digest = old->sha256;
        if (!now || strcmp(now->sha256, digest) != 0) {
            ok = strcmp(old->rel_path, CBM_SEMANTIC_INPUT_GIT_CONTEXT) == 0 ||
                 settle_allows(old->rel_path, fixed, fixed_count);
            /* Not the old digest: the change can be undone before the next run. */
            digest = CBM_FILE_HASH_MOVED;
            moved++;
        }
        ok = settle_copy_row(&rows[i], old, digest) && ok;
    }
    cbm_ht_free(before);
    cbm_ht_free(after);
    if (!ok) {
        cbm_pipeline_free_semantic_manifest(rows, baseline_count);
        return CBM_NOT_FOUND;
    }
    cbm_pipeline_free_semantic_manifest(*fresh, *fresh_count);
    *fresh = rows;
    *fresh_count = baseline_count;
    return moved;
}

bool cbm_pipeline_test_control_name(bool rust, const char *rel_dir, const char *name) {
    return rust ? cbm_rust_manifest_control_name(rel_dir, name)
                : semantic_manifest_control_name(rel_dir, name);
}

int cbm_pipeline_test_settle(bool rust, const cbm_file_hash_t *baseline, int baseline_count,
                             cbm_file_hash_t **fresh, int *fresh_count, char *const *fixed,
                             int fixed_count) {
    return rust ? cbm_rust_settle_manifest(NULL, baseline, baseline_count, fresh, fresh_count,
                                           fixed, fixed_count)
                : settle_manifest_c(baseline, baseline_count, fresh, fresh_count, fixed,
                                    fixed_count);
}
#endif

bool cbm_pipeline_settle_manifest(const char *root, const cbm_file_hash_t *baseline,
                                  int baseline_count, cbm_file_hash_t **fresh, int *fresh_count,
                                  char *const *fixed, int fixed_count) {
    if (cbm_pipeline_semantic_manifests_equal(baseline, baseline_count, *fresh, *fresh_count)) {
        return true;
    }
    int moved = cbm_rust_settle_manifest(root, baseline, baseline_count, fresh, fresh_count, fixed,
                                         fixed_count);
    if (moved < 0) {
        return false;
    }
    cbm_log_info("pipeline.inputs_moved", "files", itoa_buf(moved), "next_run", "reads_them_again");
    return true;
}

int cbm_pipeline_build_fresh_semantic_manifest(cbm_pipeline_t *p, const char *project,
                                               cbm_file_hash_t **out, int *out_count) {
    const char *repo_path = cbm_pipeline_repo_path(p);
    if (!p || !project || !repo_path || !out || !out_count) {
        return CBM_NOT_FOUND;
    }
    *out = NULL;
    *out_count = 0;
    if (cbm_pipeline_is_frozen(p))
        return frozen_fresh_manifest(p, out, out_count);
    cbm_discover_opts_t opts = {
        .mode = (cbm_index_mode_t)cbm_pipeline_get_mode(p),
        .ignore_file = NULL,
        .max_file_size = 0,
        .resource_policy = cbm_pipeline_resource_policy(p),
        .resource_violation = cbm_pipeline_resource_violation(p),
    };
    cbm_file_info_t *fresh_files = NULL;
    int fresh_file_count = 0;
    char **fresh_excluded = NULL;
    int fresh_excluded_count = 0;
    cbm_ignored_file_t *fresh_ignored = NULL;
    int fresh_ignored_count = 0;
    int fresh_ignored_total = 0;
    cbm_userconfig_t *fresh_userconfig = cbm_userconfig_load_with_source(repo_path);
    cbm_git_context_t fresh_git_ctx = {0};
    const cbm_userconfig_t *previous_userconfig = cbm_get_user_lang_config();
    int rc = cbm_pipeline_project_source_matches(p, fresh_userconfig)
                 ? cbm_git_context_resolve(repo_path, &fresh_git_ctx)
                 : CBM_PIPELINE_ABORT_PRESERVE_DB;
    if (rc == 0) {
        cbm_set_user_lang_config(fresh_userconfig);
        cbm_log_debug("pipeline.discovery_backend", "phase", "fresh_manifest", "backend", "rust");
        rc = cbm_discover_ex2(repo_path, &opts, &fresh_files, &fresh_file_count, &fresh_excluded,
                              &fresh_excluded_count, &fresh_ignored, &fresh_ignored_count,
                              &fresh_ignored_total);
    }
    if (rc == 0) {
        rc = cbm_pipeline_build_semantic_manifest(
            p, project, repo_path, fresh_files, fresh_file_count, fresh_excluded,
            fresh_excluded_count, &fresh_git_ctx, fresh_userconfig, out, out_count);
    }
    cbm_set_user_lang_config(previous_userconfig);
    cbm_git_context_free(&fresh_git_ctx);
    cbm_userconfig_free(fresh_userconfig);
    cbm_discover_free(fresh_files, fresh_file_count);
    cbm_discover_free_excluded(fresh_excluded, fresh_excluded_count);
    cbm_discover_free_ignored(fresh_ignored, fresh_ignored_count);
    return rc;
}

/* Classify stored files that are absent from current discovery. Returns the
 * count of truly-deleted files (output via out_deleted) and ALSO collects
 * mode-skipped files into out_mode_skipped (caller frees both).
 *
 * A stored file is classified as:
 *   - "deleted"      — `stat()` returns ENOENT or ENOTDIR. Its nodes will
 *                       be purged and its hash row dropped.
 *   - "mode-skipped" — `stat()` succeeds. The file exists on disk but the
 *                       current discovery pass didn't visit it (e.g. excluded
 *                       by FAST_SKIP_DIRS in fast/moderate mode). Its nodes
 *                       must be preserved AND its hash row must be carried
 *                       forward into the new DB so subsequent reindexes can
 *                       still see it as "known" rather than treating it as
 *                       new-or-deleted.
 *
 * Without this distinction, a fast-mode reindex after a full-mode index
 * would silently purge every file under `tools/`, `scripts/`, `bin/`,
 * `build/`, `docs/`, `__tests__/`, etc. — see task
 * claude-connectors/codebase-memory-index-repository-is-destructive-...
 * and the 2026-04-13 Skyline incident (packages/mcp/src/tools/ vanished
 * from a live graph mid-session).
 *
 * Mode-skipped hash preservation is the second half of the additive-merge
 * contract: dump_and_persist re-upserts these hash rows so the next reindex
 * can correctly detect a real on-disk deletion of a mode-skipped file (as
 * opposed to seeing it as "never existed" → noop → orphaned graph nodes).
 *
 * Fail-safe rules (preserve nodes on uncertainty):
 *   - repo_path NULL → log error and preserve everything (return 0
 *     deletions, empty mode_skipped). The caller contract is that
 *     repo_path is required; a NULL means a misconfigured pipeline,
 *     not a deletion signal.
 *   - snprintf truncation (combined path ≥ CBM_SZ_4K) → preserve. We can't
 *     reliably stat a truncated path. Treat as mode-skipped.
 *   - stat() errno != ENOENT/ENOTDIR (EACCES, EIO, ELOOP, transient NFS,
 *     etc.) → preserve. The file may exist; we just can't see it right now.
 *     Treat as mode-skipped.
 *
 * Note: we use stat() (not lstat()) on purpose. A symlink whose target was
 * deleted should be classified as deleted from the indexer's perspective
 * because the indexer follows symlinks during discovery — a stale symlink
 * has no source to parse. */
typedef struct {
    const char *repo_path;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    const cbm_test_absent_files_t *test;
#endif
} absent_check_t;

/* Is the file gone for sure? */
static bool absent_file_gone(void *context, const char *rel_path) {
    const absent_check_t *check = context;
    char abs_path[CBM_SZ_4K];
    int n = snprintf(abs_path, sizeof(abs_path), "%s/%s", check->repo_path, rel_path);
    if (n < 0 || n >= (int)sizeof(abs_path)) {
        cbm_log_warn("incremental.path_truncated", "rel_path", rel_path);
        return false;
    }
    int error = 0;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (check->test && check->test->probe_error) {
        error = check->test->probe_error(check->test->userdata, rel_path);
    }
#endif
    struct stat st;
    if (!error && stat(abs_path, &st) != 0) {
        error = errno;
    }
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (check->test && check->test->observe_probe) {
        check->test->observe_probe(check->test->userdata, rel_path, error);
    }
#endif
    if (error == ENOENT || error == ENOTDIR) {
        return true;
    }
    if (error) {
        cbm_log_warn("incremental.stat_uncertain", "rel_path", rel_path, "errno", itoa_buf(error));
    }
    return false;
}

/* incremental_absence.rs has the rule and makes the lists. */
static bool find_deleted_files(const char *repo_path, const cbm_file_info_t *files, int file_count,
                               const cbm_file_hash_t *stored, int stored_count,
                               cbm_absent_files_t *out) {
    *out = (cbm_absent_files_t){0};
    if (!repo_path) {
        cbm_log_error("incremental.err", "msg", "find_deleted_files_null_repo_path");
        return false;
    }
    absent_check_t check = {.repo_path = repo_path};
    bool complete = cbm_rust_find_absent_files(files, file_count, stored, stored_count,
                                               absent_file_gone, &check, out);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    int fail_after = atomic_exchange(&g_incr_test_fail_deleted_copy_after, -1);
    if (complete && fail_after >= 0 && out->deleted_count > fail_after) {
        atomic_store(&g_incr_test_deleted_copy_failed, true);
        complete = false;
    }
#endif
    if (!complete) {
        cbm_log_error("incremental.err", "msg", "find_deleted_files_oom");
    }
    return complete;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that incremental_absence.rs replaces, for comparison. */
static bool find_absent_files_c(const cbm_file_info_t *files, int file_count,
                                const cbm_file_hash_t *stored, int stored_count,
                                absent_check_t *check, cbm_absent_files_t *out) {
    CBMHashTable *current = cbm_ht_create((size_t)file_count * PAIR_LEN);
    out->deleted = malloc(((size_t)stored_count + SKIP_ONE) * sizeof(*out->deleted));
    out->kept = malloc(((size_t)stored_count + SKIP_ONE) * sizeof(*out->kept));
    if (!current || !out->deleted || !out->kept) {
        cbm_ht_free(current);
        return false;
    }
    for (int i = 0; i < file_count; i++) {
        cbm_ht_set(current, files[i].rel_path, (void *)&files[i]);
    }
    for (int i = 0; i < stored_count; i++) {
        const char *rel_path = stored[i].rel_path;
        if (semantic_manifest_is_virtual_path(rel_path) || cbm_ht_get(current, rel_path)) {
            continue;
        }
        if (absent_file_gone(check, rel_path)) {
            out->deleted[out->deleted_count++] = strdup(rel_path);
        } else {
            out->kept[out->kept_count++] = (cbm_file_hash_t){
                .rel_path = strdup(rel_path),
                .sha256 = stored[i].sha256 ? strdup(stored[i].sha256) : NULL,
                .mtime_ns = stored[i].mtime_ns,
                .size = stored[i].size,
            };
        }
    }
    cbm_ht_free(current);
    return true;
}

bool cbm_pipeline_test_find_absent_files(bool rust, const char *repo_path,
                                         const cbm_file_info_t *files, int file_count,
                                         const cbm_file_hash_t *stored, int stored_count,
                                         const cbm_test_absent_files_t *test,
                                         cbm_absent_files_t *out) {
    absent_check_t check = {.repo_path = repo_path, .test = test};
    *out = (cbm_absent_files_t){0};
    return rust ? cbm_rust_find_absent_files(files, file_count, stored, stored_count,
                                             absent_file_gone, &check, out)
                : find_absent_files_c(files, file_count, stored, stored_count, &check, out);
}
#endif

/* Free a mode_skipped array allocated by find_deleted_files. */
static void free_mode_skipped(cbm_file_hash_t *ms, int count) {
    if (!ms) {
        return;
    }
    for (int i = 0; i < count; i++) {
        free((void *)ms[i].rel_path);
        free((void *)ms[i].sha256);
    }
    free(ms);
}

static int incr_strcmp(const void *x, const void *y) {
    return strcmp(*(const char *const *)x, *(const char *const *)y);
}

/* Are the component Images this run built (pass_docker.c P4.2b: an Image
 * with a `component` property and a build edge in `gb`) exactly `before`
 * (sorted QNs)? */
static bool incr_image_components_equal(const cbm_gbuf_t *gb, const char *const *before, int nb,
                                        CBMArena *a) {
    const cbm_gbuf_node_t **nodes = NULL;
    int n = 0;
    if (cbm_gbuf_find_by_label(gb, "Image", &nodes, &n) != 0 || n == 0) {
        return nb == 0;
    }
    const char **now = cbm_arena_alloc(a, (size_t)n * sizeof(*now));
    if (!now) {
        return false;
    }
    int k = 0;
    for (int i = 0; i < n; i++) {
        const cbm_gbuf_edge_t **out = NULL;
        int ne = 0;
        if (nodes[i]->properties_json && strstr(nodes[i]->properties_json, "\"component\":") &&
            cbm_gbuf_find_edges_by_source_type(gb, nodes[i]->id, "DEPENDS_ON", &out, &ne) == 0 &&
            ne > 0) {
            now[k++] = nodes[i]->qualified_name;
        }
    }
    if (k != nb) {
        return false;
    }
    qsort((void *)now, (size_t)k, sizeof(*now), incr_strcmp);
    for (int i = 0; i < k; i++) {
        if (strcmp(now[i], before[i]) != 0) {
            return false;
        }
    }
    return true;
}

/* ── Registry seed visitor ────────────────────────────────────────── */

/* Labels the full-index definition pass seeds into the registry. Incremental
 * re-resolution must see the SAME symbol set, or it diverges from a clean full
 * reindex: seeding extra container nodes (File / Module / Folder / ...) lets a
 * type usage like `Word` resolve to the same-named Module node instead of the
 * Class node. Membership is defined once by cbm_label_is_registry_symbol
 * (helpers.c) — the same predicate pass_definitions.c / pass_parallel.c seed
 * through, so divergence is impossible by construction. */
static bool incr_label_is_registry_symbol(const char *label) {
    return cbm_label_is_registry_symbol(label);
}

/* Callback for cbm_gbuf_foreach_node: seed the registry with the existing
 * project's definition symbols so the resolver can match cross-file symbols
 * during incremental. Mirrors the full-index registry contents exactly so an
 * incremental re-resolve picks the same nodes a full reindex would -- including
 * a Python function's locals, which cbm_registry_add_lang keeps out of the
 * short-name index there too (nodes load ORDER BY id and a file's defs are
 * inserted parent first, so the enclosing function is seeded before its locals). */
/* Each symbol is seeded with its file's DETECTED language, exactly what the
 * full index recorded (pass_definitions.c / pass_parallel.c), so the cross-
 * language veto judges an incremental re-resolve the same way. Stored nodes carry no
 * language, so it comes from the current discovery (rel_path -> language);
 * synthetic LSP sources (<python-builtins>) map by their fixed path, which is
 * also why a builtin stub that outlives the last .py file stays Python. */
typedef struct {
    cbm_registry_t *registry;
    CBMHashTable *lang_by_path; /* rel_path -> (CBMLanguage + 1); keys borrowed */
    const char *project;        /* bounds Python function-local detection per file */
} registry_seed_t;

static void registry_visitor(const cbm_gbuf_node_t *node, void *userdata) {
    registry_seed_t *seed = (registry_seed_t *)userdata;
    if (!incr_label_is_registry_symbol(node->label)) {
        return;
    }
    /* A generated member stays out of the short-name index here as in the
     * full index (pass_definitions.c); its node carries the mark. */
    if (cbm_node_props_generated(node->properties_json)) {
        cbm_registry_add_qn_only(seed->registry, node->qualified_name, node->label);
        return;
    }
    CBMLanguage lang = cbm_registry_synthetic_path_language(node->file_path);
    if (lang == CBM_LANG_COUNT && seed->lang_by_path && node->file_path) {
        void *v = cbm_ht_get(seed->lang_by_path, node->file_path);
        if (v) {
            lang = (CBMLanguage)((uintptr_t)v - SKIP_ONE);
        }
    }
    /* Same per-file bound as the full index (pass_definitions.c). */
    size_t prefix_len = lang == CBM_LANG_PYTHON
                            ? cbm_pipeline_fqn_symbol_prefix_len(seed->project, node->file_path)
                            : 0;
    /* The full index's verdict (pass_definitions.c): the extractor's (stored
     * as is_test) OR its file rule on the node's file and the language the
     * full index extracted it with OR the test-double path rule. */
    bool is_test = cbm_node_is_test(node) || cbm_is_test_file(node->file_path, lang) ||
                   cbm_registry_test_double_path(node->file_path);
    cbm_registry_add_lang_in_module(seed->registry, node->name, node->qualified_name, node->label,
                                    lang, prefix_len, is_test);
    if (node->properties_json) {
        const char *mask = strstr(node->properties_json, "\"param_default_mask\":\"");
        const char *count = strstr(node->properties_json, "\"selector_param_count\":");
        if (mask && count) {
            mask += strlen("\"param_default_mask\":\"");
            count += strlen("\"selector_param_count\":");
            char *mask_end = NULL;
            char *count_end = NULL;
            unsigned long long defaults = strtoull(mask, &mask_end, CBM_HEX_BASE);
            unsigned long params = strtoul(count, &count_end, CBM_DECIMAL_BASE);
            if (mask_end == mask + CBM_SZ_16 && *mask_end == '"' && count_end != count &&
                params <= UINT8_MAX) {
                yyjson_doc *doc =
                    yyjson_read(node->properties_json, strlen(node->properties_json), 0);
                if (doc) {
                    const char *selector =
                        yyjson_get_str(yyjson_obj_get(yyjson_doc_get_root(doc), "call_selector"));
                    cbm_registry_set_swift_signature(seed->registry, node->qualified_name,
                                                     (uint64_t)defaults, (uint8_t)params, selector);
                    yyjson_doc_free(doc);
                }
            }
        }
    }
}

static void registry_shared_visitor(void *userdata, const char *qualified_name,
                                    const char *file_path) {
    registry_seed_t *seed = userdata;
    void *v = seed->lang_by_path ? cbm_ht_get(seed->lang_by_path, file_path) : NULL;
    if (v) {
        cbm_registry_note_language(seed->registry, qualified_name,
                                   (CBMLanguage)((uintptr_t)v - SKIP_ONE));
    }
}

/* Seed the registry from every registry symbol in the graph buffer, with
 * languages taken from the discovered files (see registry_visitor). A node
 * names one file; the store knows the others that define it. */
static bool registry_seed_from_gbuf(cbm_registry_t *registry, const cbm_gbuf_t *gbuf,
                                    cbm_store_t *store, const char *project,
                                    const cbm_file_info_t *files, int file_count) {
    registry_seed_t seed = {.registry = registry, .lang_by_path = NULL, .project = project};
    if (files && file_count > 0) {
        seed.lang_by_path = cbm_ht_create((size_t)file_count * PAIR_LEN);
    }
    if (seed.lang_by_path) {
        for (int i = 0; i < file_count; i++) {
            if (files[i].rel_path) {
                cbm_ht_set(seed.lang_by_path, files[i].rel_path,
                           (void *)((uintptr_t)files[i].language + SKIP_ONE));
            }
        }
    }
    cbm_gbuf_foreach_node(gbuf, registry_visitor, &seed);
    cbm_registry_mark_script_locals(registry, gbuf);
    bool ok = cbm_delta_shared_definitions(store, project, registry_shared_visitor, &seed);
    if (seed.lang_by_path) {
        cbm_ht_free(seed.lang_by_path);
    }
    return ok;
}

static void free_incremental_result_cache(CBMFileResult **cache, int count) {
    if (!cache) {
        return;
    }
    for (int i = 0; i < count; i++) {
        cbm_free_result(cache[i]);
    }
    free(cache);
}

/* ── Closure repair (reverse-dependency incremental) ─────────────
 *
 * Routing model: the semantic manifest names WHAT changed; the previous
 * generation's graph names WHO consumed it. A body edit leaves a file's
 * persisted LSP surface byte-identical, so only the file itself is
 * recomputed; a surface change pulls in exactly the files with edges into
 * it. Per-file extraction is a pure function of file content, so an
 * unchanged dependent can never be surface-changed in turn — the closure is
 * structurally depth-1 and needs no fixpoint. Every uncertain case declines
 * to a FULL rebuild: new files, added definition names (yesterday's graph
 * cannot know tomorrow's referencers), virtual/config manifest entries,
 * missing or unreadable surface rows, dependents outside discovery, or a
 * closure above the budget. Declining is never wrong — it is exactly
 * today's behaviour. */

enum {
    CLOSURE_BUDGET_PERCENT = 30,
    /* A percentage-only budget starves small repositories (1 changed file in
     * a 3-file project is 33%). Closures at or under this absolute size are
     * always worth attempting; the percentage governs at scale, where it is
     * the honest signal that a rebuild costs less than a repair. */
    CLOSURE_BUDGET_FLOOR_FILES = 8,
    CLOSURE_SHARED_DEFS_MAX = 1000000,
    /* Variant partners of partners: real chains are one step (a header and
     * its source, a set of Go build-tagged files); a longer one declines. */
    CLOSURE_VARIANT_ROUNDS_MAX = 8,
};

/* The definitions of one file, inside a larger array. */
typedef struct {
    const char *path;
    const CBMLSPDef *defs;
    int count;
} closure_file_defs_t;

typedef struct {
    /* The files of this run, in the order a full build reads them. */
    const cbm_file_info_t *files;
    int file_count;
    closure_file_defs_t *base_files;
    int base_file_count;
    /* Deserialized surfaces of the files NOT being re-parsed, registered
     * into the cross registries exactly as a full build would register
     * their fresh parses. Strings live in `arena`. */
    CBMLSPDef *base_defs;
    int base_def_count;
    CBMArena arena;
    /* Filled by execute_incremental_files: the re-parsed files' new surface rows
     * (heap; ownership passes to the publish merge) and the module strings
     * resolve borrowed (freed after publish). */
    cbm_lsp_surface_row_t *fresh_rows;
    int fresh_count;
    char **def_modules;
    int def_module_count;
    /* Parallel rehydration: per-worker arenas owning the deserialized
     * def strings. The resolvers and the patch borrow those strings, so
     * the arenas live exactly as long as cr.arena itself. */
    CBMArena *rehydrate_arenas;
    int rehydrate_arena_count;
    /* The Rust modules of the files that this run does not read, then of all. */
    cbm_rust_modules_t *rust_modules;
} closure_resolve_t;

typedef struct {
    cbm_file_info_t *files; /* heap array; entries borrow strings from the
                             * caller's discovery array */
    int count;
    int n_changed;
    int n_dependents;
    bool git_only; /* no file changed, only the commit or the branch */
    int fatal_rc; /* configured probe failures cannot decline to a full retry */
    cbm_lsp_surface_row_t *stored_rows; /* whole previous generation */
    int stored_count;
    /* The previous generation's doc_link_unresolved rows: carried forward for
     * the files the repair does not re-extract. */
    cbm_doc_link_row_t *doc_rows;
    int doc_row_count;
} closure_plan_t;

static void closure_plan_free(closure_plan_t *plan) {
    free(plan->files);
    cbm_store_free_lsp_surfaces(plan->stored_rows, plan->stored_count);
    cbm_store_free_doc_links(plan->doc_rows, plan->doc_row_count);
    memset(plan, 0, sizeof(*plan));
}

/* Add a heap copy of `name` to a heap-keyed name set (value = key; released
 * by surface_name_set_free). No-op when present; false when the copy could
 * not be made. */
static bool surface_name_set_put(CBMHashTable *set, const char *name) {
    if (!name[0] || cbm_ht_get(set, name)) {
        return true;
    }
    char *copy = strdup(name);
    if (!copy) {
        return false;
    }
    cbm_ht_set(set, copy, copy);
    return true;
}

static void surface_name_free_visitor(const char *key, void *value, void *userdata) {
    (void)key;
    (void)userdata;
    free(value); /* value IS the heap key copy */
}

static void surface_name_set_free(CBMHashTable *set) {
    if (!set) {
        return;
    }
    cbm_ht_foreach(set, surface_name_free_visitor, NULL);
    cbm_ht_free(set);
}

/* ── Doc-link closure rules ───────────────────────────────────────
 *
 * MENTIONS edges are owned by their source file like CALLS: a re-extracted
 * file rewrites its own edges and doc_link_unresolved rows, and the files
 * with edges INTO a changed file are dependents. What the edge set cannot
 * see is decided by the language's resolver hooks (doc_links.h), never here:
 *   - a scope input (a file without a scope of its own that sets the scope of
 *     a language's files; no language has one today): a change declines to
 *     FULL;
 *   - a scope delta ("dl" surface key) the language calls GLOBAL can re-route
 *     or re-classify references in files with no edge into the changed file:
 *     FULL, exactly like an added name. A deleted file with a scope is GLOBAL.
 *     C#'s MSBuild project files come in here: each has a scope blob, and any
 *     change to it is GLOBAL (it sets the global usings of a whole project).
 *     The blob names no linked source files, so any change of a project file
 *     that has or had such an element is GLOBAL too;
 *   - a REMOVED name can make another file's unresolved reference resolve (an
 *     overload group shrinks) or change its reason: the files whose rows
 *     mention it re-resolve with the closure;
 *   - an unresolved `path::member` row (missing, ambiguous) depends on the
 *     member's file as a whole, its text included (a member the file writes
 *     without a definition is no missing member, markdown_doc_links.rs) and
 *     the size of a same-named group: the files whose such rows name a changed
 *     or deleted file, by its base name, re-resolve with the closure. */

/* Add s[0..n) to a heap-keyed name set. false when it cannot be recorded (too
 * long for a key, or out of memory): callers fail closed. */
static bool name_set_add_n(CBMHashTable *set, const char *s, size_t n) {
    char key[CBM_SZ_1K];
    if (n >= sizeof(key)) {
        return false;
    }
    memcpy(key, s, n);
    key[n] = '\0';
    return surface_name_set_put(set, key);
}

/* The "dl" scope of a surface JSON (a CBM_MEM_CLASS_OTHER block; NULL when it
 * has none). false when the row's scope cannot be read: the caller declines. */
static bool surface_dl_scope(const char *defs_json, char **out) {
    return cbm_doclinks_scope_from_surface_json(defs_json, out) == 0;
}

/* cbm_doclink_name_fn over a heap-keyed name set. */
static bool removed_name_put(void *ud, const char *name, size_t len) {
    return name_set_add_n((CBMHashTable *)ud, name, len);
}

/* Does this surface JSON (or NULL) belong to a C# project file with an element that can
 * link source files or name an SDK? (csharp_doc_links/units/links.rs) */
extern bool mori_cs_project_may_link(const char *defs_json);

/* Whether the change of the "dl" scope reaches only files that use this one or a name
 * that goes to `put`. fresh_json is NULL for a deleted file. */
bool cbm_closure_scope_is_local(const char *stored_json, const char *fresh_json,
                                cbm_doclink_name_fn put, void *removed) {
    char *stored_dl = NULL;
    char *fresh_dl = NULL;
    bool local =
        surface_dl_scope(stored_json, &stored_dl) &&
        (!fresh_json || surface_dl_scope(fresh_json, &fresh_dl)) &&
        cbm_doclinks_scope_delta(stored_dl, fresh_dl, put, removed) == CBM_DOCLINK_DELTA_LOCAL;
    cbm_free(CBM_MEM_CLASS_OTHER, stored_dl);
    cbm_free(CBM_MEM_CLASS_OTHER, fresh_dl);
    return local;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The doc-link view of one changed (fresh_json set) or deleted (fresh_json
 * NULL) file: the names it no longer declares go to `removed`. false when the
 * change cannot be repaired file by file (the rules above) or the stored data
 * cannot be read -- either way the caller declines. */
static bool doc_scope_repairable(const char *stored_json, const char *fresh_json,
                                 CBMHashTable *removed) {
    char *stored_dl = NULL;
    char *fresh_dl = NULL;
    bool ok = surface_dl_scope(stored_json, &stored_dl) &&
              (!fresh_json || surface_dl_scope(fresh_json, &fresh_dl)) &&
              cbm_doclinks_scope_delta(stored_dl, fresh_dl, removed_name_put, removed) ==
                  CBM_DOCLINK_DELTA_LOCAL &&
              !mori_cs_project_may_link(stored_json) && !mori_cs_project_may_link(fresh_json) &&
              cbm_rust_surface_removed_names(stored_json, fresh_json, removed_name_put, removed);
    cbm_free(CBM_MEM_CLASS_OTHER, stored_dl);
    cbm_free(CBM_MEM_CLASS_OTHER, fresh_dl);
    return ok;
}
#endif

/* A file to read again. The key is borrowed from its row. */
static void doc_row_put(void *out_paths, const char *rel) {
    if (!cbm_ht_get(out_paths, rel)) {
        cbm_ht_set(out_paths, rel, (void *)rel);
    }
}

static bool doc_row_has_name(const void *removed, const char *name) {
    return cbm_ht_get(removed, name) != NULL;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* Short names a surface JSON defines ("lsp"[].sn plus "reg"[].n), as a
 * heap-keyed set. Returns NULL on parse failure — callers decline to FULL. */
static CBMHashTable *surface_name_set(const char *defs_json) {
    yyjson_doc *doc = yyjson_read(defs_json, strlen(defs_json), 0);
    if (!doc) {
        return NULL;
    }
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *lsp = root ? yyjson_obj_get(root, "lsp") : NULL;
    yyjson_val *reg = root ? yyjson_obj_get(root, "reg") : NULL;
    CBMHashTable *set = cbm_ht_create(CBM_SZ_64);
    if (!set) {
        yyjson_doc_free(doc);
        return NULL;
    }
    const char *arr_keys[] = {"sn", "n"};
    yyjson_val *arrs[] = {lsp, reg};
    for (int a = 0; a < 2; a++) {
        if (!arrs[a] || !yyjson_is_arr(arrs[a])) {
            continue;
        }
        size_t idx, max;
        yyjson_val *item;
        yyjson_arr_foreach(arrs[a], idx, max, item) {
            const char *name = yyjson_get_str(yyjson_obj_get(item, arr_keys[a]));
            if (name) {
                (void)surface_name_set_put(set, name);
            }
        }
    }
    yyjson_doc_free(doc);
    return set;
}

typedef struct {
    CBMHashTable *stored_set;
    bool added;
} surface_added_check_t;

static void surface_added_visitor(const char *key, void *value, void *userdata) {
    (void)value;
    surface_added_check_t *check = (surface_added_check_t *)userdata;
    if (!check->added && !cbm_ht_get(check->stored_set, key)) {
        check->added = true;
    }
}

/* Does `fresh_json` define any short name absent from `stored_json`? An
 * added name can re-route references in files that have NO edge into this
 * file yet (call-the-helper-you-just-wrote, shadowing), which the
 * edge-derived dependent set cannot see — those cases go to FULL. */
static int surface_added_names(const char *stored_json, const char *fresh_json, bool *out_added) {
    *out_added = true; /* fail closed */
    CBMHashTable *stored_set = surface_name_set(stored_json);
    CBMHashTable *fresh_set = surface_name_set(fresh_json);
    int rc = (stored_set && fresh_set) ? 0 : -1;
    if (rc == 0) {
        surface_added_check_t check = {.stored_set = stored_set, .added = false};
        cbm_ht_foreach(fresh_set, surface_added_visitor, &check);
        *out_added = check.added;
    }
    surface_name_set_free(stored_set);
    surface_name_set_free(fresh_set);
    return rc;
}

typedef struct {
    CBMHashTable *fresh;
    CBMHashTable *removed;
    bool failed;
} removed_walk_t;

static void removed_name_visitor(const char *key, void *value, void *userdata) {
    (void)value;
    removed_walk_t *walk = (removed_walk_t *)userdata;
    if ((!walk->fresh || !cbm_ht_get(walk->fresh, key)) &&
        !name_set_add_n(walk->removed, key, strlen(key))) {
        walk->failed = true;
    }
}

/* Short names of `stored_json` absent from `fresh_json` (all of them when
 * fresh_json is NULL: a deleted file). */
static int surface_removed_names(const char *stored_json, const char *fresh_json,
                                 CBMHashTable *removed) {
    CBMHashTable *stored_set = surface_name_set(stored_json);
    CBMHashTable *fresh_set = fresh_json ? surface_name_set(fresh_json) : NULL;
    if (!stored_set || (fresh_json && !fresh_set)) {
        surface_name_set_free(stored_set);
        surface_name_set_free(fresh_set);
        return CBM_NOT_FOUND;
    }
    removed_walk_t walk = {.fresh = fresh_set, .removed = removed, .failed = false};
    cbm_ht_foreach(stored_set, removed_name_visitor, &walk);
    surface_name_set_free(stored_set);
    surface_name_set_free(fresh_set);
    return walk.failed ? CBM_NOT_FOUND : 0;
}

/* Files whose unresolved doc-link rows mention a removed name as an
 * identifier token. Keys are borrowed from `rows`. */
/* A byte of an identifier as the resolvers read one: a letter, a digit, '_',
 * and every byte of a multi-byte character (csharp_doc_links identifier). */
static bool doc_row_ident_byte(unsigned char c) {
    return isalnum(c) || c == '_' || c >= CBM_SZ_128;
}

/* True when the identifier raw[0, n) is one of the removed names -- of any
 * length. When memory runs out the answer is yes: re-resolving a file that
 * did not need it costs time, keeping a stale row costs correctness. */
static bool doc_row_token_removed(const CBMHashTable *removed, const char *s, size_t n) {
    char small[CBM_SZ_512];
    char *tok = n < sizeof(small) ? small : (char *)cbm_alloc(CBM_MEM_CLASS_OTHER, n + SKIP_ONE);
    if (!tok) {
        return true;
    }
    memcpy(tok, s, n);
    tok[n] = '\0';
    bool hit = cbm_ht_get(removed, tok) != NULL;
    if (tok != small) {
        cbm_free(CBM_MEM_CLASS_OTHER, tok);
    }
    return hit;
}

static void doc_row_name_dependents(const cbm_doc_link_row_t *rows, int n,
                                    const CBMHashTable *removed, CBMHashTable *out_paths) {
    if (!removed || cbm_ht_count(removed) == 0) {
        return;
    }
    for (int i = 0; i < n; i++) {
        const char *raw = rows[i].raw;
        const char *rel = rows[i].rel_path;
        if (!raw || !rel || !rel[0] || cbm_ht_get(out_paths, rel)) {
            continue;
        }
        for (const char *p = raw; *p;) {
            while (*p && !doc_row_ident_byte((unsigned char)*p)) {
                p++;
            }
            const char *s = p;
            while (*p && doc_row_ident_byte((unsigned char)*p)) {
                p++;
            }
            size_t tl = (size_t)(p - s);
            if (tl > 0 && doc_row_token_removed(removed, s, tl)) {
                cbm_ht_set(out_paths, rel, (void *)rel);
                break;
            }
        }
    }
}

/* Does the Markdown member lookup give this unresolved reason (markdown_doc_links.rs)? */
static bool doc_row_member_reason(const char *reason) {
    return reason && (strcmp(reason, "missing") == 0 || strcmp(reason, "ambiguous") == 0);
}

/* Files whose unresolved `path::member` rows name a member of one of `paths`
 * (the changed and deleted files), and no edge leads from such a row to the
 * file: a body edit can write or drop a missing member's name without
 * changing a definition, and a same-named group can shrink to one without
 * removing its name. Matched by the base name before "::", since a
 * reference may be written relative to the document or to the root. When
 * memory runs out every such row's file is added: re-resolving a file that did
 * not need it costs time, keeping a stale row costs correctness. Keys are
 * borrowed from `rows`. */
static void doc_row_member_dependents(const cbm_doc_link_row_t *rows, int n, char *const *paths,
                                      int npaths, CBMHashTable *out_paths) {
    if (npaths <= 0) {
        return;
    }
    CBMHashTable *bases = cbm_ht_create(CBM_SZ_64); /* NULL: fail closed, every member row */
    for (int i = 0; bases && i < npaths; i++) {
        const char *slash = strrchr(paths[i], '/');
        const char *base = slash ? slash + SKIP_ONE : paths[i];
        cbm_ht_set(bases, base, (void *)base); /* borrowed from `paths` */
    }
    for (int i = 0; i < n; i++) {
        const char *raw = rows[i].raw;
        const char *rel = rows[i].rel_path;
        const char *sep = raw ? strstr(raw, "::") : NULL;
        if (!sep || !rel || !rel[0] || !doc_row_member_reason(rows[i].reason) ||
            cbm_ht_get(out_paths, rel)) {
            continue;
        }
        const char *base = sep;
        while (base > raw && base[-1] != '/') {
            base--;
        }
        char key[CBM_SZ_512];
        size_t bl = (size_t)(sep - base);
        bool hit = !bases || bl >= sizeof(key);
        if (!hit && bl > 0) {
            memcpy(key, base, bl);
            key[bl] = '\0';
            hit = cbm_ht_get(bases, key) != NULL;
        }
        if (hit) {
            cbm_ht_set(out_paths, rel, (void *)rel);
        }
    }
    cbm_ht_free(bases);
}

/* The rules of changed_names.rs in Rust or in C, for comparison. */
int cbm_pipeline_test_surface_names(bool rust, const char *stored, const char *fresh,
                                    CBMHashTable *removed) {
    bool added = false;
    int adds = CBM_NOT_FOUND;
    if (rust) {
        adds = fresh ? cbm_rust_surface_adds_names(stored, fresh) : 0;
    } else if (!fresh || surface_added_names(stored, fresh, &added) == 0) {
        adds = added;
    }
    bool ok = rust ? cbm_rust_surface_removed_names(stored, fresh, removed_name_put, removed)
                   : surface_removed_names(stored, fresh, removed) == 0;
    return ok ? adds : CBM_NOT_FOUND;
}

void cbm_pipeline_test_names_free(CBMHashTable *names) {
    surface_name_set_free(names);
}

void cbm_pipeline_test_doc_rows(bool rust, const cbm_doc_link_row_t *rows, int count,
                                const CBMHashTable *removed, char *const *paths, int path_count,
                                CBMHashTable *of_names, CBMHashTable *of_members) {
    if (rust) {
        cbm_rust_doc_rows_of_names(rows, count, doc_row_has_name, removed, doc_row_put, of_names);
        cbm_rust_doc_rows_of_members(rows, count, (const char *const *)paths, path_count,
                                     doc_row_put, of_members);
    } else {
        doc_row_name_dependents(rows, count, removed, of_names);
        doc_row_member_dependents(rows, count, paths, path_count, of_members);
    }
}
#endif

typedef struct {
    cbm_pipeline_ctx_t *ctx;
    cbm_file_info_t *files;
    int count;
    closure_resolve_t *closure;
    const char *project;
    int workers;
    CBMFileResult **cache;
    bool owns_cache;
    _Atomic int64_t shared_ids;
    struct timespec started;

    CBMLSPDef *all_defs;
    int all_def_count;
    char **def_modules;
    CBMModuleDefIndex *module_def_index;
    CBMCrossLspRegistries cross_registries;
    bool shared_registries;
    CBMArena legacy_cross_arena;
    bool legacy_cross_arena_live;
} incremental_file_run_t;

/* Keep this order aligned with the Rust driver's Phase enum. */
typedef enum {
    INCR_EXTRACT,
    INCR_REGISTRY,
    INCR_RESOLVE,
    INCR_DEFINITIONS,
    INCR_CROSS_FILE,
    INCR_CALLS,
    INCR_USAGES,
    INCR_SEMANTIC,
    INCR_DOC_LINKS,
    INCR_TESTS,
    INCR_DECORATOR_TAGS,
    INCR_CONFIGLINK,
    INCR_OPERATOR,
    INCR_PROJECT_DOC_LINKS,
    INCR_SIMILARITY,
    INCR_SEMANTIC_EDGES,
    INCR_IMPORTANCE,
} incremental_file_phase_t;

_Static_assert(INCR_EXTRACT == 0, "Rust incremental phase ABI");
_Static_assert(INCR_REGISTRY == 1, "Rust incremental phase ABI");
_Static_assert(INCR_RESOLVE == 2, "Rust incremental phase ABI");
_Static_assert(INCR_DEFINITIONS == 3, "Rust incremental phase ABI");
_Static_assert(INCR_CROSS_FILE == 4, "Rust incremental phase ABI");
_Static_assert(INCR_CALLS == 5, "Rust incremental phase ABI");
_Static_assert(INCR_USAGES == 6, "Rust incremental phase ABI");
_Static_assert(INCR_SEMANTIC == 7, "Rust incremental phase ABI");
_Static_assert(INCR_DOC_LINKS == 8, "Rust incremental phase ABI");
_Static_assert(INCR_TESTS == 9, "Rust incremental phase ABI");
_Static_assert(INCR_DECORATOR_TAGS == 10, "Rust incremental phase ABI");
_Static_assert(INCR_CONFIGLINK == 11, "Rust incremental phase ABI");
_Static_assert(INCR_OPERATOR == 12, "Rust incremental phase ABI");
_Static_assert(INCR_PROJECT_DOC_LINKS == 13, "Rust incremental phase ABI");
_Static_assert(INCR_SIMILARITY == 14, "Rust incremental phase ABI");
_Static_assert(INCR_SEMANTIC_EDGES == 15, "Rust incremental phase ABI");
_Static_assert(INCR_IMPORTANCE == 16, "Rust incremental phase ABI");

typedef struct {
    int (*begin)(incremental_file_run_t *, int, bool);
    int (*step)(incremental_file_run_t *, incremental_file_phase_t);
    int (*check_cancelled)(incremental_file_run_t *);
    void (*log_timing)(incremental_file_run_t *, incremental_file_phase_t);
    void (*sync_ids)(incremental_file_run_t *);
    void (*pass_registry_ids)(incremental_file_run_t *);
    bool (*needs_cross_file)(const incremental_file_run_t *);
    bool (*doc_candidates_enabled)(const incremental_file_run_t *);
    void (*finish)(incremental_file_run_t *, bool);
} incremental_file_ops_t;

extern int cbm_rust_incremental_execute(incremental_file_run_t *run,
                                        const incremental_file_ops_t *ops, int count, int workers,
                                        bool closure_repair);

extern int cbm_rust_incremental_postpasses(incremental_file_run_t *run,
                                           const incremental_file_ops_t *ops, bool moderate_or_full,
                                           bool score_importance, int cancelled);

static int incr_file_run_begin(incremental_file_run_t *run, int workers, bool parallel) {
    run->workers = workers;
    if (parallel) {
        cbm_log_info("incremental.mode", "mode", "parallel", "workers", itoa_buf(workers),
                     "changed", itoa_buf(run->count));
        atomic_init(&run->shared_ids, cbm_gbuf_next_id(run->ctx->gbuf));
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
        if (incr_test_take_result_cache_alloc_failure()) {
            cbm_log_error("incremental.err", "phase", "result_cache_alloc");
            return CBM_NOT_FOUND;
        }
#endif
    } else {
        cbm_log_info("incremental.mode", "mode", "sequential", "changed", itoa_buf(run->count));
        run->cache = run->ctx->result_cache;
        if (run->cache || run->count <= 0) {
            return 0;
        }
    }

    run->cache = calloc((size_t)run->count, sizeof(*run->cache));
    if (!run->cache) {
        cbm_log_error("incremental.err", "phase", "result_cache_alloc");
        return CBM_NOT_FOUND;
    }
    if (!parallel) {
        /* Keep transformed results available for the sequential passes, which
         * cannot extract directly from inputs such as ObjectScript export XML. */
        run->ctx->result_cache = run->cache;
        run->owns_cache = true;
    }
    return 0;
}

/* One registry for each language that `files` hold. */
static void incr_build_shared_registries(CBMCrossLspRegistries *out, CBMArena *arena,
                                         const cbm_file_info_t *files, int file_count,
                                         CBMLSPDef *defs, int def_count) {
    for (int i = 0; i < file_count; i++) {
        switch (files[i].language) {
        case CBM_LANG_GO:
            if (!out->go) {
                out->go = cbm_go_build_cross_registry(arena, defs, def_count);
            }
            break;
        case CBM_LANG_PYTHON:
            if (!out->python) {
                out->python = cbm_py_build_cross_registry(arena, defs, def_count);
            }
            break;
        case CBM_LANG_C:
        case CBM_LANG_CPP:
        case CBM_LANG_CUDA:
            if (!out->c) {
                out->c = cbm_c_build_cross_registry(arena, defs, def_count);
            }
            break;
        case CBM_LANG_CSHARP:
            if (!out->cs) {
                out->cs = cbm_cs_build_cross_registry(arena, defs, def_count);
            }
            break;
        case CBM_LANG_JAVASCRIPT:
        case CBM_LANG_TYPESCRIPT:
        case CBM_LANG_TSX:
            if (!out->ts) {
                out->ts = cbm_ts_build_cross_registry(arena, defs, def_count);
            }
            break;
        case CBM_LANG_JAVA:
            if (!out->java) {
                out->java = cbm_java_build_cross_registry(arena, defs, def_count);
            }
            break;
        default:
            break;
        }
    }
}

extern int cbm_rust_definition_order(const cbm_file_info_t *files, int file_count,
                                     const closure_file_defs_t *parts, int part_count, int *order);

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that definition_order.rs replaces, for comparison. */
static int definition_order_in_c(const cbm_file_info_t *files, int file_count,
                                 const closure_file_defs_t *parts, int part_count, int *order) {
    CBMHashTable *by_path = cbm_ht_create((size_t)part_count * PAIR_LEN + CBM_SZ_64);
    bool *used = calloc((size_t)part_count + 1, sizeof(*used));
    int len = by_path && used ? 0 : -1;
    for (int i = 0; len == 0 && i < part_count; i++) {
        cbm_ht_set(by_path, parts[i].path, (void *)&parts[i]);
    }
    for (int i = 0; len >= 0 && i < file_count + part_count; i++) {
        /* A stored file that this run does not list comes last. */
        const closure_file_defs_t *part =
            i < file_count ? cbm_ht_get(by_path, files[i].rel_path) : &parts[i - file_count];
        if (part && part->count > 0 && !used[part - parts]) {
            used[part - parts] = true;
            order[len++] = (int)(part - parts);
        }
    }
    cbm_ht_free(by_path);
    free(used);
    return len;
}

/* `parts` are paths with their number of definitions. Returns the length of `order`. */
int cbm_pipeline_test_definition_order(bool rust, const cbm_file_info_t *files, int file_count,
                                       const char *const *paths, const int *counts, int part_count,
                                       int *order) {
    closure_file_defs_t *parts = calloc((size_t)part_count + 1, sizeof(*parts));
    for (int i = 0; parts && i < part_count; i++) {
        parts[i] = (closure_file_defs_t){paths[i], NULL, counts[i]};
    }
    int len = !parts ? -1
              : rust ? cbm_rust_definition_order(files, file_count, parts, part_count, order)
                     : definition_order_in_c(files, file_count, parts, part_count, order);
    free(parts);
    return len;
}
#endif

/* Stored and fresh definitions in the file order of a full build
 * (definition_order.rs). */
static CBMLSPDef *closure_join_defs(closure_resolve_t *cr, const cbm_file_info_t *files, int count,
                                    const CBMLSPDef *fresh, const int *starts, int total) {
    int n = cr->base_file_count + count;
    CBMLSPDef *out = cbm_arena_alloc(&cr->arena, (size_t)total * sizeof(*out));
    closure_file_defs_t *parts = calloc((size_t)n + 1, sizeof(*parts));
    int *order = calloc((size_t)n + 1, sizeof(*order));
    if (!out || !parts || !order) {
        out = NULL;
        goto done;
    }
    for (int i = 0; i < n; i++) {
        int f = i - cr->base_file_count;
        parts[i] = f < 0 ? cr->base_files[i]
                         : (closure_file_defs_t){files[f].rel_path, fresh + starts[f],
                                                 starts[f + 1] - starts[f]};
    }
    int used = cbm_rust_definition_order(cr->files, cr->file_count, parts, n, order);
    for (int i = 0, len = 0; i < used; i++) {
        const closure_file_defs_t *part = &parts[order[i]];
        memcpy(out + len, part->defs, (size_t)part->count * sizeof(*out));
        len += part->count;
    }
done:
    free(order);
    free(parts);
    return out;
}

static int incr_prepare_cross_file(incremental_file_run_t *run) {
    cbm_pipeline_ctx_t *ctx = run->ctx;
    cbm_file_info_t *changed_files = run->files;
    int ci = run->count;
    closure_resolve_t *closure = run->closure;
    CBMFileResult **cache = run->cache;
    CBMLSPDef *all_defs = NULL;
    int all_def_count = 0;
    char **def_modules = NULL;
    CBMModuleDefIndex *module_def_index = NULL;
    int rc = 0;
    bool owner_walk_required = atomic_load(&ctx->test_definition_owners_seen) != 0;
    char cross_disabled[CBM_SZ_16];
    if (owner_walk_required && cbm_safe_getenv("CBM_DISABLE_LSP_CROSS", cross_disabled,
                                               sizeof(cross_disabled), NULL) != NULL) {
        atomic_store(&ctx->test_declarations_failed, 1);
        rc = CBM_PIPELINE_ABORT_PRESERVE_DB;
        goto prepared;
    }
    if (closure) {
        /* Fresh surfaces for the re-parsed files, from the same collect
         * path a full build uses; then registries over stored + fresh. */
        def_modules = cbm_pipeline_test_force_def_modules_null(ctx)
                          ? NULL
                          : (char **)calloc((size_t)ci, sizeof(char *));
        int *def_starts = (int *)cbm_calloc(CBM_MEM_CLASS_EXTRACT, ((size_t)ci + 1) * sizeof(int));
        int fresh_count = 0;
        CBMLSPDef *fresh_defs =
            def_modules && def_starts
                ? cbm_pxc_collect_all_defs(ctx, &closure->arena, cache, changed_files, ci,
                                           ctx->project_name, def_modules, &fresh_count, def_starts)
                : NULL;
        if (fresh_count < 0 || (owner_walk_required && (!fresh_defs || fresh_count <= 0))) {
            /* Do not substitute the previous generation's definitions for
             * configured owners that failed fresh preparation. */
            cbm_free(CBM_MEM_CLASS_EXTRACT, def_starts);
            free(fresh_defs);
            closure->def_modules = def_modules;
            closure->def_module_count = def_modules ? ci : 0;
            def_modules = NULL;
            atomic_store(&ctx->test_declarations_failed, 1);
            rc = CBM_PIPELINE_ABORT_PRESERVE_DB;
            goto prepared;
        }
        if ((fresh_defs || fresh_count == 0) && def_starts &&
            cbm_lsp_surface_build_rows(ctx, ctx->project_name, cache, changed_files, ci, fresh_defs,
                                       def_starts, &closure->fresh_rows,
                                       &closure->fresh_count) != 0) {
            closure->fresh_rows = NULL;
            closure->fresh_count = 0;
        }
        if (closure->rust_modules) {
            for (int i = 0; i < closure->fresh_count; i++) {
                cbm_lsp_surface_add_rust_modules(closure->rust_modules, &closure->fresh_rows[i]);
            }
            mori_rust_modules_link(closure->rust_modules);
            ctx->rust_modules = closure->rust_modules;
        }
        all_def_count = closure->base_def_count + fresh_count;
        if (all_def_count > 0) {
            all_defs = closure_join_defs(closure, changed_files, fresh_count > 0 ? ci : 0,
                                         fresh_defs, def_starts, all_def_count);
        }
        cbm_free(CBM_MEM_CLASS_EXTRACT, def_starts);
        if (all_defs) {
            mori_kotlin_resolve_types(&closure->arena, all_defs, all_def_count);
            cbm_pxc_mark_kotlin_members(all_defs, all_def_count);
            module_def_index = cbm_pxc_build_module_def_index(all_defs, all_def_count);
            /* The shared registries of the languages at hand, as a full build
             * resolves with them. The per-file fallback registers only the
             * modules a file imports by name, and finds less.
             * shortcut: a small repair of a very large corpus still takes the
             * fallback, because the build costs minutes there; narrow the
             * registry by reachable modules if that needs to be exact. */
            if (ci > CLOSURE_BUDGET_FLOOR_FILES || all_def_count <= CLOSURE_SHARED_DEFS_MAX) {
                CBMArena *xa = &closure->arena;
                run->cross_registries.cs_usings =
                    cbm_doclinks_cs_global_usings(ctx, changed_files, ci, cache);
                cbm_pxc_add_cs_global_usings(run->cross_registries.cs_usings, xa, all_defs,
                                             all_def_count);
                incr_build_shared_registries(&run->cross_registries, xa, changed_files, ci,
                                             all_defs, all_def_count);
                run->shared_registries = true;
            }
        } else {
            all_def_count = 0;
        }
        free(fresh_defs);
        /* The resolve workers borrow def_modules strings; ownership moves
         * to the closure ctx so they outlive resolve + calls. */
        closure->def_modules = def_modules;
        closure->def_module_count = def_modules ? ci : 0;
        def_modules = NULL;
        cbm_log_info("incremental.closure_registries", "base", itoa_buf(closure->base_def_count),
                     "fresh", itoa_buf(fresh_count), "elapsed_ms",
                     itoa_buf((int)elapsed_ms(run->started)));
    } else if (owner_walk_required) {
        /* The legacy route formerly passed no cross inputs. Prepare its
         * changed-file definitions with the same helper as the full path;
         * CALLS resolution still uses the loaded project-wide registry.
         * Only configured owners require this additional cross walk. */
        cbm_arena_init(&run->legacy_cross_arena);
        run->legacy_cross_arena_live = true;
        def_modules = cbm_arena_alloc(&run->legacy_cross_arena, (size_t)ci * sizeof(*def_modules));
        if (def_modules) {
            memset(def_modules, 0, (size_t)ci * sizeof(*def_modules));
            all_defs =
                cbm_pxc_collect_all_defs(ctx, &run->legacy_cross_arena, cache, changed_files, ci,
                                         ctx->project_name, def_modules, &all_def_count, NULL);
        }
        if (!all_defs || all_def_count <= 0) {
            atomic_store(&ctx->test_declarations_failed, 1);
            rc = CBM_PIPELINE_ABORT_PRESERVE_DB;
            goto prepared;
        }
        mori_kotlin_resolve_types(&run->legacy_cross_arena, all_defs, all_def_count);
        module_def_index = cbm_pxc_build_module_def_index(all_defs, all_def_count);
    }

prepared:
    run->all_defs = all_defs;
    run->all_def_count = all_def_count;
    run->def_modules = def_modules;
    run->module_def_index = module_def_index;
    return rc;
}

static int incr_run_parallel_resolve(incremental_file_run_t *run) {
    int rc = incr_prepare_cross_file(run);
    if (rc == 0) {
        cbm_clock_gettime(CLOCK_MONOTONIC, &run->started);
        cbm_doclinks_begin(run->ctx, run->files, run->count, run->cache);
        rc = cbm_parallel_resolve(run->ctx, run->files, run->count, run->cache, &run->shared_ids,
                                  run->workers, run->all_defs, run->all_def_count,
                                  run->closure ? run->closure->def_modules : run->def_modules,
                                  run->module_def_index,
                                  run->shared_registries ? &run->cross_registries : NULL);
        cbm_doclinks_end(run->ctx);
    }
    run->ctx->rust_modules = NULL;
    cbm_doclinks_free(run->cross_registries.cs_usings);
    run->cross_registries.cs_usings = NULL;
    if (run->module_def_index) {
        cbm_pxc_free_module_def_index(run->module_def_index);
    }
    return rc;
}

static int incr_file_run_step(incremental_file_run_t *run, incremental_file_phase_t phase) {
    if (phase <= INCR_RESOLVE || phase >= INCR_TESTS) {
        cbm_clock_gettime(CLOCK_MONOTONIC, &run->started);
    }
    switch (phase) {
    case INCR_EXTRACT:
        return cbm_parallel_extract(run->ctx, run->files, run->count, run->cache, &run->shared_ids,
                                    run->workers);
    case INCR_REGISTRY:
        return cbm_build_registry_from_cache(run->ctx, run->files, run->count, run->cache);
    case INCR_RESOLVE:
        return incr_run_parallel_resolve(run);
    case INCR_DEFINITIONS:
        return cbm_pipeline_pass_definitions(run->ctx, run->files, run->count);
    case INCR_CROSS_FILE:
        return cbm_pipeline_pass_lsp_cross(run->ctx, run->files, run->count, run->cache);
    case INCR_CALLS:
        return cbm_pipeline_pass_calls(run->ctx, run->files, run->count);
    case INCR_USAGES:
        return cbm_pipeline_pass_usages(run->ctx, run->files, run->count);
    case INCR_SEMANTIC:
        return cbm_pipeline_pass_semantic(run->ctx, run->files, run->count);
    case INCR_DOC_LINKS:
        return cbm_pipeline_pass_doc_links(run->ctx, run->files, run->count);
    case INCR_TESTS:
        return mori_pipeline_pass_tests(run->ctx->gbuf, run->ctx->project_name);
    case INCR_DECORATOR_TAGS:
        return mori_pipeline_pass_decorator_tags(run->ctx->gbuf, run->project);
    case INCR_CONFIGLINK:
        return mori_pipeline_pass_configlink(run->ctx->gbuf);
    case INCR_OPERATOR:
        return cbm_pipeline_pass_operator(run->ctx);
    case INCR_PROJECT_DOC_LINKS:
        return cbm_pipeline_pass_doclinks(run->ctx);
    case INCR_SIMILARITY:
        return cbm_pipeline_pass_similarity(run->ctx);
    case INCR_SEMANTIC_EDGES:
        return cbm_pipeline_pass_semantic_edges(run->ctx);
    case INCR_IMPORTANCE:
        mori_pipeline_pass_importance(run->ctx->gbuf);
        return 0;
    }
    return CBM_NOT_FOUND;
}

static int incr_file_run_check_cancelled(incremental_file_run_t *run) {
    return cbm_pipeline_check_cancel(run->ctx);
}

static void incr_file_run_log_timing(incremental_file_run_t *run, incremental_file_phase_t phase) {
    static const char *const passes[] = {
        [INCR_EXTRACT] = "incr_extract",
        [INCR_REGISTRY] = "incr_registry",
        [INCR_RESOLVE] = "incr_resolve",
        [INCR_TESTS] = "incr_tests",
        [INCR_DECORATOR_TAGS] = "incr_decorator_tags",
        [INCR_CONFIGLINK] = "incr_configlink",
        [INCR_OPERATOR] = "incr_operator",
        [INCR_PROJECT_DOC_LINKS] = "incr_doclinks",
        [INCR_SIMILARITY] = "incr_similarity",
        [INCR_SEMANTIC_EDGES] = "incr_semantic_edges",
        [INCR_IMPORTANCE] = "incr_importance",
    };
    cbm_log_info("pass.timing", "pass", passes[phase], "elapsed_ms",
                 itoa_buf((int)elapsed_ms(run->started)));
}

static void incr_file_run_sync_ids(incremental_file_run_t *run) {
    cbm_pipeline_sync_next_id(run->ctx->gbuf, &run->shared_ids);
}

static void incr_file_run_pass_registry_ids(incremental_file_run_t *run) {
    /* The registry can create serial resource nodes. Advance the worker
     * allocator past those IDs before resolve creates synthetic nodes. */
    int64_t registry_next_id = cbm_gbuf_next_id(run->ctx->gbuf);
    if (registry_next_id > atomic_load(&run->shared_ids)) {
        atomic_store(&run->shared_ids, registry_next_id);
    }
}

static bool incr_file_run_needs_cross_file(const incremental_file_run_t *run) {
    return atomic_load(&run->ctx->test_definition_owners_seen) != 0;
}

static bool incr_file_run_doc_candidates_enabled(const incremental_file_run_t *run) {
    return cbm_pipeline_doc_candidates_enabled(run->ctx->pipeline);
}

static void incr_file_run_finish(incremental_file_run_t *run, bool parallel) {
    if (parallel) {
        free_incremental_result_cache(run->cache, run->count);
        if (run->legacy_cross_arena_live) {
            free(run->all_defs);
            for (int i = 0; run->def_modules && i < run->count; i++) {
                free(run->def_modules[i]);
            }
            cbm_arena_destroy(&run->legacy_cross_arena);
        }
        return;
    }

    cbm_pipeline_ctx_t *ctx = run->ctx;
    if (run->owns_cache) {
        free_incremental_result_cache(run->cache, run->count);
        ctx->result_cache = NULL;
    }
    /* Sequential cross-file results borrow these through the final consumer. */
    if (ctx->seq_cross_arena_live) {
        cbm_arena_destroy(&ctx->seq_cross_arena);
        ctx->seq_cross_arena_live = false;
    }
    if (ctx->seq_cross_def_modules) {
        for (int i = 0; i < ctx->seq_cross_def_module_count; i++) {
            free(ctx->seq_cross_def_modules[i]);
        }
        free(ctx->seq_cross_def_modules);
        ctx->seq_cross_def_modules = NULL;
        ctx->seq_cross_def_module_count = 0;
    }
}

static const incremental_file_ops_t incremental_file_ops = {
    .begin = incr_file_run_begin,
    .step = incr_file_run_step,
    .check_cancelled = incr_file_run_check_cancelled,
    .log_timing = incr_file_run_log_timing,
    .sync_ids = incr_file_run_sync_ids,
    .pass_registry_ids = incr_file_run_pass_registry_ids,
    .needs_cross_file = incr_file_run_needs_cross_file,
    .doc_candidates_enabled = incr_file_run_doc_candidates_enabled,
    .finish = incr_file_run_finish,
};

/* Closure repair lends native state to Rust for the lifetime of the pass sequence. */
static int execute_incremental_files(cbm_pipeline_ctx_t *ctx, cbm_file_info_t *files, int count,
                                     closure_resolve_t *closure) {
    incremental_file_run_t run = {.ctx = ctx, .files = files, .count = count, .closure = closure};
    int workers =
        cbm_pipeline_is_frozen(ctx->pipeline) ? 1 : cbm_pipeline_worker_count(ctx->pipeline);
    return cbm_rust_incremental_execute(&run, &incremental_file_ops, count, workers,
                                        closure != NULL);
}

/* Closure repair scores importance in SQLite after applying its patch. */
static int execute_incremental_postpasses(cbm_pipeline_ctx_t *ctx, cbm_file_info_t *files,
                                          int count, const char *project, bool score_importance) {
    incremental_file_run_t run = {.ctx = ctx, .files = files, .count = count, .project = project};
    return cbm_rust_incremental_postpasses(&run, &incremental_file_ops,
                                           ctx->mode <= CBM_MODE_MODERATE, score_importance,
                                           CBM_NOT_FOUND);
}

/* Decodes one stored row into the arena of a worker. The data is the arenas. */
typedef struct {
    CBMArena *arenas;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    int corrupt_row;
#endif
} closure_decode_t;

static int closure_decode_row(void *data, int worker, int at, const cbm_lsp_surface_row_t *row,
                              CBMLSPDef **defs) {
    closure_decode_t *decode = data;
    CBMArena *arena = &decode->arenas[worker];
    const char *json = row->defs_json;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (at == decode->corrupt_row) {
        json = "{";
    }
#else
    (void)at;
#endif
    int count = cbm_lsp_surface_defs_from_json(arena, json, defs);
    cbm_pxc_set_file_path(arena, *defs, count, row->rel_path);
    return count;
}

typedef struct {
    const int *counts;
    int count;
} closure_decoded_rows_t;

/* The stored definitions of the files that an update keeps (stored_defs.rs). */
typedef struct closure_stored_defs closure_stored_defs_t;
extern closure_stored_defs_t *cbm_rust_stored_defs_read(
    const cbm_lsp_surface_row_t *rows, int row_count, const char *const *stale, int stale_count,
    int workers, size_t stack, int refuse,
    int (*decode)(void *, int, int, const cbm_lsp_surface_row_t *, CBMLSPDef **), void *context,
    closure_decoded_rows_t *decoded, int *unstarted);
extern const char *cbm_rust_stored_defs_path(const closure_stored_defs_t *stored, int at);
extern int cbm_rust_stored_defs_place(const closure_stored_defs_t *stored, CBMLSPDef *out,
                                      size_t size, closure_file_defs_t *files,
                                      cbm_rust_modules_t *modules);
extern void cbm_rust_stored_defs_free(closure_stored_defs_t *stored);

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that stored_defs.rs replaces, on one thread, for comparison. Returns the
 * number of files with definitions, or -1. */
static int stored_defs_in_c(const cbm_lsp_surface_row_t *rows, int row_count,
                            const char *const *stale, int stale_count, CBMArena *arena,
                            CBMLSPDef *out, closure_file_defs_t *files) {
    CBMHashTable *left_out = cbm_ht_create((size_t)stale_count * PAIR_LEN + CBM_SZ_64);
    for (int i = 0; i < stale_count; i++) {
        cbm_ht_set(left_out, stale[i], (void *)stale[i]);
    }
    int file_count = 0;
    for (int i = 0, len = 0; i < row_count && file_count >= 0; i++) {
        if (cbm_ht_get(left_out, rows[i].rel_path)) {
            continue;
        }
        CBMLSPDef *defs = NULL;
        int count = cbm_lsp_surface_defs_from_json(arena, rows[i].defs_json, &defs);
        cbm_pxc_set_file_path(arena, defs, count, rows[i].rel_path);
        if (count < 0) {
            file_count = -1;
        } else if (count > 0) {
            files[file_count++] = (closure_file_defs_t){rows[i].rel_path, out + len, count};
            memcpy(out + len, defs, (size_t)count * sizeof(*out));
            len += count;
        }
    }
    cbm_ht_free(left_out);
    return file_count;
}

/* Writes one line for each file and each of its definitions to `text`. Rust runs with
 * `workers`, of which `refuse` does not start. Returns the number of files, or -1 if a
 * row is damaged. `out` has room for `capacity` definitions. */
int cbm_pipeline_test_stored_defs(bool rust, const cbm_lsp_surface_row_t *rows, int row_count,
                                  const char *const *stale, int stale_count, int workers,
                                  int refuse, int capacity, FILE *text) {
    CBMArena *arenas = calloc((size_t)workers, sizeof(*arenas));
    CBMLSPDef *out = calloc((size_t)capacity + 1, sizeof(*out));
    closure_file_defs_t *files = calloc((size_t)row_count + 1, sizeof(*files));
    for (int i = 0; i < workers; i++) {
        cbm_arena_init(&arenas[i]);
    }
    int file_count = 0;
    if (rust) {
        closure_decode_t decode = {.arenas = arenas, .corrupt_row = -1};
        closure_decoded_rows_t decoded;
        int unstarted;
        closure_stored_defs_t *stored = cbm_rust_stored_defs_read(
            rows, row_count, stale, stale_count, workers, cbm_thread_default_stack_size(), refuse,
            closure_decode_row, &decode, &decoded, &unstarted);
        for (int i = 0; i < decoded.count; i++) {
            file_count = decoded.counts[i] < 0 ? -1 : file_count;
        }
        if (file_count == 0) {
            cbm_rust_modules_t *modules = mori_rust_modules_new();
            file_count = cbm_rust_stored_defs_place(stored, out, sizeof(*out), files, modules);
            mori_rust_modules_free(modules);
        }
        cbm_rust_stored_defs_free(stored);
    } else {
        file_count = stored_defs_in_c(rows, row_count, stale, stale_count, arenas, out, files);
    }
    for (int i = 0; i < file_count; i++) {
        fprintf(text, "%s %d at %d\n", files[i].path, files[i].count, (int)(files[i].defs - out));
        for (int d = 0; d < files[i].count; d++) {
            const CBMLSPDef *def = &files[i].defs[d];
            fprintf(text, "  %s %s %s\n", def->qualified_name ? def->qualified_name : "-",
                    def->short_name ? def->short_name : "-", def->label ? def->label : "-");
        }
    }
    for (int i = 0; i < workers; i++) {
        cbm_arena_destroy(&arenas[i]);
    }
    free(arenas);
    free(out);
    free(files);
    return file_count;
}
#endif

/* Names that the changed files give or take away (closure_names.rs). */
enum {
    CLOSURE_NAME_DEFINITION = 1,
    CLOSURE_NAME_MODULE = 2,
    CLOSURE_NAME_ENTRY = 4,
    CLOSURE_NAME_FILE = 8,
    CLOSURE_NAME_FIRST_FILE = 16,
};
/* Matches ChangedName in closure_names.rs. */
typedef struct {
    const char *text;
    int kind;
} closure_name_t;
/* Matches ScanFile in closure_names.rs. */
typedef struct {
    const char *path;
    const char *rel_path;
    bool markdown;
    bool hit;
} closure_scan_file_t;
extern bool mori_go_same_counts(const char *stored_props, const char *fresh_props);
extern bool mori_go_value_files(cbm_store_t *store, const char *project, const char *method,
                                void (*add)(void *ctx, const char *path), void *ctx);
extern bool mori_closure_kotlin_types(const char *stored, const char *fresh,
                                      void (*add)(void *ctx, const char *name), void *ctx);
extern bool mori_closure_kotlin_type_scope_changed(const char *stored, const char *fresh);
extern bool mori_closure_find_names(const closure_name_t *names, size_t name_count,
                                    closure_scan_file_t *files, size_t file_count, int workers);

/* NameList in name_users.rs matches all but the arena. */
typedef struct {
    closure_name_t *items;
    size_t count, cap;
    bool failed;
    CBMArena arena;
} closure_names_t;

static void closure_names_add_n(closure_names_t *names, const char *text, size_t len, int kind) {
    if (names->failed || len == 0) {
        return;
    }
    if (names->count == names->cap) {
        size_t cap = names->cap ? names->cap * PAIR_LEN : CBM_SZ_64;
        closure_name_t *grown = realloc(names->items, cap * sizeof(*grown));
        if (!grown) {
            names->failed = true;
            return;
        }
        names->items = grown;
        names->cap = cap;
    }
    char *copy = cbm_arena_strndup(&names->arena, text, len);
    names->failed = !copy;
    if (copy) {
        names->items[names->count++] = (closure_name_t){.text = copy, .kind = kind};
    }
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
static void closure_names_add(closure_names_t *names, const char *text, int kind) {
    if (text) {
        closure_names_add_n(names, text, strlen(text), kind);
    }
}
#endif

static void closure_names_put(void *data, const char *name, size_t len, int kind) {
    closure_names_add_n(data, name, len, kind);
}

/* Languages in which a file can use a definition or a file only by writing its
 * name. Others also bind without a name, for example every file of a Java
 * package or a C# project.
 * shortcut: only languages with a test in pipeline_new_files_repair are here;
 * add one together with its case there. */
bool cbm_closure_language_writes_names(CBMLanguage language) {
    switch (language) {
    case CBM_LANG_GO:
    case CBM_LANG_PYTHON:
    case CBM_LANG_JAVASCRIPT:
    case CBM_LANG_TYPESCRIPT:
    case CBM_LANG_TSX:
    case CBM_LANG_RUST:
    case CBM_LANG_C:
    case CBM_LANG_CPP:
    case CBM_LANG_BASH:
    case CBM_LANG_ZSH:
        return true;
    default:
        return false;
    }
}

/* Data and prose: other files name the file itself, by its path. */
static bool closure_language_is_data(CBMLanguage language) {
    switch (language) {
    case CBM_LANG_MARKDOWN:
    case CBM_LANG_JSON:
    case CBM_LANG_TOML:
    case CBM_LANG_YAML:
    case CBM_LANG_DIFF:
    case CBM_LANG_CSS:
        return true;
    default:
        return false;
    }
}

bool cbm_closure_file_is_traceable(const char *rel_path) {
    CBMLanguage language = cbm_language_for_filename(rel_path);
    return cbm_closure_language_writes_names(language) || closure_language_is_data(language);
}

extern void *cbm_rust_definitions_open(cbm_store_t *store, const char *project, char *const *paths,
                                       int count);
extern bool cbm_rust_definitions_fresh(void *all, const cbm_gbuf_t *graph, void *names,
                                       void *go_methods,
                                       void (*put)(void *data, const char *name, size_t len,
                                                   int kind));
extern void cbm_rust_definitions_gone(const void *all, void *names,
                                      void (*put)(void *data, const char *name, size_t len,
                                                  int kind));
extern void cbm_rust_definitions_close(void *all);

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that changed_definitions.rs replaces, for comparison. */
/* Nodes that no reference names, or that are found by their path instead. */
static bool closure_label_has_name(const char *label) {
    static const char *const unnamed[] = {"File",    "Folder",         "Module", "Project",
                                          "Section", "DiagramElement", "Diagram"};
    for (size_t i = 0; label && i < sizeof(unnamed) / sizeof(unnamed[0]); i++) {
        if (strcmp(label, unnamed[i]) == 0) {
            return false;
        }
    }
    return label != NULL;
}

/* The name of a definition, and for a method also its type: a new method can
 * make a type of another file implement an interface. */
static void closure_names_add_definition(closure_names_t *names, const char *label,
                                         const char *name, const char *qn) {
    closure_names_add(names, name, CLOSURE_NAME_DEFINITION);
    if (!name || !qn || strcmp(label, "Method") != 0) {
        return;
    }
    size_t end = strlen(qn), len = strlen(name);
    if (end <= len + SKIP_ONE) {
        return;
    }
    end -= len + SKIP_ONE;
    size_t start = end;
    while (start > 0 && qn[start - SKIP_ONE] != '.') {
        start--;
    }
    closure_names_add_n(names, qn + start, end - start, CLOSURE_NAME_DEFINITION);
}

typedef struct {
    CBMHashTable *stored; /* qualified names of the changed files before */
    CBMHashTable *fresh;  /* and now */
    /* Functions inside another function, before and now. Wrapping a function
     * keeps its qualified name, but takes the name away from other files. */
    CBMHashTable *stored_locals;
    CBMHashTable *fresh_locals;
    CBMHashTable *stored_go_methods; /* their properties by qualified name */
    closure_names_t *names;
    closure_names_t *go_methods;
    cbm_store_t *store;
    const char *project;
} closure_name_walk_t;

/* Whether the file of `node` gave this name before. Another file can have it,
 * such as the variant for another system: then the name is new here, and both
 * files are read. The built-in names of Python have one
 * made-up file, so they are never new. */
static bool closure_name_stored(closure_name_walk_t *walk, const cbm_gbuf_node_t *node) {
    if (cbm_ht_get(walk->stored, node->qualified_name)) {
        return true;
    }
    sqlite3_stmt *stmt = NULL;
    /* No row without a node; NULL if no file defines it. */
    if (sqlite3_prepare_v2(cbm_store_get_db(walk->store),
                           "SELECT n.file_path = ?3 OR (SELECT MAX(f.file_path = ?3) FROM edges e"
                           " CROSS JOIN nodes f ON f.id = e.source_id WHERE e.target_id = n.id"
                           " AND e.type = 'DEFINES' AND f.label IN ('File', 'Module'))"
                           " FROM nodes n WHERE n.project = ?1 AND n.qualified_name = ?2",
                           CBM_NOT_FOUND, &stmt, NULL) != SQLITE_OK) {
        walk->names->failed = true;
        return false;
    }
    sqlite3_bind_text(stmt, 1, walk->project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_text(stmt, 2, node->qualified_name, CBM_NOT_FOUND, SQLITE_TRANSIENT);
    sqlite3_bind_text(stmt, 3, node->file_path ? node->file_path : "", CBM_NOT_FOUND,
                      SQLITE_TRANSIENT);
    int rc = sqlite3_step(stmt);
    bool stored = rc == SQLITE_ROW &&
                  (sqlite3_column_type(stmt, 0) == SQLITE_NULL || sqlite3_column_int(stmt, 0));
    if (rc != SQLITE_ROW && rc != SQLITE_DONE) {
        walk->names->failed = true;
    }
    sqlite3_finalize(stmt);
    return stored;
}

/* A Go method with another number of values, or one that was a field. */
static bool closure_go_method_changed(const closure_name_walk_t *walk,
                                      const cbm_gbuf_node_t *node) {
    if (strcmp(node->label, "Method") != 0 || !node->file_path ||
        cbm_path_language(node->file_path) != CBM_LANG_GO) {
        return false;
    }
    const char *stored = cbm_ht_get(walk->stored_go_methods, node->qualified_name);
    return !stored || !mori_go_same_counts(stored, node->properties_json);
}

static void closure_names_visit_fresh(const cbm_gbuf_node_t *node, void *userdata) {
    closure_name_walk_t *walk = userdata;
    if (!node->qualified_name || !closure_label_has_name(node->label)) {
        return;
    }
    if (!surface_name_set_put(walk->fresh, node->qualified_name)) {
        walk->names->failed = true;
    }
    bool scope_changed = cbm_ht_has(walk->stored, node->qualified_name) &&
                         cbm_ht_has(walk->stored_locals, node->qualified_name) !=
                             cbm_ht_has(walk->fresh_locals, node->qualified_name);
    if (closure_go_method_changed(walk, node)) {
        closure_names_add(walk->go_methods, node->qualified_name, CLOSURE_NAME_DEFINITION);
    }
    if (scope_changed || !closure_name_stored(walk, node)) {
        closure_names_add_definition(walk->names, node->label, node->name, node->qualified_name);
    }
}

typedef struct {
    closure_name_walk_t walk;
    char *const *paths;
    cbm_node_t **nodes;
    int *counts;
    int lists;
} closure_definitions_c_t;

static void closure_definitions_close_c(closure_definitions_c_t *all) {
    for (int i = 0; all->nodes && all->counts && i < all->lists; i++) {
        cbm_store_free_nodes(all->nodes[i], all->counts[i]);
    }
    free(all->nodes);
    free(all->counts);
    cbm_ht_free(all->walk.stored);
    cbm_ht_free(all->walk.stored_locals);
    cbm_ht_free(all->walk.stored_go_methods);
    surface_name_set_free(all->walk.fresh);
    free(all);
}

static void *closure_definitions_open_c(cbm_store_t *store, const char *project, char *const *paths,
                                        int count) {
    closure_definitions_c_t *all = calloc(1, sizeof(*all));
    if (!all) {
        return NULL;
    }
    closure_name_walk_t *walk = &all->walk;
    *walk = (closure_name_walk_t){
        .stored = cbm_ht_create(CBM_SZ_256),
        .fresh = cbm_ht_create(CBM_SZ_256),
        .stored_go_methods = cbm_ht_create(CBM_SZ_256),
        .store = store,
        .project = project,
    };
    all->paths = paths;
    /* For each file its own nodes, then its places in all nodes: `shop.js` beside
     * `shop.ts` shares them, and only one of the files owns a node. */
    all->lists = count * PAIR_LEN;
    cbm_node_t **nodes = all->nodes = calloc((size_t)all->lists + SKIP_ONE, sizeof(*nodes));
    int *node_counts = all->counts = calloc((size_t)all->lists + SKIP_ONE, sizeof(*node_counts));
    cbm_script_spans_t spans = {0};
    bool ready = walk->stored && walk->fresh && walk->stored_go_methods && nodes && node_counts;
    for (int i = 0; ready && i < all->lists; i++) {
        const char *path = paths[i / PAIR_LEN];
        ready = (i % PAIR_LEN == 0 ? cbm_store_find_nodes_by_file
                                   : cbm_store_find_variant_spans_by_file)(
                    store, project, path, &nodes[i], &node_counts[i]) == CBM_STORE_OK;
        for (int j = 0; ready && j < node_counts[i]; j++) {
            const cbm_node_t *n = &nodes[i][j];
            if (n->qualified_name) {
                cbm_ht_set(walk->stored, n->qualified_name, (void *)n->qualified_name);
                if (n->label && strcmp(n->label, "Method") == 0 && n->properties_json) {
                    cbm_ht_set(walk->stored_go_methods, n->qualified_name,
                               (void *)n->properties_json);
                }
            }
            const cbm_gbuf_node_t node = {.label = (char *)n->label,
                                          .qualified_name = (char *)n->qualified_name,
                                          .file_path = (char *)path,
                                          .start_line = n->start_line,
                                          .end_line = n->end_line};
            cbm_script_spans_add(&spans, NULL, &node);
        }
    }
    walk->stored_locals = cbm_script_locals_finish(&spans);
    ready = ready && walk->stored_locals;
    if (!ready) {
        closure_definitions_close_c(all);
        return NULL;
    }
    return all;
}

static bool closure_definitions_fresh_c(closure_definitions_c_t *all, const cbm_gbuf_t *graph,
                                        closure_names_t *names, closure_names_t *go_methods) {
    closure_name_walk_t *walk = &all->walk;
    walk->names = names;
    walk->go_methods = go_methods;
    walk->fresh_locals = cbm_script_locals_of_gbuf(graph);
    bool ok = walk->fresh_locals != NULL;
    cbm_gbuf_foreach_node(graph, closure_names_visit_fresh, walk);
    cbm_ht_free(walk->fresh_locals); /* borrows the names of the graph */
    walk->fresh_locals = NULL;
    return ok && !names->failed;
}

static void closure_definitions_gone_c(const closure_definitions_c_t *all, closure_names_t *names) {
    for (int i = 0; i < all->lists; i++) {
        const char *path = all->paths[i / PAIR_LEN];
        for (int j = 0; j < all->counts[i]; j++) {
            const cbm_node_t *n = &all->nodes[i][j];
            /* The name stays if another file has it too, but it can be nested there, or
             * the callers in the language of this file lose it. The name of a file does
             * not always tell its language. */
            CBMLanguage lang = cbm_path_language(path);
            CBMLanguage other = n->file_path ? cbm_path_language(n->file_path) : CBM_LANG_COUNT;
            bool matters = i % PAIR_LEN == 0 || cbm_path_is_script(path) ||
                           lang == CBM_LANG_COUNT || other == CBM_LANG_COUNT ||
                           !cbm_lang_resolution_compatible(lang, other);
            if (matters && n->qualified_name && closure_label_has_name(n->label) &&
                !cbm_ht_get(all->walk.fresh, n->qualified_name)) {
                closure_names_add_definition(names, n->label, n->name, n->qualified_name);
            }
        }
    }
}

/* Runs of this process use the C code. */
static atomic_bool closure_definitions_in_c;

void cbm_pipeline_test_definitions_in_c(bool in_c) {
    atomic_store(&closure_definitions_in_c, in_c);
}

static void *definitions_open(cbm_store_t *store, const char *project, char *const *paths,
                              int count) {
    return atomic_load(&closure_definitions_in_c)
               ? closure_definitions_open_c(store, project, paths, count)
               : cbm_rust_definitions_open(store, project, paths, count);
}

static bool definitions_fresh(void *all, const cbm_gbuf_t *graph, closure_names_t *names,
                              closure_names_t *go_methods) {
    return atomic_load(&closure_definitions_in_c)
               ? closure_definitions_fresh_c(all, graph, names, go_methods)
               : cbm_rust_definitions_fresh(all, graph, names, go_methods, closure_names_put);
}

static void definitions_gone(const void *all, closure_names_t *names) {
    if (atomic_load(&closure_definitions_in_c)) {
        closure_definitions_gone_c(all, names);
    } else {
        cbm_rust_definitions_gone(all, names, closure_names_put);
    }
}

static void definitions_close(void *all) {
    if (all && atomic_load(&closure_definitions_in_c)) {
        closure_definitions_close_c(all);
    } else {
        cbm_rust_definitions_close(all);
    }
}
#else
#define definitions_open cbm_rust_definitions_open
#define definitions_fresh(all, graph, names, go_methods) \
    cbm_rust_definitions_fresh(all, graph, names, go_methods, closure_names_put)
#define definitions_gone(all, names) cbm_rust_definitions_gone(all, names, closure_names_put)
#define definitions_close cbm_rust_definitions_close
#endif

/* Probe-extract a set of files into a throwaway graph to compute their
 * FRESH surfaces without touching the real state. Parses the changed files
 * once more than strictly necessary (the executor re-extracts them into the
 * real graph after the purge); the changed set is small by construction and
 * correctness stays trivially reasoned. Returns heap rows via out. */
static int closure_probe_surfaces(cbm_pipeline_t *p, const char *project,
                                  cbm_file_info_t *probe_files, int probe_count, void *definitions,
                                  closure_names_t *names, closure_names_t *go_methods,
                                  cbm_lsp_surface_row_t **out_rows, int *out_count) {
    *out_rows = NULL;
    *out_count = 0;
    cbm_gbuf_t *probe_gbuf = cbm_gbuf_new(project, cbm_pipeline_repo_path(p));
    if (!probe_gbuf) {
        return -1;
    }
    char **excluded_dirs = NULL;
    int excluded_count = 0;
    cbm_pipeline_get_excluded(p, &excluded_dirs, &excluded_count);
    cbm_path_alias_collection_t *aliases =
        cbm_load_path_aliases_excluded(cbm_pipeline_repo_path(p), excluded_dirs, excluded_count);
    cbm_pipeline_ctx_t probe_ctx = {
        .project_name = project,
        .repo_path = cbm_pipeline_repo_path(p),
        .gbuf = probe_gbuf,
        .registry = NULL,
        .cancelled = cbm_pipeline_cancelled_ptr(p),
        .test_declarations = cbm_pipeline_test_declarations(p),
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
        .test_fault_mask = cbm_pipeline_test_fault_mask(p),
#endif
        .pipeline = NULL, /* probe must not record file errors twice */
        .mode = cbm_pipeline_get_mode(p),
        .path_aliases = aliases,
        .excluded_dirs = excluded_dirs,
        .excluded_count = excluded_count,
    };
    CBMFileResult **cache = (CBMFileResult **)calloc((size_t)probe_count, sizeof(CBMFileResult *));
    int rc = cache ? 0 : -1;
    if (rc == 0) {
        _Atomic int64_t probe_ids;
        atomic_init(&probe_ids, cbm_gbuf_next_id(probe_gbuf));
        rc = cbm_parallel_extract(&probe_ctx, probe_files, probe_count, cache, &probe_ids,
                                  cbm_pipeline_worker_count(p));
    }
    if (rc == 0) {
        names->failed |= !definitions_fresh(definitions, probe_gbuf, names, go_methods);
        char **def_modules =
            (char **)cbm_calloc(CBM_MEM_CLASS_EXTRACT, (size_t)probe_count * sizeof(char *));
        int *def_starts =
            (int *)cbm_calloc(CBM_MEM_CLASS_EXTRACT, ((size_t)probe_count + 1) * sizeof(int));
        int def_count = 0;
        CBMLSPDef *defs = NULL;
        CBMArena probe_arena;
        cbm_arena_init(&probe_arena);
        if (def_modules && def_starts) {
            defs = cbm_pxc_collect_all_defs(NULL, &probe_arena, cache, probe_files, probe_count,
                                            project, def_modules, &def_count, def_starts);
            /* Extract left pipeline NULL so file errors are not recorded twice.
             * Surface rows only borrow it for the background worker policy. */
            probe_ctx.pipeline = p;
            rc = def_count < 0 ? CBM_PIPELINE_ABORT_PRESERVE_DB
                               : cbm_lsp_surface_build_rows(&probe_ctx, project, cache, probe_files,
                                                            probe_count, defs, def_starts, out_rows,
                                                            out_count);
            probe_ctx.pipeline = NULL;
        } else {
            rc = -1;
        }
        free(defs);
        cbm_arena_destroy(&probe_arena);
        cbm_free(CBM_MEM_CLASS_EXTRACT, def_starts);
        if (def_modules) {
            for (int i = 0; i < probe_count; i++) {
                free(def_modules[i]);
            }
            cbm_free(CBM_MEM_CLASS_EXTRACT, def_modules);
        }
    }
    if (cache) {
        free_incremental_result_cache(cache, probe_count);
    }
    /* Parallel extraction builds the process-global package map; the probe
     * owns it exactly as the real extraction paths do. Leaving it behind
     * leaked one map per probed run (LSan, macOS CI). */
    cbm_pkgmap_free(cbm_pipeline_get_pkgmap());
    cbm_pipeline_set_pkgmap(NULL);
    cbm_pipeline_namespace_map_free(cbm_pipeline_get_nsmap());
    cbm_pipeline_set_nsmap(NULL);
    cbm_path_alias_collection_free(aliases);
    cbm_gbuf_free(probe_gbuf);
    return rc;
}

/* Is this manifest row a path-alias config (tsconfig/jsconfig class)? Exact
 * match against the loaded alias collection's config paths, plus a basename
 * fallback so a REMOVED config (absent from the fresh collection) still
 * classifies. Alias configs are the one config class whose effect is
 * per-scope rather than global, which is what makes governed-closure repair
 * sound for them and for nothing else. */
static bool closure_is_alias_config(const cbm_path_alias_collection_t *aliases,
                                    const char *rel_path) {
    if (!rel_path) {
        return false;
    }
    if (aliases) {
        for (int i = 0; i < aliases->count; i++) {
            if (aliases->scopes[i].source_rel_path &&
                strcmp(aliases->scopes[i].source_rel_path, rel_path) == 0) {
                return true;
            }
        }
    }
    const char *slash = strrchr(rel_path, '/');
    const char *base = slash ? slash + 1 : rel_path;
    return strcmp(base, "tsconfig.json") == 0 || strcmp(base, "jsconfig.json") == 0;
}

/* Every discovered file under the config's directory joins the closure:
 * their RESOLUTION consumed the config even though their bytes (and thus
 * surfaces) are unchanged, so they re-extract and re-resolve but never
 * propagate further. Over-inclusion (nested scopes) is safe; the budget
 * still bounds the total. */
static void closure_seed_governed(CBMHashTable *closure_set, const cbm_file_info_t *files,
                                  int file_count, const char *config_rel_path) {
    const char *slash = strrchr(config_rel_path, '/');
    size_t dir_len = slash ? (size_t)(slash - config_rel_path + 1) : 0;
    for (int i = 0; i < file_count; i++) {
        if (dir_len > 0 && strncmp(files[i].rel_path, config_rel_path, dir_len) != 0) {
            continue;
        }
        if (!cbm_ht_get(closure_set, files[i].rel_path)) {
            cbm_ht_set(closure_set, files[i].rel_path, (void *)files[i].rel_path);
        }
    }
}

static bool closure_path_listed(char **paths, int count, const char *path) {
    for (int i = 0; i < count; i++) {
        if (strcmp(paths[i], path) == 0) {
            return true;
        }
    }
    return false;
}

typedef struct {
    cbm_store_t *store;
    const char *project;
    CBMHashTable *closure_set;
    CBMHashTable *files_by_path;
    char **paths;
    int path_count;
    int changed_count;
    char **dependents;
    int dependent_count;
    const char **pending;
    int pending_count;
    int pending_capacity;
    char **partners;
    int partner_count;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    const cbm_closure_variant_test_input_t *test;
#endif
} closure_variants_t;

static void closure_variant_trace(const closure_variants_t *run, char phase) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (run->test && run->test->observe) {
        run->test->observe(run->test->userdata, phase);
    }
#else
    (void)run;
    (void)phase;
#endif
}

static bool closure_variant_prepare(closure_variants_t *run) {
    closure_variant_trace(run, 'A');
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (run->test && run->test->fail_alloc) {
        return false;
    }
#endif
    run->pending_capacity = run->path_count + run->dependent_count + CBM_SZ_64;
    run->pending = cbm_alloc(CBM_MEM_CLASS_OTHER, (size_t)run->pending_capacity * sizeof(char *));
    if (!run->pending) {
        return false;
    }
    for (int i = 0; i < run->path_count; i++) {
        run->pending[run->pending_count++] = run->paths[i];
    }
    for (int i = 0; i < run->dependent_count; i++) {
        run->pending[run->pending_count++] = run->dependents[i];
    }
    return true;
}

static bool closure_variant_query(closure_variants_t *run) {
    closure_variant_trace(run, 'Q');
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (run->test) {
        const char *const *paths = NULL;
        int count = 0;
        if (run->test->query(run->test->userdata, run->pending, run->pending_count, &paths,
                             &count) != CBM_STORE_OK) {
            return false;
        }
        if (count == 0) {
            return true;
        }
        // Like the SQL query, hand the native batch destructor separately owned strings.
        run->partners = calloc((size_t)count, sizeof(*run->partners));
        if (!run->partners) {
            return false;
        }
        for (int i = 0; i < count; i++) {
            run->partners[i] = strdup(paths[i]);
            if (!run->partners[i]) {
                cbm_store_free_dependent_files(run->partners, run->partner_count);
                run->partners = NULL;
                run->partner_count = 0;
                return false;
            }
            run->partner_count++;
        }
        return true;
    }
#endif
    return cbm_store_get_variant_partner_files(run->store, run->project, run->pending,
                                               run->pending_count, &run->partners,
                                               &run->partner_count) == CBM_STORE_OK;
}

static const char *closure_variant_canonical(const closure_variants_t *run, const char *path) {
    const cbm_file_info_t *file = cbm_ht_get(run->files_by_path, path);
    return file ? file->rel_path : NULL;
}

static bool closure_variant_deleted(const closure_variants_t *run, const char *path) {
    return closure_path_listed(run->paths + run->changed_count,
                               run->path_count - run->changed_count, path);
}

static bool closure_variant_contains(const closure_variants_t *run, const char *path) {
    return cbm_ht_get(run->closure_set, path) != NULL;
}

static void closure_variant_insert(closure_variants_t *run, const char *path) {
    cbm_ht_set(run->closure_set, path, (void *)path);
    closure_variant_trace(run, 'I');
}

static bool closure_variant_push(closure_variants_t *run, const char *path) {
    if (run->pending_count == run->pending_capacity) {
        closure_variant_trace(run, 'G');
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
        if (run->test && run->test->fail_growth) {
            return false;
        }
#endif
        run->pending_capacity *= PAIR_LEN;
        const char **grown = cbm_realloc(CBM_MEM_CLASS_OTHER, run->pending,
                                         (size_t)run->pending_capacity * sizeof(char *));
        if (!grown) {
            return false;
        }
        run->pending = grown;
    }
    run->pending[run->pending_count++] = path;
    return true;
}

static void closure_variant_release_batch(closure_variants_t *run) {
    cbm_store_free_dependent_files(run->partners, run->partner_count);
    run->partners = NULL;
    run->partner_count = 0;
    closure_variant_trace(run, 'R');
}

static void closure_variant_release_frontier(closure_variants_t *run) {
    cbm_free(CBM_MEM_CLASS_OTHER, run->pending);
    closure_variant_trace(run, 'F');
}

/* A query borrows the current frontier and hands out its native batch until
 * release. Reuse the frontier buffer only after the query returns. */
static int closure_variant_query_next(closure_variants_t *run, const char *const **partners) {
    bool ok = closure_variant_query(run);
    run->pending_count = 0;
    *partners = (const char *const *)run->partners;
    return ok ? run->partner_count : -1;
}

static bool closure_variant_has_pending(const closure_variants_t *run) {
    return run->pending_count > 0;
}

typedef struct {
    bool (*prepare)(closure_variants_t *);
    bool (*has_pending)(const closure_variants_t *);
    int (*query_next)(closure_variants_t *, const char *const **);
    const char *(*canonical)(const closure_variants_t *, const char *);
    bool (*deleted)(const closure_variants_t *, const char *);
    bool (*contains)(const closure_variants_t *, const char *);
    void (*insert)(closure_variants_t *, const char *);
    bool (*push)(closure_variants_t *, const char *);
    void (*release_batch)(closure_variants_t *);
    void (*release_frontier)(closure_variants_t *);
} closure_variant_ops_t;

extern const char *mori_closure_expand_variants(closure_variants_t *run, int max_rounds,
                                                 const closure_variant_ops_t *ops);

/* Variant partners (graph_buffer.c "Definition variants"): a definition
 * written in several files (a struct's header declaration and its source
 * definition, Go build-tagged files) is ONE node whose file_path names one of
 * them, with a DEFINES edge from every file that writes a variant.
 * Re-parsing one of those files alone rebuilds the node without the others'
 * spans and outbound edges, or leaves a changed partner's stale span behind;
 * so every file of such a node joins the closure, to a fixpoint. `paths` is
 * the delta (changed, then deleted from index n_changed on); `dependents`
 * already joined. A deleted partner is in the delta already; any other
 * partner outside the discovery declines, as a dependent would. Returns the
 * decline reason, or NULL.
 * C-family platform files (foo_win.c / foo_posix.c) are no partners: each
 * definition is its own node with its own path QN, and the `variant_key` that
 * relates them is a function of the definition's own path, name and linkage,
 * so re-parsing the changed file alone writes what a full index writes; the
 * group is formed where it is read (store_impact.c), never stored. */
static const char *closure_add_variant_partners(closure_variants_t *run) {
    static const closure_variant_ops_t ops = {
        .prepare = closure_variant_prepare,
        .has_pending = closure_variant_has_pending,
        .query_next = closure_variant_query_next,
        .canonical = closure_variant_canonical,
        .deleted = closure_variant_deleted,
        .contains = closure_variant_contains,
        .insert = closure_variant_insert,
        .push = closure_variant_push,
        .release_batch = closure_variant_release_batch,
        .release_frontier = closure_variant_release_frontier,
    };
    return mori_closure_expand_variants(run, CLOSURE_VARIANT_ROUNDS_MAX, &ops);
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
bool cbm_pipeline_test_closure_variants(const cbm_closure_variant_test_input_t *input,
                                        cbm_closure_variant_test_report_fn report) {
    closure_variants_t run = {
        .closure_set = cbm_ht_create(0),
        .files_by_path = cbm_ht_create(0),
        .paths = input->paths,
        .path_count = input->path_count,
        .changed_count = input->changed_count,
        .dependents = input->dependents,
        .dependent_count = input->dependent_count,
        .test = input,
    };
    bool ready = run.closure_set && run.files_by_path;
    if (ready) {
        for (int i = 0; i < input->file_count; i++) {
            cbm_ht_set(run.files_by_path, input->files[i].rel_path, &input->files[i]);
        }
        if (input->preseed) {
            cbm_ht_set(run.closure_set, input->preseed, (void *)input->preseed);
        }
        const char *decline = closure_add_variant_partners(&run);
        report(input->userdata, decline, run.closure_set);
    }
    cbm_ht_free(run.files_by_path);
    cbm_ht_free(run.closure_set);
    return ready;
}
#endif

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* Whether the directory of `rel` (whose basename is at `base`) holds a
 * compose file: compose interpolates that directory's .env into it, so the
 * .env changes what its services build and run (pass_ci.c). */
static bool closure_dir_has_compose(const char *repo_path, const char *rel, const char *base) {
    char dir[CBM_SZ_4K];
    int n = snprintf(dir, sizeof(dir), "%s/%.*s", repo_path, (int)(base - rel), rel);
    if (n < 0 || (size_t)n >= sizeof(dir)) {
        return true; /* unknown: decline */
    }
    cbm_dir_t *d = cbm_opendir(dir);
    if (!d) {
        return false;
    }
    bool found = false;
    cbm_dirent_t *e;
    while (!found && (e = cbm_readdir(d)) != NULL) {
        found = !e->is_dir && cbm_build_path_in_c(e->name) &&
                strncmp(e->name, "skaffold", strlen("skaffold")) != 0;
    }
    cbm_closedir(d);
    return found;
}

/* The nearest directory at or above `rel`'s that holds a Chart.yaml, or is a
 * werf `.helm` chart, into out ("" for the repository root); false when none
 * is. */
static bool closure_chart_dir_of(const char *repo_path, const char *rel, char *out, size_t sz) {
    snprintf(out, sz, "%s", rel);
    char *cut = strrchr(out, '/');
    for (;;) {
        if (cut) {
            *cut = '\0';
        } else {
            out[0] = '\0';
        }
        static const char *const names[] = {"Chart.yaml", "Chart.yml"};
        for (size_t i = 0; i < sizeof(names) / sizeof(names[0]); i++) {
            char path[CBM_SZ_4K];
            snprintf(path, sizeof(path), "%s/%s%s%s", repo_path, out, out[0] ? "/" : "", names[i]);
            if (cbm_file_exists(path)) {
                return true;
            }
        }
        if (out[0] && cbm_werf_helm_dir(repo_path, out)) {
            return true;
        }
        if (!out[0]) {
            return false;
        }
        cut = strrchr(out, '/');
    }
}

/* Is `rel` a file a release reads as values (an IMPORTS {local_name:
 * valuesFile | values} edge reaches its node)? */
static bool closure_release_values(cbm_store_t *store, const char *project, const char *rel) {
    cbm_node_t *nodes = NULL;
    int count = 0;
    if (cbm_store_find_nodes_by_file(store, project, rel, &nodes, &count) != CBM_STORE_OK) {
        return false;
    }
    bool hit = false;
    for (int i = 0; i < count && !hit; i++) {
        cbm_edge_t *edges = NULL;
        int ne = 0;
        if (cbm_store_find_edges_by_target_type(store, nodes[i].id, "IMPORTS", &edges, &ne) !=
            CBM_STORE_OK) {
            continue;
        }
        for (int j = 0; j < ne && !hit; j++) {
            const char *p = edges[j].properties_json;
            hit = p && (strstr(p, "\"local_name\":\"valuesFile\"") ||
                        strstr(p, "\"local_name\":\"values\""));
        }
        cbm_store_free_edges(edges, ne);
    }
    cbm_store_free_nodes(nodes, count);
    return hit;
}

/* Kubernetes inputs reach past their own file (pass_k8s.c): a kustomization
 * decides which manifests deploy together and in which namespace, a
 * Chart.yaml links other charts, and a manifest's Services select workloads
 * in other files of its bundle. The repair re-runs the K8s pass over its plan
 * only, so a delta touching any of them -- a file that held objects, or holds
 * them now -- declines to the full rebuild. Returns the reason, or NULL. */
static const char *closure_k8s_decline(cbm_store_t *store, const char *project,
                                       const char *repo_path, char **paths, int n_changed,
                                       int n_deleted) {
    for (int i = 0; i < n_changed + n_deleted; i++) {
        const char *rel = paths[i];
        const char *slash = strrchr(rel, '/');
        const char *base = slash ? slash + SKIP_ONE : rel;
        if (cbm_is_kustomize_file(base) || strcmp(base, "Kustomization") == 0) {
            return "k8s_bundle_input_changed";
        }
        /* A werf.yaml names the chart of the `.helm` dir beside it. */
        if (strcmp(base, "Chart.yaml") == 0 || strcmp(base, "Chart.yml") == 0 ||
            strcmp(base, "werf.yaml") == 0 || strcmp(base, "werf.yml") == 0) {
            return "helm_chart_changed";
        }
        /* A chart's values file CONFIGURES it and its templates/ are what it
         * DEPLOYS: edges the K8s pass draws from the chart directory, which a
         * repair of this file alone does not hold. */
        char chart[CBM_SZ_4K];
        if (closure_chart_dir_of(repo_path, rel, chart, sizeof(chart))) {
            size_t cl = strlen(chart);
            const char *in_chart = rel + (cl ? cl + SKIP_ONE : 0);
            if (cbm_helm_values_name(in_chart)) {
                return "helm_values_changed";
            }
            if (strncmp(in_chart, "templates/", strlen("templates/")) == 0) {
                return "helm_template_changed";
            }
        }
        if (strcmp(base, ".env") == 0 && closure_dir_has_compose(repo_path, rel, base)) {
            return "compose_env_changed";
        }
        /* A release's values file -- a kustomization's valuesFile, a Terraform
         * helm_release's file(...) -- feeds the images the release renders,
         * which a repair of the values file alone does not redraw. */
        if (closure_release_values(store, project, rel)) {
            return "helm_release_values_changed";
        }
        cbm_node_t *nodes = NULL;
        int count = 0;
        if (cbm_store_find_nodes_by_file(store, project, rel, &nodes, &count) != CBM_STORE_OK) {
            return "k8s_lookup_failed";
        }
        /* A compose service (pass_docker.c) is a Resource too, but it links
         * only inside its file and to the Images / Dockerfiles every run
         * recomputes: no bundle reaches past it. */
        bool held = false;
        for (int j = 0; j < count && !held; j++) {
            held = nodes[j].label && strcmp(nodes[j].label, "Resource") == 0 &&
                   !(nodes[j].properties_json &&
                     strstr(nodes[j].properties_json, "\"ecosystem\":\"compose\""));
        }
        cbm_store_free_nodes(nodes, count);
        if (held) {
            return "k8s_manifest_changed";
        }
        const char *ext = strrchr(base, '.');
        if (i < n_changed && ext && (strcmp(ext, ".yaml") == 0 || strcmp(ext, ".yml") == 0)) {
            enum { K8S_PEEK = 4096 };
            char path[CBM_SZ_4K];
            snprintf(path, sizeof(path), "%s/%s", repo_path, rel);
            char head[K8S_PEEK + SKIP_ONE];
            size_t n = 0;
            FILE *f = cbm_fopen(path, "rb");
            if (f) {
                n = fread(head, SKIP_ONE, K8S_PEEK, f);
                (void)fclose(f);
            }
            head[n] = '\0';
            if (cbm_is_k8s_manifest(base, head)) {
                return "k8s_manifest_changed";
            }
        }
    }
    return NULL;
}

/* Terraform / OpenTofu / Terragrunt inputs reach past their own file
 * (pass_terraform.c): the files of a module directory resolve each other's
 * references, a module call's source decides which outputs another file of
 * the directory reads, a .tfvars file sets the variables beside it, and a
 * Terragrunt unit includes and reads other .hcl files. The repair recomputes
 * the changed files' edges only, so a delta touching any of them -- an edge
 * held by two unchanged files may hang on it -- declines to the full
 * rebuild. Returns the reason, or NULL. */
static const char *closure_terraform_decline(char **paths, int n) {
    static const char *const exts[] = {".tf", ".tofu", ".tfvars", ".hcl"};
    for (int i = 0; i < n; i++) {
        const char *slash = strrchr(paths[i], '/');
        const char *dot = strrchr(slash ? slash + SKIP_ONE : paths[i], '.');
        for (size_t k = 0; dot && k < sizeof(exts) / sizeof(exts[0]); k++) {
            if (strcmp(dot, exts[k]) == 0) {
                return "terraform_input_changed";
            }
        }
    }
    return NULL;
}
#endif

/* Read repo_path/rel whole (bounded); NULL when absent, unreadable or too
 * large to be a schema or resolver file worth scanning. */
enum { CLOSURE_GQL_SCAN_MAX = 16 * 1024 * 1024 };

static char *closure_gql_read(const char *repo_path, const char *rel, size_t *len) {
    char path[CBM_SZ_4K];
    int n = snprintf(path, sizeof(path), "%s/%s", repo_path ? repo_path : "", rel);
    FILE *f = n > 0 && (size_t)n < sizeof(path) ? cbm_fopen(path, "rb") : NULL;
    if (!f) {
        return NULL;
    }
    char *buf = NULL;
    long size = fseek(f, 0, SEEK_END) == 0 ? ftell(f) : -1;
    if (size >= 0 && size <= CLOSURE_GQL_SCAN_MAX && fseek(f, 0, SEEK_SET) == 0) {
        buf = malloc((size_t)size + SKIP_ONE);
        *len = buf ? fread(buf, SKIP_ONE, (size_t)size, f) : 0;
        if (buf) {
            buf[*len] = '\0';
            buf = cbm_source_text(CBM_SOURCE_MALLOC, buf, len, SKIP_ONE);
        }
    }
    (void)fclose(f);
    return buf;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* One integer from a store query binding (project, rel); -1 on error. */
static int closure_gql_store_count(cbm_store_t *store, const char *sql, const char *project,
                                   const char *rel) {
    sqlite3 *db = store ? cbm_store_get_db(store) : NULL;
    sqlite3_stmt *st = NULL;
    int count = CBM_NOT_FOUND;
    if (db && sqlite3_prepare_v2(db, sql, CBM_NOT_FOUND, &st, NULL) == SQLITE_OK &&
        sqlite3_bind_text(st, SKIP_ONE, project, CBM_NOT_FOUND, SQLITE_STATIC) == SQLITE_OK &&
        (!rel || sqlite3_bind_text(st, PAIR_LEN, rel, CBM_NOT_FOUND, SQLITE_STATIC) == SQLITE_OK) &&
        sqlite3_step(st) == SQLITE_ROW) {
        count = sqlite3_column_int(st, 0);
    }
    sqlite3_finalize(st);
    return count;
}

/* What a closure plan must know about GraphQL in the project: the gqlgen
 * resolver packages (directories holding `*.resolvers.go` or `resolver.go`,
 * plus every gqlgen config's resolver package). Directories keep their
 * trailing '/'. */
typedef struct {
    char **dirs;
    int dir_count;
    int dir_cap;
} closure_gql_facts_t;

static void closure_gql_add_dir(closure_gql_facts_t *f, const char *dir, size_t len) {
    for (int i = 0; i < f->dir_count; i++) {
        if (strlen(f->dirs[i]) == len && strncmp(f->dirs[i], dir, len) == 0) {
            return;
        }
    }
    if (f->dir_count == f->dir_cap) {
        int cap = f->dir_cap ? f->dir_cap * PAIR_LEN : CBM_SZ_16;
        char **grown = realloc(f->dirs, (size_t)cap * sizeof(*grown));
        if (!grown) {
            return;
        }
        f->dirs = grown;
        f->dir_cap = cap;
    }
    char *copy = malloc(len + SKIP_ONE);
    if (copy) {
        memcpy(copy, dir, len);
        copy[len] = '\0';
        f->dirs[f->dir_count++] = copy;
    }
}

static void closure_gql_note_path(closure_gql_facts_t *f, const char *repo_path, const char *rel) {
    if (!rel) {
        return;
    }
    const char *slash = strrchr(rel, '/');
    size_t dl = slash ? (size_t)(slash - rel) + SKIP_ONE : 0;
    size_t len = strlen(rel);
    static const char SUFFIX[] = ".resolvers.go";
    if ((len > sizeof(SUFFIX) - SKIP_ONE &&
                strcmp(rel + len - (sizeof(SUFFIX) - SKIP_ONE), SUFFIX) == 0) ||
               strcmp(rel + dl, "resolver.go") == 0) {
        closure_gql_add_dir(f, rel, dl);
    } else if (cbm_gqlgen_is_config_path(rel)) {
        cbm_gqlgen_config_t cfg;
        if (cbm_gqlgen_config_load(repo_path, rel, &cfg) == 0) {
            if (cfg.resolver_pkg) {
                closure_gql_add_dir(f, cfg.resolver_pkg, strlen(cfg.resolver_pkg));
            }
            cbm_gqlgen_config_free(&cfg);
        }
    }
}

static void closure_gql_facts_free(closure_gql_facts_t *f) {
    for (int i = 0; i < f->dir_count; i++) {
        free(f->dirs[i]);
    }
    free(f->dirs);
}

/* The schema nodes the route pass reads from a GraphQL file: types, fields
 * and `schema` definitions. */
#define CLOSURE_GQL_SCHEMA_NODE                                                                   \
    "(label IN ('Class', 'Field') OR (label = 'Module' AND "                                    \
    "instr(properties, '\"graphql_schema_') > 0))"

/* Does a GraphQL file define schema, before (the stored index) or after
 * (its current text) the change? Operation-only documents do not. -1 on a
 * store error. */
static int closure_gql_schema_file(cbm_store_t *store, const char *project,
                                   const char *repo_path, const char *rel) {
    int stored = closure_gql_store_count(store,
                                         "SELECT EXISTS(SELECT 1 FROM nodes WHERE project = ?1 AND "
                                         "file_path = ?2 AND " CLOSURE_GQL_SCHEMA_NODE ")",
                                         project, rel);
    if (stored != 0) {
        return stored;
    }
    size_t len = 0;
    char *text = closure_gql_read(repo_path, rel, &len);
    bool defines = text && cbm_graphql_text_defines_schema(text, len);
    free(text);
    return defines ? SKIP_ONE : 0;
}

/* Does a Go file declare methods that decide Routes' HANDLES, before or
 * after the change? A gqlgen marker file (`resolver.go`, `*.resolvers.go`)
 * with any method makes its package a resolver package (pass_route_nodes.c,
 * gql_heuristic_dirs); any other file counts only methods on a `...Resolver`
 * receiver. -1 on a store error. */
static int closure_gql_resolver_file(cbm_store_t *store, const char *project,
                                     const char *repo_path, const char *rel) {
    static const char SUFFIX[] = ".resolvers.go";
    const char *slash = strrchr(rel, '/');
    const char *base = slash ? slash + SKIP_ONE : rel;
    size_t bl = strlen(base);
    bool marker = strcmp(base, "resolver.go") == 0 ||
                  (bl > sizeof(SUFFIX) - SKIP_ONE &&
                   strcmp(base + bl - (sizeof(SUFFIX) - SKIP_ONE), SUFFIX) == 0);
    int stored = closure_gql_store_count(
        store,
        marker ? "SELECT EXISTS(SELECT 1 FROM nodes WHERE project = ?1 AND file_path = ?2 AND "
                 "label = 'Method')"
               : "SELECT EXISTS(SELECT 1 FROM nodes WHERE project = ?1 AND file_path = ?2 AND "
                 "label = 'Method' AND instr(qualified_name, 'Resolver.') > 0)",
        project, rel);
    if (stored != 0) {
        return stored;
    }
    size_t len = 0;
    char *text = closure_gql_read(repo_path, rel, &len);
    bool has = text && cbm_go_text_has_method(text, len, marker ? NULL : "Resolver");
    free(text);
    return has ? SKIP_ONE : 0;
}

/* GraphQL field-path Routes and their HANDLES (pass_route_nodes.c) are
 * computed from the whole schema, its gqlgen config and resolver packages
 * by a full-index pass that a closure repair does not run: a re-parsed
 * schema file would lose its Routes, a re-parsed resolver file its HANDLES.
 * Called on the changed paths and again on the completed closure (a
 * surface change can pull an unchanged resolver file in). Only a file that
 * can change Routes or HANDLES declines to the full rebuild: a GraphQL file
 * that defines (or defined) schema, and, in a project with schema, a gqlgen
 * config or a Go file in a resolver package that declares (or declared)
 * methods deciding HANDLES (closure_gql_resolver_file). An operation-only
 * document or a helper beside the resolvers repairs in place. GraphQL files
 * are recognized by language, so user extension mappings count; a project
 * with none stops before any store query. Returns the reason, or NULL. */
static const char *closure_graphql_decline(cbm_store_t *store, const char *project,
                                           const char *repo_path, char **paths, int n,
                                           const cbm_file_hash_t *stored, int stored_count,
                                           const cbm_file_info_t *files, int file_count) {
    const char *reason = NULL;
    bool any_go_or_config = false;
    for (int i = 0; i < n && !reason; i++) {
        CBMLanguage lang = cbm_language_for_filename(paths[i]);
        if (lang == CBM_LANG_GRAPHQL) {
            int schema = closure_gql_schema_file(store, project, repo_path, paths[i]);
            reason = schema < 0 ? "graphql_store_error"
                     : schema   ? "graphql_schema_changed"
                                : NULL;
        } else if (lang == CBM_LANG_GO || cbm_gqlgen_is_config_path(paths[i])) {
            any_go_or_config = true;
        }
    }
    if (reason || !any_go_or_config) {
        return reason;
    }
    /* The project's schema, as stored: any stored GraphQL file holding
     * schema nodes (a schema file this change adds or edits declined
     * above). */
    int has_schema = 0;
    for (int i = 0; i < stored_count && has_schema == 0; i++) {
        if (cbm_language_for_filename(stored[i].rel_path) == CBM_LANG_GRAPHQL) {
            has_schema = closure_gql_store_count(
                store,
                "SELECT EXISTS(SELECT 1 FROM nodes WHERE project = ?1 AND file_path = ?2 AND "
                CLOSURE_GQL_SCHEMA_NODE ")",
                project, stored[i].rel_path);
        }
    }
    if (has_schema <= 0) {
        return has_schema < 0 ? "graphql_store_error" : NULL;
    }
    closure_gql_facts_t facts = {0};
    for (int i = 0; i < stored_count + file_count; i++) {
        closure_gql_note_path(&facts, repo_path,
                              i < stored_count ? stored[i].rel_path
                                               : files[i - stored_count].rel_path);
    }
    for (int i = 0; i < n && !reason; i++) {
        const char *slash = strrchr(paths[i], '/');
        size_t dl = slash ? (size_t)(slash - paths[i]) + SKIP_ONE : 0;
        if (cbm_gqlgen_is_config_path(paths[i])) {
            reason = "graphql_config_changed";
            break;
        }
        if (cbm_language_for_filename(paths[i]) != CBM_LANG_GO) {
            continue;
        }
        for (int d = 0; !reason && d < facts.dir_count; d++) {
            if (strlen(facts.dirs[d]) == dl && strncmp(facts.dirs[d], paths[i], dl) == 0) {
                int resolver = closure_gql_resolver_file(store, project, repo_path, paths[i]);
                reason = resolver < 0 ? "graphql_store_error"
                         : resolver   ? "graphql_resolver_changed"
                                      : NULL;
                break;
            }
        }
    }
    closure_gql_facts_free(&facts);
    return reason;
}
#endif

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* A role's defaults/ or vars/ main.yml (.yaml): the lists a kube task's loop
 * reads (pass_ansible.c, an_role_list) -- a roles/<name> component before. */
static bool closure_ansible_role_vars(const char *rel) {
    static const char *const TAILS[] = {"/defaults/main.yml", "/defaults/main.yaml",
                                        "/vars/main.yml", "/vars/main.yaml"};
    static const char ROLES[] = "roles/";
    size_t n = strlen(rel);
    for (size_t k = 0; k < sizeof(TAILS) / sizeof(TAILS[0]); k++) {
        size_t tl = strlen(TAILS[k]);
        if (n <= tl || strcmp(rel + n - tl, TAILS[k]) != 0) {
            continue;
        }
        const char *end = rel + n - tl; /* the role directory: rel up to end */
        for (const char *p = rel; (p = strstr(p, ROLES)) != NULL && p < end; p++) {
            if ((p == rel || p[-SKIP_ONE] == '/') && p + sizeof(ROLES) - SKIP_ONE < end) {
                return true;
            }
        }
    }
    return false;
}

/* Does `rel` hold Ansible tasks (a Function {source: ansible})? -1 on a
 * lookup error. */
static int closure_holds_ansible_tasks(cbm_store_t *store, const char *project, const char *rel) {
    cbm_node_t *nodes = NULL;
    int count = 0;
    if (cbm_store_find_nodes_by_file(store, project, rel, &nodes, &count) != CBM_STORE_OK) {
        return -SKIP_ONE;
    }
    int held = 0;
    for (int j = 0; j < count && !held; j++) {
        held = nodes[j].label && strcmp(nodes[j].label, "Function") == 0 &&
               nodes[j].properties_json &&
               strstr(nodes[j].properties_json, "\"source\":\"ansible\"") != NULL;
    }
    cbm_store_free_nodes(nodes, count);
    return held;
}

/* Ansible (pass_ansible.c): a task's notify CALLS the handlers of its role
 * in another file, whether a file is Ansible at all can hang on another
 * file's include, and what a kube task DEPLOYS on the lists of its role's
 * defaults / vars. The repair recomputes the changed files only, so a
 * changed or deleted file that held Ansible tasks, a changed YAML file whose
 * top level is a sequence (it may be Ansible now), or a changed or deleted
 * role defaults / vars main file declines to the full rebuild. Returns the
 * reason, or NULL. */
static const char *closure_ansible_decline(cbm_store_t *store, const char *project,
                                           const char *repo_path, char **paths, int n_changed,
                                           int n_deleted) {
    for (int i = 0; i < n_changed + n_deleted; i++) {
        const char *rel = paths[i];
        if (closure_ansible_role_vars(rel)) {
            return "ansible_role_vars_changed";
        }
        int held = closure_holds_ansible_tasks(store, project, rel);
        if (held != 0) {
            return held < 0 ? "ansible_lookup_failed" : "ansible_tasks_changed";
        }
        const char *dot = strrchr(rel, '.');
        if (i >= n_changed || !dot || (strcmp(dot, ".yaml") != 0 && strcmp(dot, ".yml") != 0)) {
            continue;
        }
        char path[CBM_SZ_4K];
        snprintf(path, sizeof(path), "%s/%s", repo_path, rel);
        FILE *f = cbm_fopen(path, "rb");
        if (!f) {
            continue;
        }
        (void)fseek(f, 0, SEEK_END);
        long size = ftell(f);
        (void)fseek(f, 0, SEEK_SET);
        char *text = size > 0 && size <= cbm_max_file_bytes()
                         ? cbm_alloc(CBM_MEM_CLASS_OTHER, (size_t)size + SKIP_ONE)
                         : NULL;
        size_t got = text ? fread(text, SKIP_ONE, (size_t)size, f) : 0;
        (void)fclose(f);
        if (text) {
            text[got] = '\0';
        }
        bool sequence = text && cbm_ansible_is_sequence(text);
        cbm_free(CBM_MEM_CLASS_OTHER, text);
        if (sequence) {
            return "ansible_content_changed";
        }
    }
    return NULL;
}

/* A file holding Ansible tasks that the repair would re-walk as a dependent
 * (an edge of it reaches a changed or deleted file: a deleted template its
 * task DEPLOYS) is walked without the files its edges are drawn from --
 * its role's defaults / vars, handlers, included task files -- which are
 * outside the closure: it would lose those edges, or keep a dropped one's
 * fallback undrawn. Declines to the full rebuild. Returns the reason, or
 * NULL. */
static const char *closure_ansible_dependent_decline(cbm_store_t *store, const char *project,
                                                     char **dependents, int count) {
    for (int i = 0; i < count; i++) {
        int held = closure_holds_ansible_tasks(store, project, dependents[i]);
        if (held != 0) {
            return held < 0 ? "ansible_lookup_failed" : "ansible_dependent";
        }
    }
    return NULL;
}
#endif

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The env join (envjoin.rs) reads each image's files from its
 * Dockerfile's Module, stored with the ignore patterns of its context: an
 * ignore file changing, or a deletion of a file an image copies (which
 * context a Dockerfile's sources resolve in can follow it), declines to the
 * full rebuild. closure_image_gains_file checks new files. Returns the
 * reason, or NULL. */
static const char *closure_envjoin_decline(cbm_store_t *store, const char *project, char **paths,
                                           int n_changed, int n_deleted) {
    for (int i = 0; i < n_changed + n_deleted; i++) {
        const char *slash = strrchr(paths[i], '/');
        const char *base = slash ? slash + SKIP_ONE : paths[i];
        size_t bl = strlen(base);
        size_t sl = strlen(".dockerignore");
        if (bl >= sl && strcmp(base + bl - sl, ".dockerignore") == 0) {
            return "dockerignore_changed";
        }
    }
    int held = cbm_delta_image_holds_any(store, project, (const char *const *)paths + n_changed,
                                         n_deleted);
    return held > 0 ? "image_file_deleted" : held < 0 ? "image_lookup_failed" : NULL;
}

/* An image copies whole folders, so a new file beside a file that an image
 * holds may enter it, and only a full build reads the COPY lines again. */
static const char *closure_image_gains_file(cbm_store_t *store, const char *project, char **paths,
                                            int n_changed, const cbm_file_hash_t *stored,
                                            int stored_count, const CBMHashTable *known) {
    for (int i = 0; i < n_changed; i++) {
        const char *rel = paths[i];
        if (cbm_ht_get(known, rel)) {
            continue;
        }
        size_t top = strcspn(rel, "/");
        const char **near = calloc((size_t)stored_count + SKIP_ONE, sizeof(*near));
        if (!near) {
            return "alloc";
        }
        int count = 0;
        for (int j = 0; j < stored_count; j++) {
            const char *other = stored[j].rel_path;
            if (!strchr(other, '/') || (rel[top] == '/' && strncmp(other, rel, top + 1) == 0)) {
                near[count++] = other;
            }
        }
        int held = cbm_delta_image_holds_any(store, project, near, count);
        free(near);
        if (held != 0) {
            return held < 0 ? "image_lookup_failed" : "image_file_added";
        }
    }
    return NULL;
}

/* rel's directory prefix of len bytes as the plain Folder QN, in the arena. */
static char *closure_prefix_folder_qn(CBMArena *a, const char *project, const char *rel,
                                      size_t len) {
    char *dir = cbm_arena_strndup(a, rel, len);
    return dir ? cbm_fqn_folder(a, project, dir) : NULL;
}

/* A deleted file that took part in a stem collision (cbm_stem_marks_t)
 * changes which side carries the mark: its own Module QN was a Folder's, or
 * a directory above it -- which it may empty, or leave without its last
 * Java/Go file -- holds another file's Module QN. Only a full rebuild
 * re-spells the survivors. Both sides are read from the files before the
 * deletion (discovered plus deleted); a deleted file's language is unknown,
 * so it counts as a stem file either way. */
static const char *closure_stem_mark_decline(const char *project, const cbm_file_info_t *files,
                                             int file_count, char **deleted, int n_deleted,
                                             char **changed, int n_changed,
                                             const CBMHashTable *stored_paths) {
    bool any_added = false;
    for (int i = 0; i < n_changed && !any_added; i++) {
        any_added = !cbm_ht_get(stored_paths, changed[i]);
    }
    if (n_deleted <= 0 && !any_added) {
        return NULL;
    }
    CBMArena a;
    cbm_arena_init(&a);
    CBMHashTable *folders = cbm_ht_create(CBM_SZ_256); /* plain Folder QNs */
    CBMHashTable *stems = cbm_ht_create(CBM_SZ_256);   /* Module QNs outside Java/Go */
    for (int i = 0; i < file_count + n_deleted; i++) {
        const char *rel = i < file_count ? files[i].rel_path : deleted[i - file_count];
        if (!rel) {
            continue;
        }
        bool dir_module = i < file_count &&
                          (files[i].language == CBM_LANG_JAVA || files[i].language == CBM_LANG_GO);
        char *qn = dir_module ? NULL : cbm_fqn_module(&a, project, rel);
        if (qn) {
            cbm_ht_set(stems, qn, qn);
        }
        for (const char *s = strchr(rel, '/'); s; s = strchr(s + SKIP_ONE, '/')) {
            char *fqn = closure_prefix_folder_qn(&a, project, rel, (size_t)(s - rel));
            if (fqn) {
                cbm_ht_set(folders, fqn, fqn);
            }
        }
    }
    const char *decline = NULL;
    for (int i = 0; i < n_deleted + n_changed && !decline; i++) {
        const char *rel = i < n_deleted ? deleted[i] : changed[i - n_deleted];
        if (i >= n_deleted && cbm_ht_get(stored_paths, rel)) {
            continue;
        }
        char *own = cbm_fqn_module(&a, project, rel);
        if (own && cbm_ht_get(folders, own)) {
            decline = "stem_mark_changed";
        }
        for (const char *s = strchr(rel, '/'); s && !decline; s = strchr(s + SKIP_ONE, '/')) {
            char *fqn = closure_prefix_folder_qn(&a, project, rel, (size_t)(s - rel));
            if (fqn && cbm_ht_get(stems, fqn)) {
                decline = "stem_mark_changed";
            }
        }
    }
    cbm_ht_free(folders);
    cbm_ht_free(stems);
    cbm_arena_destroy(&a);
    return decline;
}
#endif

/* The module name that the parsers give a file. For `.env` it differs from
 * cbm_pipeline_fqn_module, which takes the whole name for an extension. */
char *cbm_pipeline_parsed_module(const char *project, const char *rel_path) {
    CBMArena arena;
    cbm_arena_init(&arena);
    const char *name = cbm_fqn_module(&arena, project, rel_path);
    char *copy = name ? strdup(name) : NULL;
    cbm_arena_destroy(&arena);
    return copy;
}

/* A file for repair_refusals.rs, and whether its folder is its module. */
static const char *stem_mark_file(const void *data, int index, bool *folder_is_module) {
    const cbm_file_info_t *file = (const cbm_file_info_t *)data + index;
    *folder_is_module = file->language == CBM_LANG_JAVA || file->language == CBM_LANG_GO;
    return file->rel_path;
}

static const char *refuse_stem_marks(const char *project, const cbm_file_info_t *files,
                                     int file_count, char *const *deleted, int n_deleted,
                                     char *const *changed, int n_changed,
                                     const CBMHashTable *stored_paths) {
    const char **touched = calloc((size_t)n_deleted + n_changed + SKIP_ONE, sizeof(*touched));
    if (!touched) {
        return "alloc";
    }
    int count = 0;
    for (int i = 0; i < n_deleted; i++) {
        touched[count++] = deleted[i];
    }
    for (int i = 0; i < n_changed; i++) {
        if (!cbm_ht_get(stored_paths, changed[i])) {
            touched[count++] = changed[i];
        }
    }
    const char *reason = cbm_rust_refuse_stem_marks(project, files, stem_mark_file, file_count,
                                                    touched, n_deleted, count);
    free(touched);
    return reason;
}

/* A Python file whose namespace metadata changed, or is unreadable, declines
 * the closure before any hash cutoff: its importers' bindings follow the
 * namespace order. A deleted file passes NULL for fresh_json. */
const char *cbm_closure_namespace_decline(const char *stored_json, const char *fresh_json) {
    int change = cbm_lsp_surface_python_change(stored_json, fresh_json);
    if (change < 0) {
        return "python_namespace_metadata_invalid";
    }
    if (change > 0) {
        return "python_namespace_changed";
    }
    /* Imports of a package follow the list of the files that declare it. */
    CBMArena arena;
    cbm_arena_init(&arena);
    const char *before = cbm_lsp_surface_package(&arena, stored_json);
    const char *after = cbm_lsp_surface_package(&arena, fresh_json);
    bool moved = strcmp(before ? before : "", after ? after : "") != 0;
    cbm_arena_destroy(&arena);
    return moved ? "package_changed" : NULL;
}

extern bool mori_closure_swift_metadata_current(bool metadata_current,
                                                const cbm_file_hash_t *stored, int stored_count,
                                                const cbm_file_hash_t *fresh, int fresh_count);

/* Matches ManifestDelta in closure_plan.rs. Output paths borrow the input rows. */
typedef struct {
    const cbm_file_hash_t *stored, *fresh;
    const char *semantic_input_prefix;
    const char *git_context_path;
    char **paths; /* capacity stored_count + fresh_count */
    int stored_count, fresh_count;
    int changed_count, deleted_count;
    bool git_only;
} closure_manifest_delta_t;

typedef bool (*closure_path_fn)(void *context, const char *path);
extern const char *mori_closure_classify_manifest(closure_manifest_delta_t *delta, void *context,
                                                  closure_path_fn discovered,
                                                  closure_path_fn try_seed_alias,
                                                  closure_path_fn closed);

typedef struct {
    CBMHashTable *files_by_path;
    CBMHashTable *closure_set;
    const cbm_file_info_t *files;
    int file_count;
    const cbm_path_alias_collection_t *aliases;
    const cbm_pipeline_t *pipeline;
} closure_manifest_context_t;

static bool closure_manifest_discovered(void *data, const char *path) {
    const closure_manifest_context_t *context = data;
    return cbm_ht_get(context->files_by_path, path) != NULL;
}

/* Did the scan leave the file out only because Mori may not read it or a folder
 * above it? */
static bool closure_path_closed(const cbm_pipeline_t *pipeline, const char *path) {
    cbm_ignored_file_t *left_out = NULL;
    int count = 0;
    cbm_pipeline_get_ignored(pipeline, &left_out, &count, NULL);
    for (int i = 0; i < count; i++) {
        size_t length = strlen(left_out[i].rel_path);
        if (strncmp(left_out[i].rel_path, path, length) == 0 &&
            (path[length] == '\0' || path[length] == '/') &&
            strcmp(left_out[i].reason, "no-permission") == 0) {
            return true;
        }
    }
    return false;
}

/* The same question for the comparison of the lists. */
static bool closure_manifest_closed(void *data, const char *path) {
    const closure_manifest_context_t *context = data;
    return closure_path_closed(context->pipeline, path);
}

static bool closure_manifest_seed_alias(void *data, const char *path) {
    const closure_manifest_context_t *context = data;
    if (!closure_is_alias_config(context->aliases, path)) {
        return false;
    }
    closure_seed_governed(context->closure_set, context->files, context->file_count, path);
    return true;
}

typedef struct {
    cbm_pipeline_t *pipeline;
    cbm_store_t *store;
    const char *project;
    cbm_file_info_t *files;
    int file_count;
    const cbm_file_hash_t *stored;
    int stored_count;
    const cbm_file_hash_t *fresh;
    int fresh_count;
    closure_plan_t *plan;
    struct timespec started;

    CBMHashTable *files_by_path;
    CBMHashTable *closure_set;
    CBMHashTable *removed_names;
    CBMHashTable *row_deps;
    CBMHashTable *stored_paths; /* files of the previous generation */
    closure_names_t names;
    closure_names_t go_methods; /* qualified names of those with other values */
    char **changed_paths;
    int n_changed;
    int n_deleted;
    char **dependents;
    int dependent_count;
    char **line_docs;
    int line_doc_count;
    cbm_lsp_surface_row_t *probe_rows;
    int probe_count;
    cbm_file_info_t *probe_files;
    cbm_path_alias_collection_t *plan_aliases;
    cbm_rust_modules_t *rust_modules; /* of the stored rows, for the edge writers */
    int n_surface_changed;
    int n_row_dependents;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    const cbm_closure_members_test_input_t *member_test;
    /* Where the dependents of each step end: a stored link, a Go value, a name. */
    int linked_end, value_end, named_end;
#endif
} closure_plan_run_t;

typedef const char *(*closure_plan_check_fn)(closure_plan_run_t *);

typedef struct {
    int budget_floor_files;
    int budget_percent;
    closure_plan_check_fn classify_manifest;
    closure_plan_check_fn check_doc_scope;
    closure_plan_check_fn check_k8s;
    closure_plan_check_fn check_terraform;
    closure_plan_check_fn check_graphql;
    closure_plan_check_fn check_ansible;
    closure_plan_check_fn check_stem_marks;
    closure_plan_check_fn check_env_join;
    closure_plan_check_fn probe_surfaces_and_dependents;
    closure_plan_check_fn find_name_users;
    closure_plan_check_fn find_edge_writers;
    closure_plan_check_fn check_infra_dependents;
    closure_plan_check_fn expand_members;
    int (*member_count)(const closure_plan_run_t *);
    const char *(*materialize)(closure_plan_run_t *, int);
    closure_plan_check_fn check_graphql_plan;
    int (*finish)(closure_plan_run_t *, const char *);
} closure_plan_ops_t;

extern int mori_closure_plan(closure_plan_run_t *run, const closure_plan_ops_t *ops,
                             int file_count);

static const char *closure_plan_classify_manifest(closure_plan_run_t *run) {
    memset(run->plan, 0, sizeof(*run->plan));
    cbm_clock_gettime(CLOCK_MONOTONIC, &run->started);

    /* Index the discovery list by rel_path. */
    run->files_by_path = cbm_ht_create((size_t)run->file_count * PAIR_LEN + CBM_SZ_64);
    run->closure_set = cbm_ht_create(CBM_SZ_64);
    /* names a changed or deleted file no longer declares (doc-link rows) */
    run->removed_names = cbm_ht_create(CBM_SZ_64);
    run->row_deps = cbm_ht_create(CBM_SZ_64);
    run->stored_paths = cbm_ht_create((size_t)run->stored_count * PAIR_LEN + CBM_SZ_64);
    cbm_arena_init(&run->names.arena);
    cbm_arena_init(&run->go_methods.arena);
    if (!run->files_by_path || !run->closure_set || !run->removed_names || !run->row_deps ||
        !run->stored_paths) {
        return "alloc";
    }
    for (int i = 0; i < run->stored_count; i++) {
        cbm_ht_set(run->stored_paths, run->stored[i].rel_path, (void *)run->stored[i].rel_path);
    }
    for (int i = 0; i < run->file_count; i++) {
        cbm_ht_set(run->files_by_path, run->files[i].rel_path, &run->files[i]);
    }
    run->changed_paths =
        calloc((size_t)run->fresh_count + (size_t)run->stored_count, sizeof(*run->changed_paths));
    if (!run->changed_paths) {
        return "alloc";
    }
    run->plan_aliases =
        cbm_load_path_aliases_excluded(cbm_pipeline_repo_path(run->pipeline), NULL, 0);
    closure_manifest_context_t manifest_context = {
        .files_by_path = run->files_by_path,
        .closure_set = run->closure_set,
        .files = run->files,
        .file_count = run->file_count,
        .aliases = run->plan_aliases,
        .pipeline = run->pipeline,
    };
    closure_manifest_delta_t delta = {
        .stored = run->stored,
        .fresh = run->fresh,
        .semantic_input_prefix = CBM_SEMANTIC_INPUT_PREFIX,
        .git_context_path = CBM_SEMANTIC_INPUT_GIT_CONTEXT,
        .paths = run->changed_paths,
        .stored_count = run->stored_count,
        .fresh_count = run->fresh_count,
    };
    const char *decline =
        mori_closure_classify_manifest(&delta, &manifest_context, closure_manifest_discovered,
                                       closure_manifest_seed_alias, closure_manifest_closed);
    cbm_log_info("incremental.closure_manifest", "implementation", "rust", "outcome",
                 decline ? decline : "classified");
    if (decline) {
        return decline;
    }
    run->n_changed = delta.changed_count;
    run->n_deleted = delta.deleted_count;
    run->plan->git_only = delta.git_only;
    return NULL;
}

static const char *closure_plan_check_doc_scope(closure_plan_run_t *run) {
    /* A doc-link scope input scopes files other than itself and has no scope
     * blob the surface comparison below could judge. */
    for (int i = 0; i < run->n_changed + run->n_deleted; i++) {
        if (cbm_doclinks_is_scope_input(run->changed_paths[i])) {
            return "doc_scope_input_changed";
        }
    }
    return NULL;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that project_disk.rs replaces, for comparison. */
bool cbm_pipeline_test_refusal_ask(const char *repo_path, int what, const char *text) {
    const char *slash = strrchr(text, '/');
    const char *base = slash ? slash + SKIP_ONE : text;
    switch (what) {
    case CBM_REFUSAL_WERF_CHART:
        return cbm_werf_helm_dir_in_c(repo_path, text);
    case CBM_REFUSAL_HELM_VALUES:
        return cbm_helm_values_name_in_c(text);
    case CBM_REFUSAL_KUSTOMIZATION:
        return cbm_is_kustomize_file_in_c(text);
    case CBM_REFUSAL_COMPOSE_BESIDE:
        return closure_dir_has_compose(repo_path, text, base);
    case CBM_REFUSAL_GRAPHQL_FILE:
        return cbm_language_for_filename(text) == CBM_LANG_GRAPHQL;
    case CBM_REFUSAL_GO_FILE:
        return cbm_language_for_filename(text) == CBM_LANG_GO;
    case CBM_REFUSAL_GQLGEN_CONFIG:
        return cbm_gqlgen_is_config_path_in_c(text);
    case CBM_REFUSAL_SCHEMA:
    case CBM_REFUSAL_METHOD:
    case CBM_REFUSAL_RESOLVER_METHOD: {
        size_t len = 0;
        char *all = closure_gql_read(repo_path, text, &len);
        bool found = all && (what == CBM_REFUSAL_SCHEMA
                                 ? cbm_graphql_text_defines_schema_in_c(all, len)
                                 : cbm_go_text_has_method_in_c(
                                       all, len, what == CBM_REFUSAL_METHOD ? NULL : "Resolver"));
        free(all);
        return found;
    }
    case CBM_REFUSAL_EXISTS:
    case CBM_REFUSAL_MANIFEST:
    case CBM_REFUSAL_TASK_LIST:
        break;
    default:
        return false;
    }
    char path[CBM_SZ_4K];
    snprintf(path, sizeof(path), "%s/%s", repo_path, text);
    if (what == CBM_REFUSAL_EXISTS) {
        return cbm_file_exists(path);
    }
    FILE *f = cbm_fopen(path, "rb");
    if (!f) {
        return false;
    }
    if (what == CBM_REFUSAL_MANIFEST) {
        enum { K8S_PEEK = 4096 };
        char head[K8S_PEEK + SKIP_ONE];
        head[fread(head, SKIP_ONE, K8S_PEEK, f)] = '\0';
        (void)fclose(f);
        return cbm_is_k8s_manifest_in_c(base, head);
    }
    (void)fseek(f, 0, SEEK_END);
    long size = ftell(f);
    (void)fseek(f, 0, SEEK_SET);
    char *all = size > 0 && size <= cbm_max_file_bytes()
                    ? cbm_alloc(CBM_MEM_CLASS_OTHER, (size_t)size + SKIP_ONE)
                    : NULL;
    size_t got = all ? fread(all, SKIP_ONE, (size_t)size, f) : 0;
    (void)fclose(f);
    if (all) {
        all[got] = '\0';
    }
    bool list = all && cbm_ansible_is_sequence(all);
    cbm_free(CBM_MEM_CLASS_OTHER, all);
    return list;
}
#endif

static const char *refuse_graphql(cbm_store_t *store, const char *project, const char *repo_path,
                                  const char *const *paths, int count,
                                  const cbm_file_hash_t *stored, int stored_count,
                                  const cbm_file_info_t *files, int file_count) {
    const char **known = calloc((size_t)stored_count + file_count + SKIP_ONE, sizeof(*known));
    if (!known) {
        return "alloc";
    }
    for (int i = 0; i < stored_count; i++) {
        known[i] = stored[i].rel_path;
    }
    for (int i = 0; i < file_count; i++) {
        known[stored_count + i] = files[i].rel_path;
    }
    const char *reason = cbm_rust_refuse_graphql(store, project, repo_path, paths, count, known,
                                                 stored_count, file_count);
    free(known);
    return reason;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The rules of repair_refusals.rs in Rust or in C, for comparison. */
const char *cbm_pipeline_test_refuse(bool rust, cbm_test_refusal_t rule, cbm_store_t *store,
                                     const char *project, const char *repo_path, char **paths,
                                     int changed, int deleted, const cbm_file_hash_t *stored,
                                     int stored_count, const cbm_file_info_t *files,
                                     int file_count) {
    const char *const *list = (const char *const *)paths;
    int count = changed + deleted;
    switch (rule) {
    case CBM_TEST_REFUSE_KUBERNETES:
        return rust ? cbm_rust_refuse_kubernetes(store, project, repo_path, list, changed, count)
                    : closure_k8s_decline(store, project, repo_path, paths, changed, deleted);
    case CBM_TEST_REFUSE_GRAPHQL:
        return rust ? refuse_graphql(store, project, repo_path, list, count, stored, stored_count,
                                     files, file_count)
                    : closure_graphql_decline(store, project, repo_path, paths, count, stored,
                                              stored_count, files, file_count);
    case CBM_TEST_REFUSE_STEM_MARKS: {
        CBMHashTable *known = cbm_ht_create((size_t)stored_count + SKIP_ONE);
        for (int i = 0; known && i < stored_count; i++) {
            cbm_ht_set(known, stored[i].rel_path, (void *)stored[i].rel_path);
        }
        const char *reason =
            (rust ? refuse_stem_marks(project, files, file_count, paths + changed, deleted, paths,
                                      changed, known)
                  : closure_stem_mark_decline(project, files, file_count, paths + changed, deleted,
                                              paths, changed, known));
        cbm_ht_free(known);
        return reason;
    }
    case CBM_TEST_REFUSE_IMAGE: {
        if (rust) {
            return cbm_rust_refuse_image(store, project, list, changed, count, stored,
                                         stored_count);
        }
        CBMHashTable *known = cbm_ht_create((size_t)stored_count + SKIP_ONE);
        for (int i = 0; known && i < stored_count; i++) {
            cbm_ht_set(known, stored[i].rel_path, (void *)stored[i].rel_path);
        }
        const char *reason =
            closure_image_gains_file(store, project, paths, changed, stored, stored_count, known);
        cbm_ht_free(known);
        return reason ? reason : closure_envjoin_decline(store, project, paths, changed, deleted);
    }
    case CBM_TEST_REFUSE_TERRAFORM:
        return rust ? cbm_rust_refuse_terraform(list, count)
                    : closure_terraform_decline(paths, count);
    case CBM_TEST_REFUSE_ANSIBLE:
        return rust ? cbm_rust_refuse_ansible(store, project, repo_path, list, changed, count)
                    : closure_ansible_decline(store, project, repo_path, paths, changed, deleted);
    default:
        return rust ? cbm_rust_refuse_ansible_dependent(store, project, list, count)
                    : closure_ansible_dependent_decline(store, project, paths, count);
    }
}
#endif

/* refuse_graphql over the completed closure. On a decline the
 * plan's file list is released. */
static const char *closure_graphql_decline_plan(cbm_store_t *store, const char *project,
                                                const char *repo_path, closure_plan_t *plan,
                                                const cbm_file_hash_t *stored, int stored_count,
                                                const cbm_file_info_t *files, int file_count) {
    char **planned = calloc((size_t)plan->count + SKIP_ONE, sizeof(*planned));
    for (int i = 0; planned && i < plan->count; i++) {
        planned[i] = plan->files[i].rel_path;
    }
    const char *decline =
        planned ? refuse_graphql(store, project, repo_path, (const char *const *)planned,
                                 plan->count, stored, stored_count, files, file_count)
                : "alloc";
    free(planned);
    if (decline) {
        free(plan->files);
        plan->files = NULL;
        plan->count = 0;
    }
    return decline;
}

static const char *closure_plan_check_k8s(closure_plan_run_t *run) {
    return cbm_rust_refuse_kubernetes(
        run->store, run->project, cbm_pipeline_repo_path(run->pipeline),
        (const char *const *)run->changed_paths, run->n_changed, run->n_changed + run->n_deleted);
}

static const char *closure_plan_check_terraform(closure_plan_run_t *run) {
    return cbm_rust_refuse_terraform((const char *const *)run->changed_paths,
                                     run->n_changed + run->n_deleted);
}

static const char *closure_plan_check_graphql(closure_plan_run_t *run) {
    return refuse_graphql(run->store, run->project, cbm_pipeline_repo_path(run->pipeline),
                          (const char *const *)run->changed_paths, run->n_changed + run->n_deleted,
                          run->stored, run->stored_count, run->files, run->file_count);
}

static const char *closure_plan_check_ansible(closure_plan_run_t *run) {
    return cbm_rust_refuse_ansible(run->store, run->project, cbm_pipeline_repo_path(run->pipeline),
                                   (const char *const *)run->changed_paths, run->n_changed,
                                   run->n_changed + run->n_deleted);
}

static const char *closure_plan_check_stem_marks(closure_plan_run_t *run) {
    return refuse_stem_marks(run->project, run->files, run->file_count,
                             run->changed_paths + run->n_changed, run->n_deleted,
                             run->changed_paths, run->n_changed, run->stored_paths);
}

static bool closure_touches_infra_routes(closure_plan_run_t *run, char **paths, int present,
                                         int count) {
    return cbm_rust_touches_infra_routes(run->store, run->project,
                                         cbm_pipeline_repo_path(run->pipeline),
                                         (const char *const *)paths, present, count);
}

/* Files whose URLs decide the infra Routes, first those that name an endpoint. */
typedef struct {
    cbm_file_info_t *files;
    CBMFileResult **cache;
    int count;
    cbm_gbuf_t *gbuf;
} closure_route_files_t;

/* Read the files from `first` on, as a build does. */
static bool closure_read_route_files(closure_plan_run_t *run, closure_route_files_t *set,
                                     int first) {
    if (set->count == first) {
        return true;
    }
    cbm_pipeline_ctx_t ctx = {
        .project_name = run->project,
        .repo_path = cbm_pipeline_repo_path(run->pipeline),
        .gbuf = set->gbuf,
        .cancelled = cbm_pipeline_cancelled_ptr(run->pipeline),
        .mode = cbm_pipeline_get_mode(run->pipeline),
    };
    _Atomic int64_t ids;
    atomic_init(&ids, cbm_gbuf_next_id(set->gbuf));
    int rc = cbm_parallel_extract(&ctx, set->files + first, set->count - first, set->cache + first,
                                  &ids, cbm_pipeline_worker_count(run->pipeline));
    cbm_pipeline_sync_next_id(set->gbuf, &ids);
    cbm_pkgmap_free(cbm_pipeline_get_pkgmap());
    cbm_pipeline_set_pkgmap(NULL);
    cbm_pipeline_namespace_map_free(cbm_pipeline_get_nsmap());
    cbm_pipeline_set_nsmap(NULL);
    return rc == 0;
}

/* Whether the file holds a URL that one of the first `named` files names as an
 * endpoint. A file that cannot be read here may. */
static bool closure_holds_route_url(closure_plan_run_t *run, const closure_route_files_t *set,
                                    int named, const char *rel) {
    size_t len = 0;
    char *text = closure_gql_read(cbm_pipeline_repo_path(run->pipeline), rel, &len);
    bool holds = !text;
    for (int i = 0; i < named && !holds; i++) {
        const CBMFileResult *result = set->cache[i];
        for (int j = 0; result && j < result->string_refs.count && !holds; j++) {
            const CBMStringRef *ref = &result->string_refs.items[j];
            holds = cbm_pipeline_names_infra_route(ref) && strstr(text, ref->value);
        }
    }
    free(text);
    return holds;
}

/* Make the infra Routes of the project as it is on disk. */
static bool closure_make_infra_routes(closure_plan_run_t *run, closure_route_files_t *set) {
    const char *repo = cbm_pipeline_repo_path(run->pipeline);
    for (int i = 0; i < run->file_count; i++) {
        if (cbm_pipeline_may_declare_route(repo, run->files[i].rel_path)) {
            set->files[set->count++] = run->files[i];
        }
    }
    int named = set->count;
    if (!closure_read_route_files(run, set, 0)) {
        return false;
    }
    for (int i = 0; named > 0 && i < run->file_count; i++) {
        const char *rel = run->files[i].rel_path;
        if (cbm_rust_infra_route_file(rel) && !cbm_pipeline_may_declare_route(repo, rel) &&
            closure_holds_route_url(run, set, named, rel)) {
            set->files[set->count++] = run->files[i];
        }
    }
    if (!closure_read_route_files(run, set, named)) {
        return false;
    }
    cbm_pipeline_extract_infra_routes(NULL, set->gbuf, set->files, set->cache, set->count);
    cbm_pipeline_process_infra_bindings(NULL, set->gbuf, set->files, set->cache, set->count);
    return true;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that infra_routes.rs replaces, for comparison. */
/* A full build makes these Routes from the URLs of all configuration files. */
static bool closure_infra_routes(cbm_store_t *store, const char *project, const char *repo,
                                 const char *const *paths, int n_present, int n) {
    for (int i = 0; i < n; i++) {
        if ((i < n_present && cbm_pipeline_may_declare_route(repo, paths[i])) ||
            closure_gql_store_count(store,
                                    "SELECT EXISTS(SELECT 1 FROM nodes WHERE project = ?1 AND"
                                    " file_path = ?2 AND label = 'Route' AND"
                                    " json_extract(properties, '$.source') = 'infra')",
                                    project, paths[i]) != 0) {
            return true;
        }
    }
    return false;
}

typedef struct {
    sqlite3_stmt *same;
    const char *project;
    bool differ;
} closure_route_compare_t;

static bool route_has_key(const char *properties) {
    return properties && strstr(properties, "\"key_path\"");
}

/* A webhook key and a subscription can name the same URL. The file of the stored
 * Route tells whose it is, and within one file the key. */
static void closure_compare_fresh_route(const cbm_gbuf_node_t *node, void *data) {
    static const char prefix[] = "__route__infra__";
    closure_route_compare_t *compare = data;
    if (compare->differ || !node->qualified_name ||
        strncmp(node->qualified_name, prefix, sizeof(prefix) - SKIP_ONE) != 0) {
        return;
    }
    sqlite3_bind_text(compare->same, 1, compare->project, CBM_NOT_FOUND, SQLITE_STATIC);
    sqlite3_bind_text(compare->same, 2, node->qualified_name, CBM_NOT_FOUND, SQLITE_STATIC);
    sqlite3_bind_text(compare->same, 3, node->file_path, CBM_NOT_FOUND, SQLITE_STATIC);
    sqlite3_bind_int(compare->same, 4, route_has_key(node->properties_json));
    compare->differ = sqlite3_step(compare->same) != SQLITE_ROW;
    sqlite3_reset(compare->same);
}

/* Whether the store has other infra Routes than these. A stored Route without a
 * key comes from a subscription, whose file may not be among those read. */
static bool closure_infra_routes_differ(cbm_store_t *store, const char *project,
                                        const cbm_gbuf_t *fresh) {
    sqlite3 *db = cbm_store_get_db(store);
    closure_route_compare_t compare = {.project = project};
    if (sqlite3_prepare_v2(db,
                           "SELECT 1 FROM nodes WHERE project = ?1 AND qualified_name = ?2 AND"
                           " file_path = ?3 AND (instr(properties, '\"key_path\"') > 0) = ?4",
                           CBM_NOT_FOUND, &compare.same, NULL) != SQLITE_OK) {
        return true;
    }
    cbm_gbuf_foreach_node(fresh, closure_compare_fresh_route, &compare);
    sqlite3_finalize(compare.same);
    sqlite3_stmt *stmt = NULL;
    int rc = sqlite3_prepare_v2(db,
                                "SELECT qualified_name FROM nodes WHERE project = ?1 AND"
                                " label = 'Route' AND qualified_name GLOB '__route__infra__*' AND"
                                " instr(properties, '\"key_path\"') > 0",
                                CBM_NOT_FOUND, &stmt, NULL);
    if (rc == SQLITE_OK) {
        sqlite3_bind_text(stmt, 1, project, CBM_NOT_FOUND, SQLITE_STATIC);
        while ((rc = sqlite3_step(stmt)) == SQLITE_ROW) {
            compare.differ |=
                !cbm_gbuf_find_by_qn(fresh, (const char *)sqlite3_column_text(stmt, 0));
        }
    }
    sqlite3_finalize(stmt);
    return compare.differ || rc != SQLITE_DONE;
}

bool cbm_pipeline_test_touches_infra_routes(bool rust, cbm_store_t *store, const char *project,
                                            const char *repo, const char *const *paths, int present,
                                            int count) {
    return (rust ? cbm_rust_touches_infra_routes : closure_infra_routes)(store, project, repo,
                                                                         paths, present, count);
}

bool cbm_pipeline_test_infra_routes_differ(bool rust, cbm_store_t *store, const char *project,
                                           const cbm_gbuf_t *fresh) {
    return (rust ? cbm_rust_infra_routes_differ : closure_infra_routes_differ)(store, project,
                                                                               fresh);
}
#endif

/* A URL is no Route if any configuration file has it under another key. The
 * index does not hold what a file ruled out, so make the Routes again. */
static bool closure_infra_routes_stale(closure_plan_run_t *run) {
    bool can_rule_out = false;
    for (int i = 0; i < run->n_changed + run->n_deleted; i++) {
        can_rule_out |= cbm_rust_infra_route_file(run->changed_paths[i]);
    }
    if (!can_rule_out) {
        return false;
    }
    size_t room = (size_t)run->file_count + SKIP_ONE;
    closure_route_files_t set = {
        .files = calloc(room, sizeof(*set.files)),
        .cache = (CBMFileResult **)calloc(room, sizeof(CBMFileResult *)),
        .gbuf = cbm_gbuf_new(run->project, cbm_pipeline_repo_path(run->pipeline)),
    };
    bool stale = !set.files || !set.cache || !set.gbuf || !closure_make_infra_routes(run, &set) ||
                 cbm_rust_infra_routes_differ(run->store, run->project, set.gbuf);
    if (set.cache) {
        free_incremental_result_cache(set.cache, set.count);
    }
    free(set.files);
    cbm_gbuf_free(set.gbuf);
    return stale;
}

static const char *closure_plan_check_env_join(closure_plan_run_t *run) {
    if (closure_touches_infra_routes(run, run->changed_paths, run->n_changed,
                                     run->n_changed + run->n_deleted) ||
        closure_infra_routes_stale(run)) {
        return "infra_route_changed";
    }
    return cbm_rust_refuse_image(run->store, run->project, (const char *const *)run->changed_paths,
                                 run->n_changed, run->n_changed + run->n_deleted, run->stored,
                                 run->stored_count);
}

typedef struct {
    const char *path;
    const cbm_lsp_surface_row_t *stored;
    const cbm_lsp_surface_row_t *fresh;
    bool added; /* the previous generation did not have this file */
} closure_partition_rows_t;

typedef struct {
    closure_plan_run_t *run;
    const char **dep_targets;
    const char **body_targets;
    int dep_target_count;
    int body_target_count;
    bool gone_scope_changed;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    const cbm_surface_partition_test_input_t *test_partition;
    closure_partition_rows_t partition_rows;
#endif
} closure_surface_plan_t;

typedef const char *(*closure_surface_check_fn)(closure_surface_plan_t *);

typedef struct {
    closure_surface_check_fn load_stored;
    closure_surface_check_fn load_doc_links;
    closure_surface_check_fn probe;
    closure_surface_check_fn partition_targets;
    bool (*query_dependents)(closure_surface_plan_t *, bool);
    void (*release_targets)(closure_surface_plan_t *);
    bool (*deleted_doc_scope_changed)(const closure_surface_plan_t *);
} closure_surface_ops_t;

extern const char *mori_closure_probe_surfaces_and_dependents(closure_surface_plan_t *state,
                                                              const closure_surface_ops_t *ops);

static const char *closure_surface_load_stored(closure_surface_plan_t *state) {
    closure_plan_run_t *run = state->run;
    /* Missing stored surfaces fail closed. */
    if (cbm_store_get_lsp_surfaces(run->store, run->project, &run->plan->stored_rows,
                                   &run->plan->stored_count) != CBM_STORE_OK ||
        run->plan->stored_count == 0) {
        return "no_surface_rows";
    }
    return NULL;
}

static const char *closure_surface_load_doc_links(closure_surface_plan_t *state) {
    closure_plan_run_t *run = state->run;
    /* The previous doc_link_unresolved rows: carried forward by the repair.
     * A generation without them, or one whose doc-link layer failed, cannot
     * be repaired file by file. */
    bool doc_present = false;
    if (cbm_store_doc_links_get(run->store, run->project, &run->plan->doc_rows,
                                &run->plan->doc_row_count, &doc_present) != CBM_STORE_OK) {
        return "doc_links_read_failed";
    }
    if (!doc_present) {
        return "doc_links_missing";
    }
    for (int i = 0; i < run->plan->doc_row_count; i++) {
        if (!run->plan->doc_rows[i].rel_path || !run->plan->doc_rows[i].rel_path[0]) {
            return "doc_links_error";
        }
    }
    return NULL;
}

static const char *closure_surface_probe(closure_surface_plan_t *state) {
    closure_plan_run_t *run = state->run;
    run->probe_files = (cbm_file_info_t *)calloc((size_t)(run->n_changed ? run->n_changed : 1),
                                                 sizeof(cbm_file_info_t));
    if (!run->probe_files) {
        return "alloc";
    }
    for (int i = 0; i < run->n_changed; i++) {
        cbm_file_info_t *info = cbm_ht_get(run->files_by_path, run->changed_paths[i]);
        if (!info) {
            return "changed_not_discovered";
        }
        run->probe_files[i] = *info;
    }
    int delta = run->n_changed + run->n_deleted;
    void *definitions = definitions_open(run->store, run->project, run->changed_paths, delta);
    int probe_rc =
        !definitions ? CBM_NOT_FOUND
        : run->n_changed > 0
            ? closure_probe_surfaces(run->pipeline, run->project, run->probe_files, run->n_changed,
                                     definitions, &run->names, &run->go_methods, &run->probe_rows,
                                     &run->probe_count)
            : 0;
    if (probe_rc == 0) {
        definitions_gone(definitions, &run->names);
    }
    definitions_close(definitions);
    if (probe_rc != 0) {
        if (probe_rc == CBM_PIPELINE_ABORT_PRESERVE_DB) {
            run->plan->fatal_rc = probe_rc;
        }
        return "probe_failed";
    }
    return NULL;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
typedef struct {
    cbm_surface_partition_decline_fn observe;
    void *userdata;
} closure_partition_observer_t;

static CBM_TLS closure_partition_observer_t closure_partition_next_observer;

void cbm_pipeline_test_surface_partition_observe_once(cbm_surface_partition_decline_fn observe,
                                                      void *userdata) {
    closure_partition_next_observer = (closure_partition_observer_t){observe, userdata};
}

static void closure_partition_trace(closure_surface_plan_t *state, char step,
                                    const closure_partition_rows_t *rows) {
    const cbm_surface_partition_test_input_t *test = state->test_partition;
    if (test && test->observe) {
        test->observe(test->userdata, step, rows ? rows->stored : NULL, rows ? rows->fresh : NULL);
    }
}
#else
#define closure_partition_trace(state, step, rows) ((void)(state))
#endif

static bool closure_partition_allocate(closure_surface_plan_t *state) {
    closure_plan_run_t *run = state->run;
    closure_partition_trace(state, 'A', NULL);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (state->test_partition && state->test_partition->fail_target_alloc) {
        return false;
    }
#endif
    /* The dependency targets and body targets share one block. */
    state->dep_targets = (const char **)calloc(
        (size_t)(run->n_changed + run->n_deleted + run->n_changed), sizeof(char *));
    if (!state->dep_targets) {
        return false;
    }
    state->body_targets = state->dep_targets + run->n_changed + run->n_deleted;
    return true;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
static const closure_partition_rows_t *closure_partition_lookup(closure_surface_plan_t *state,
                                                                int index, bool deleted) {
    closure_plan_run_t *run = state->run;
    const char *path = run->changed_paths[(deleted ? run->n_changed : 0) + index];
    /* Keep the row-pointer tuple in native scratch so instrumented C
     * callbacks read native-initialized memory. Valid until the next lookup. */
    closure_partition_rows_t *rows = &state->partition_rows;
    *rows = (closure_partition_rows_t){.path = path};
    /* If a path has two stored rows, the last one counts. */
    for (int i = run->plan->stored_count - 1; i >= 0 && !rows->stored; i--) {
        const cbm_lsp_surface_row_t *stored = &run->plan->stored_rows[i];
        rows->stored = stored->rel_path && strcmp(stored->rel_path, path) == 0 ? stored : NULL;
    }
    if (!deleted) {
        rows->added = run->stored_paths && !cbm_ht_get(run->stored_paths, path);
        for (int i = 0; i < run->probe_count; i++) {
            if (strcmp(run->probe_rows[i].rel_path, path) == 0) {
                rows->fresh = &run->probe_rows[i];
                break;
            }
        }
    }
    closure_partition_trace(state, deleted ? 'G' : 'C', rows);
    return rows;
}

static const char *closure_partition_namespace(closure_surface_plan_t *state,
                                               const closure_partition_rows_t *rows) {
    closure_partition_trace(state, 'P', rows);
    if (state->run->stored_paths && rows->stored && !rows->fresh) {
        return NULL; /* a deleted file: its names are looked up in the text */
    }
    return cbm_closure_namespace_decline(rows->stored ? rows->stored->defs_json : NULL,
                                         rows->fresh ? rows->fresh->defs_json : NULL);
}

static bool closure_partition_equal_hash(closure_surface_plan_t *state,
                                         const closure_partition_rows_t *rows) {
    closure_partition_trace(state, 'H', rows);
    /* A changed link leaves an equal row; doc_scope_repairable declines it. */
    return strcmp(rows->stored->surface_sha, rows->fresh->surface_sha) == 0 &&
           !mori_cs_project_may_link(rows->stored->defs_json);
}

static bool closure_partition_adds_names(closure_surface_plan_t *state,
                                         const closure_partition_rows_t *rows) {
    closure_partition_trace(state, 'N', rows);
    int adds;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (state->test_partition && state->test_partition->fail_name_check) {
        adds = CBM_NOT_FOUND;
    } else
#endif
    {
        adds = cbm_rust_surface_adds_names(rows->stored->defs_json, rows->fresh->defs_json);
    }
    CBMLanguage lang = cbm_language_for_filename(rows->path);
    return adds < 0 || (adds && !cbm_closure_language_writes_names(lang)) ||
           (lang == CBM_LANG_KOTLIN && mori_closure_kotlin_type_scope_changed(
                                           rows->stored->defs_json, rows->fresh->defs_json));
}

static bool closure_partition_scope_repairable(closure_surface_plan_t *state,
                                               const closure_partition_rows_t *rows) {
    closure_partition_trace(state, 'S', rows);
    return doc_scope_repairable(rows->stored->defs_json,
                                rows->fresh ? rows->fresh->defs_json : NULL,
                                state->run->removed_names);
}

static void closure_partition_append_body(closure_surface_plan_t *state, const char *path) {
    closure_partition_trace(state, 'B', NULL);
    state->body_targets[state->body_target_count++] = path;
}

static void closure_partition_append_changed(closure_surface_plan_t *state, const char *path) {
    closure_partition_trace(state, 'D', NULL);
    state->run->n_surface_changed++;
    state->dep_targets[state->dep_target_count++] = path;
}

static void closure_partition_append_deleted(closure_surface_plan_t *state, const char *path) {
    closure_partition_trace(state, 'X', NULL);
    state->dep_targets[state->dep_target_count++] = path;
}

static void closure_partition_mark_deleted_scope_changed(closure_surface_plan_t *state) {
    closure_partition_trace(state, 'T', NULL);
    if (!state->run->stored_paths || !cbm_closure_file_is_traceable(state->partition_rows.path)) {
        state->gone_scope_changed = true;
    }
}

/* Whether a Rust file that came or went puts other files into other modules: a crate
 * root, or a file with `#[path]`. Their imports can then lead elsewhere, and so can those
 * of the files that import them, so no list of files is certain. A changed `mod`, `use`
 * or alias in a file that stays is a changed scope, which declines before this. */
static bool closure_rust_modules_moved(const closure_surface_plan_t *state) {
    const closure_plan_run_t *run = state->run;
    int paths = run->n_changed + run->n_deleted;
    bool rust = false;
    for (int i = 0; run->stored_paths && i < paths && !rust; i++) {
        const char *path = run->changed_paths[i];
        rust = cbm_language_for_filename(path) == CBM_LANG_RUST &&
               (i >= run->n_changed || !cbm_ht_get(run->stored_paths, path));
    }
    if (!rust) {
        return false;
    }
    CBMHashTable *gone = cbm_ht_create((size_t)paths);
    if (!gone) {
        return true;
    }
    for (int i = 0; i < paths; i++) {
        cbm_ht_set(gone, run->changed_paths[i], (void *)run);
    }
    cbm_rust_modules_t *before = mori_rust_modules_new();
    cbm_rust_modules_t *after = mori_rust_modules_new();
    for (int i = 0; i < run->plan->stored_count; i++) {
        const cbm_lsp_surface_row_t *row = &run->plan->stored_rows[i];
        cbm_lsp_surface_add_rust_modules(before, row);
        if (!cbm_ht_get(gone, row->rel_path)) {
            cbm_lsp_surface_add_rust_modules(after, row);
        }
    }
    for (int i = 0; i < run->probe_count; i++) {
        cbm_lsp_surface_add_rust_modules(after, &run->probe_rows[i]);
    }
    mori_rust_modules_link(before);
    mori_rust_modules_link(after);
    bool moved = mori_rust_modules_moved(before, after);
    mori_rust_modules_free(before);
    mori_rust_modules_free(after);
    cbm_ht_free(gone);
    return moved;
}

/* The order of the checks before they were in Rust. */
static const char *closure_partition_in_c(closure_surface_plan_t *state) {
    const closure_plan_run_t *run = state->run;
    for (int i = 0; i < run->n_changed; i++) {
        const closure_partition_rows_t *rows = closure_partition_lookup(state, i, false);
        if (!rows->fresh || (!rows->stored && !rows->added)) {
            return "missing_surface_row";
        }
        if (rows->added) {
            closure_partition_append_changed(state, rows->path);
            continue;
        }
        const char *decline = closure_partition_namespace(state, rows);
        if (decline) {
            return decline;
        }
        if (closure_partition_equal_hash(state, rows)) {
            closure_partition_append_body(state, rows->path);
            continue;
        }
        if (closure_partition_adds_names(state, rows)) {
            return "added_definition_names";
        }
        if (!closure_partition_scope_repairable(state, rows)) {
            return "doc_scope_changed";
        }
        closure_partition_append_changed(state, rows->path);
    }
    for (int i = 0; i < run->n_deleted; i++) {
        const closure_partition_rows_t *rows = closure_partition_lookup(state, i, true);
        const char *decline = closure_partition_namespace(state, rows);
        if (decline) {
            return decline;
        }
        closure_partition_append_deleted(state, rows->path);
        if (rows->stored && !closure_partition_scope_repairable(state, rows)) {
            closure_partition_mark_deleted_scope_changed(state);
        }
    }
    return closure_rust_modules_moved(state) ? "rust_module_path_changed" : NULL;
}
#endif

/* Matches Partition in surface_partition.rs. */
typedef struct {
    const char *const *paths; /* the changed files, then the deleted ones */
    int changed;
    int deleted;
    const cbm_lsp_surface_row_t *stored;
    int stored_count;
    const cbm_lsp_surface_row_t *fresh;
    int fresh_count;
    const CBMHashTable *stored_paths;
    void *removed;
    cbm_doclink_name_fn put;
    const char **dep_targets;
    const char **body_targets;
    int dep_count;
    int body_count;
    int surface_changed;
    bool deleted_scope_changed;
} closure_partition_t;
extern const char *cbm_rust_partition_surfaces(closure_partition_t *partition);

static const char *closure_partition(closure_surface_plan_t *state) {
    closure_plan_run_t *run = state->run;
    if (!closure_partition_allocate(state)) {
        return "alloc";
    }
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (atomic_load(&closure_definitions_in_c)) {
        return closure_partition_in_c(state);
    }
#endif
    closure_partition_t partition = {
        .paths = (const char *const *)run->changed_paths,
        .changed = run->n_changed,
        .deleted = run->n_deleted,
        .stored = run->plan->stored_rows,
        .stored_count = run->plan->stored_count,
        .fresh = run->probe_rows,
        .fresh_count = run->probe_count,
        .stored_paths = run->stored_paths,
        .removed = run->removed_names,
        .put = removed_name_put,
        .dep_targets = state->dep_targets,
        .body_targets = state->body_targets,
    };
    const char *why = cbm_rust_partition_surfaces(&partition);
    state->dep_target_count = partition.dep_count;
    state->body_target_count = partition.body_count;
    state->gone_scope_changed = partition.deleted_scope_changed;
    run->n_surface_changed += partition.surface_changed;
    return why;
}

static const char *closure_surface_partition_targets(closure_surface_plan_t *state) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_partition_observer_t observer = closure_partition_next_observer;
    closure_partition_next_observer = (closure_partition_observer_t){0};
#endif
    const char *why = closure_partition(state);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (observer.observe) {
        observer.observe(observer.userdata, why);
    }
#endif
    return why;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
bool cbm_pipeline_test_surface_partition(const cbm_surface_partition_test_input_t *input,
                                         cbm_surface_partition_test_result_fn report) {
    closure_plan_t plan = {.stored_rows = input->stored, .stored_count = input->stored_count};
    closure_plan_run_t run = {
        .plan = &plan,
        .changed_paths = input->paths,
        .n_changed = input->changed_count,
        .n_deleted = input->deleted_count,
        .probe_rows = input->fresh,
        .probe_count = input->fresh_count,
        .removed_names = cbm_ht_create(0),
    };
    if (!run.removed_names) {
        return false;
    }
    closure_surface_plan_t state = {.run = &run, .test_partition = input};
    const char *why = closure_partition(&state);
    cbm_surface_partition_test_result_t result = {
        .decline = why,
        .dep_targets = state.dep_targets,
        .body_targets = state.body_targets,
        .removed_names = run.removed_names,
        .dep_count = state.dep_target_count,
        .body_count = state.body_target_count,
        .surface_changed = run.n_surface_changed,
        .deleted_scope_changed = state.gone_scope_changed,
    };
    report(input->userdata, &result);
    free(state.dep_targets);
    surface_name_set_free(run.removed_names);
    return true;
}
#endif

static bool closure_surface_query_dependents(closure_surface_plan_t *state, bool body_only) {
    closure_plan_run_t *run = state->run;
    /* A body edit can move line-bound documents without changing its names. */
    if (body_only) {
        return state->body_target_count == 0 ||
               cbm_store_get_dependent_files(run->store, run->project, state->body_targets,
                                             state->body_target_count, &run->line_docs,
                                             &run->line_doc_count) == CBM_STORE_OK;
    }
    return state->dep_target_count == 0 ||
           cbm_store_get_dependent_files(run->store, run->project, state->dep_targets,
                                         state->dep_target_count, &run->dependents,
                                         &run->dependent_count) == CBM_STORE_OK;
}

static void closure_surface_release_targets(closure_surface_plan_t *state) {
    free(state->dep_targets);
}

static bool closure_surface_deleted_doc_scope_changed(const closure_surface_plan_t *state) {
    return state->gone_scope_changed;
}

static const char *closure_plan_probe_surfaces_and_dependents(closure_plan_run_t *run) {
    static const closure_surface_ops_t ops = {
        .load_stored = closure_surface_load_stored,
        .load_doc_links = closure_surface_load_doc_links,
        .probe = closure_surface_probe,
        .partition_targets = closure_surface_partition_targets,
        .query_dependents = closure_surface_query_dependents,
        .release_targets = closure_surface_release_targets,
        .deleted_doc_scope_changed = closure_surface_deleted_doc_scope_changed,
    };
    closure_surface_plan_t state = {.run = run};
    const char *decline = mori_closure_probe_surfaces_and_dependents(&state, &ops);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    run->linked_end = run->dependent_count;
#endif
    return decline;
}

cbm_path_language_t cbm_closure_path_language(const char *rel) {
    CBMLanguage language = cbm_language_for_filename(rel);
    switch (language) {
    case CBM_LANG_GO:
        return CBM_PATH_LANGUAGE_GO;
    case CBM_LANG_RUST:
        return CBM_PATH_LANGUAGE_RUST;
    case CBM_LANG_TYPESCRIPT:
    case CBM_LANG_TSX:
    case CBM_LANG_JAVASCRIPT:
        return CBM_PATH_LANGUAGE_SCRIPT;
    default:
        return cbm_closure_language_writes_names(language) ? CBM_PATH_LANGUAGE_CODE
               : closure_language_is_data(language)        ? CBM_PATH_LANGUAGE_DATA
                                                           : CBM_PATH_LANGUAGE_UNKNOWN;
    }
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* Names that the path of a new or deleted file gives or takes away. Returns a
 * decline reason, or NULL. */
static const char *closure_names_of_path(closure_plan_run_t *run, const char *rel, bool deleted) {
    int count = deleted ? run->file_count : run->stored_count;
    const char **others = malloc(((size_t)count + SKIP_ONE) * sizeof(*others));
    if (!others) {
        return "alloc";
    }
    for (int i = 0; i < count; i++) {
        others[i] = deleted ? run->files[i].rel_path : run->stored[i].rel_path;
    }
    cbm_path_change_t change = {
        .repo = cbm_pipeline_repo_path(run->pipeline),
        .path = rel,
        .deleted = deleted,
        .language = cbm_closure_path_language(rel),
        .others = others,
        .other_count = count,
        .aliases = run->plan_aliases,
    };
    const char *decline = cbm_rust_path_names(&change, closure_names_put, &run->names);
    free(others);
    return decline;
}

/* The C code that path_names.rs replaces, for comparison. */
/* Is a file under the folder rel[0..len) in the generation without the change?
 * `fresh` picks the current files instead of the previous ones. */
static bool closure_folder_known(const closure_plan_run_t *run, const char *rel, size_t len,
                                 bool fresh) {
    int count = fresh ? run->file_count : run->stored_count;
    for (int i = 0; i < count; i++) {
        const char *other = fresh ? run->files[i].rel_path : run->stored[i].rel_path;
        if (strncmp(other, rel, len) == 0 && other[len] == '/') {
            return true;
        }
    }
    return false;
}

static bool closure_file_name_known(const closure_plan_run_t *run, const char *base, bool fresh) {
    int count = fresh ? run->file_count : run->stored_count;
    for (int i = 0; i < count; i++) {
        const char *other = fresh ? run->files[i].rel_path : run->stored[i].rel_path;
        const char *slash = strrchr(other, '/');
        if (strcmp(slash ? slash + SKIP_ONE : other, base) == 0) {
            return true;
        }
    }
    return false;
}

/* Names under which code can import `rel` without writing its path: an exact
 * path alias, and the name of a package that lists the file or is entered
 * through its index. */
static void closure_names_add_packages(closure_plan_run_t *run, const char *rel, const char *base,
                                       bool entry) {
    const char *dot = strrchr(base, '.');
    size_t stem = dot ? (size_t)(dot - rel) : strlen(rel);
    const cbm_path_alias_collection_t *aliases = run->plan_aliases;
    for (int i = 0; aliases && i < aliases->count; i++) {
        const cbm_path_alias_map_t *map = aliases->scopes[i].map;
        for (int j = 0; map && j < map->count; j++) {
            const cbm_path_alias_t *alias = &map->entries[j];
            if (!alias->has_wildcard && alias->target_prefix &&
                (strncmp(alias->target_prefix, rel, stem) == 0 ||
                 strncmp(alias->target_prefix, rel, strlen(alias->target_prefix)) == 0)) {
                closure_names_add(&run->names, alias->alias_prefix, CLOSURE_NAME_MODULE);
            }
        }
    }
    for (const char *end = base;; end--) {
        if (end != rel && end[-SKIP_ONE] != '/') {
            continue;
        }
        char dir[CBM_SZ_4K];
        snprintf(dir, sizeof(dir), "%.*spackage.json", (int)(end - rel), rel);
        size_t len = 0;
        char *text = closure_gql_read(cbm_pipeline_repo_path(run->pipeline), dir, &len);
        yyjson_doc *doc =
            text && (entry || strstr(text, base) != NULL) ? yyjson_read(text, len, 0) : NULL;
        closure_names_add(&run->names,
                          yyjson_get_str(yyjson_obj_get(yyjson_doc_get_root(doc), "name")),
                          CLOSURE_NAME_MODULE);
        yyjson_doc_free(doc);
        free(text);
        if (end == rel) {
            return;
        }
    }
}

/* Names that the path of a new or deleted file gives or takes away. Returns a
 * decline reason, or NULL. */
static const char *closure_names_add_path(closure_plan_run_t *run, const char *rel, bool deleted) {
    static const char *const entries[] = {"index", "__init__", "mod", "lib"};
    const char *slash = strrchr(rel, '/');
    const char *base = slash ? slash + SKIP_ONE : rel;
    CBMLanguage language = cbm_language_for_filename(rel);
    bool code = cbm_closure_language_writes_names(language);
    if (!code && !closure_language_is_data(language)) {
        return deleted ? NULL : "new_file_language";
    }
    closure_names_add(&run->names, rel,
                      closure_file_name_known(run, base, deleted) ? CLOSURE_NAME_FILE
                                                                  : CLOSURE_NAME_FIRST_FILE);
    for (const char *at = strchr(rel, '/'); at; at = strchr(at + SKIP_ONE, '/')) {
        if (!closure_folder_known(run, rel, (size_t)(at - rel), deleted)) {
            const char *start = at;
            while (start > rel && start[-SKIP_ONE] != '/') {
                start--;
            }
            closure_names_add_n(&run->names, start, (size_t)(at - start), CLOSURE_NAME_MODULE);
        }
    }
    if (!code) {
        return NULL;
    }
    size_t stem = strcspn(base[0] == '.' ? base + SKIP_ONE : base, ".") + (base[0] == '.');
    bool entry = false;
    for (size_t i = 0; i < sizeof(entries) / sizeof(entries[0]); i++) {
        entry = entry || (strlen(entries[i]) == stem && strncmp(base, entries[i], stem) == 0);
    }
    closure_names_add_n(&run->names, base, stem, entry ? CLOSURE_NAME_ENTRY : CLOSURE_NAME_MODULE);
    char manifest[CBM_SZ_4K];
    if (language == CBM_LANG_RUST && strcmp(base, "lib.rs") == 0) {
        return "crate_root_changed"; /* other crates write the name in Cargo.toml */
    }
    snprintf(manifest, sizeof(manifest), "%s/%.*sgo.mod", cbm_pipeline_repo_path(run->pipeline),
             (int)(base - rel), rel);
    if (language == CBM_LANG_GO && cbm_file_exists(manifest)) {
        return "module_root_changed"; /* importers write the module path */
    }
    if (slash && (entry || language == CBM_LANG_GO)) {
        const char *start = slash;
        while (start > rel && start[-SKIP_ONE] != '/') {
            start--;
        }
        closure_names_add_n(&run->names, start, (size_t)(slash - start), CLOSURE_NAME_MODULE);
    }
    if (language == CBM_LANG_TYPESCRIPT || language == CBM_LANG_TSX ||
        language == CBM_LANG_JAVASCRIPT) {
        closure_names_add_packages(run, rel, base, entry);
    }
    return NULL;
}

/* A module passes on what it imports, so the names that a new or deleted
 * Python file binds count as well. */
static void closure_names_add_bindings(closure_names_t *names, const char *defs_json) {
    yyjson_doc *doc = defs_json ? yyjson_read(defs_json, strlen(defs_json), 0) : NULL;
    yyjson_val *py = yyjson_obj_get(yyjson_doc_get_root(doc), "py");
    yyjson_val *event;
    size_t at, count;
    yyjson_arr_foreach(yyjson_obj_get(py, "events"), at, count, event) {
        closure_names_add(names, yyjson_get_str(yyjson_obj_get(event, "n")),
                          CLOSURE_NAME_DEFINITION);
    }
    yyjson_doc_free(doc);
}

const char *cbm_pipeline_test_path_names(bool rust, cbm_pipeline_t *pipeline, const char *path,
                                         bool deleted, cbm_file_info_t *files, int file_count,
                                         const cbm_file_hash_t *stored, int stored_count,
                                         cbm_path_alias_collection_t *aliases, const char *surface,
                                         char *out, size_t size) {
    closure_plan_run_t run = {.pipeline = pipeline,
                              .files = files,
                              .file_count = file_count,
                              .stored = (cbm_file_hash_t *)stored,
                              .stored_count = stored_count,
                              .plan_aliases = aliases};
    cbm_arena_init(&run.names.arena);
    const char *decline = rust ? closure_names_of_path(&run, path, deleted)
                               : closure_names_add_path(&run, path, deleted);
    if (rust) {
        cbm_rust_bound_names(surface, closure_names_put, &run.names);
    } else {
        closure_names_add_bindings(&run.names, surface);
    }
    size_t used = 0;
    out[0] = '\0';
    for (size_t i = 0; i < run.names.count && used < size; i++) {
        used += (size_t)snprintf(out + used, size - used, "%d %s\n", run.names.items[i].kind,
                                 run.names.items[i].text);
    }
    free(run.names.items);
    cbm_arena_destroy(&run.names.arena);
    return decline;
}
static const char *closure_defs_of(const cbm_lsp_surface_row_t *rows, int count,
                                   const char *rel_path) {
    for (int i = 0; i < count; i++) {
        if (strcmp(rows[i].rel_path, rel_path) == 0) {
            return rows[i].defs_json;
        }
    }
    return NULL;
}

static void closure_names_add_kotlin(void *names, const char *name) {
    closure_names_add(names, name, CLOSURE_NAME_DEFINITION);
}

/* Read a file again, unless it is on a list already. */
static void closure_add_go_file(void *ctx, const char *path) {
    closure_plan_run_t *run = ctx;
    if (closure_path_listed(run->changed_paths, run->n_changed + run->n_deleted, path) ||
        closure_path_listed(run->dependents, run->dependent_count, path)) {
        return;
    }
    char **grown =
        realloc(run->dependents, ((size_t)run->dependent_count + SKIP_ONE) * sizeof(*grown));
    char *copy = strdup(path);
    if (grown) {
        run->dependents = grown;
    }
    if (!grown || !copy) {
        free(copy);
        run->go_methods.failed = true;
        return;
    }
    run->dependents[run->dependent_count++] = copy;
}

/* The C code that name_users.rs replaces, for comparison. */
static const char *closure_find_name_users_in_c(closure_plan_run_t *run) {
    int delta = run->n_changed + run->n_deleted;
    for (size_t i = 0; i < run->go_methods.count; i++) {
        if (!mori_go_value_files(run->store, run->project, run->go_methods.items[i].text,
                                 closure_add_go_file, run)) {
            return "go_methods_unreadable";
        }
    }
    if (run->go_methods.failed) {
        return "alloc";
    }
    run->value_end = run->dependent_count;
    for (int i = 0; i < delta; i++) {
        const char *rel = run->changed_paths[i];
        bool deleted = i >= run->n_changed;
        if (!deleted && cbm_ht_get(run->stored_paths, rel)) {
            const char *stored =
                closure_defs_of(run->plan->stored_rows, run->plan->stored_count, rel);
            const char *fresh = closure_defs_of(run->probe_rows, run->probe_count, rel);
            if (cbm_language_for_filename(rel) == CBM_LANG_KOTLIN && stored && fresh &&
                !mori_closure_kotlin_types(stored, fresh, closure_names_add_kotlin, &run->names)) {
                return "kotlin_types_unreadable";
            }
            continue;
        }
        const char *decline = closure_names_of_path(run, rel, deleted);
        if (decline) {
            return decline;
        }
        const char *surface =
            deleted ? closure_defs_of(run->plan->stored_rows, run->plan->stored_count, rel)
                    : closure_defs_of(run->probe_rows, run->probe_count, rel);
        cbm_rust_bound_names(surface, closure_names_put, &run->names);
    }
    if (run->names.failed) {
        return "alloc";
    }
    if (run->names.count == 0) {
        return NULL;
    }
    struct timespec started;
    cbm_clock_gettime(CLOCK_MONOTONIC, &started);
    closure_scan_file_t *files = calloc((size_t)run->file_count + SKIP_ONE, sizeof(*files));
    char **dependents = realloc(
        run->dependents,
        ((size_t)run->dependent_count + (size_t)run->file_count + SKIP_ONE) * sizeof(*dependents));
    if (dependents) {
        run->dependents = dependents;
    }
    if (!files || !dependents) {
        free(files);
        return "alloc";
    }
    int count = 0;
    for (int i = 0; i < run->file_count; i++) {
        const cbm_file_info_t *file = &run->files[i];
        if (!closure_path_listed(run->changed_paths, delta, file->rel_path) &&
            !closure_path_listed(run->dependents, run->dependent_count, file->rel_path)) {
            files[count++] = (closure_scan_file_t){
                .path = file->path,
                .rel_path = file->rel_path,
                .markdown = file->language == CBM_LANG_MARKDOWN,
            };
        }
    }
    bool read = mori_closure_find_names(run->names.items, run->names.count, files, (size_t)count,
                                        cbm_pipeline_worker_count(run->pipeline));
    int found = 0;
    for (int i = 0; read && i < count; i++) {
        char *copy = files[i].hit ? strdup(files[i].rel_path) : NULL;
        read = !files[i].hit || copy;
        if (copy) {
            run->dependents[run->dependent_count++] = copy;
            found++;
        }
    }
    free(files);
    cbm_log_info("incremental.closure_names", "names", itoa_buf((int)run->names.count), "users",
                 itoa_buf(found), "elapsed_ms", itoa_buf((int)elapsed_ms(started)));
    return read ? NULL : "name_scan_failed";
}
#endif

/* Matches NameUsers in name_users.rs. */
typedef struct {
    cbm_store_t *store;
    const char *project, *repo;
    const cbm_path_alias_collection_t *aliases;
    const closure_names_t *methods;
    closure_names_t *names;
    cbm_path_name_put_fn put_name;
    const char *const *paths;
    int changed, deleted;
    const cbm_lsp_surface_row_t *stored_rows;
    int stored_row_count;
    const cbm_lsp_surface_row_t *fresh_rows;
    int fresh_row_count;
    const CBMHashTable *stored_paths;
    const cbm_file_hash_t *stored;
    int stored_count;
    const cbm_file_info_t *files;
    int file_count;
    const char *const *dependents;
    int dependent_count;
    int workers;
    bool (*put_file)(void *data, const char *path);
    void *data;
    int method_files;
} closure_name_users_t;
extern const char *cbm_rust_find_name_users(closure_name_users_t *run);

static bool closure_put_dependent(void *data, const char *path) {
    closure_plan_run_t *run = data;
    size_t count = (size_t)run->dependent_count + SKIP_ONE;
    char **grown = realloc(run->dependents, count * sizeof(*grown));
    if (grown) {
        run->dependents = grown;
        grown[run->dependent_count] = strdup(path);
    }
    bool put = grown && grown[run->dependent_count];
    run->dependent_count += put;
    return put;
}

/* Add the files whose text can refer to a name that this change gives or takes
 * away, or to one with other values or another type, to the dependents. */
static const char *closure_plan_find_name_users(closure_plan_run_t *run) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (atomic_load(&closure_definitions_in_c)) {
        return closure_find_name_users_in_c(run);
    }
#endif
    struct timespec started;
    cbm_clock_gettime(CLOCK_MONOTONIC, &started);
    int first = run->dependent_count;
    closure_name_users_t users = {
        .store = run->store,
        .project = run->project,
        .repo = cbm_pipeline_repo_path(run->pipeline),
        .aliases = run->plan_aliases,
        .methods = &run->go_methods,
        .names = &run->names,
        .put_name = closure_names_put,
        .paths = (const char *const *)run->changed_paths,
        .changed = run->n_changed,
        .deleted = run->n_deleted,
        .stored_rows = run->plan->stored_rows,
        .stored_row_count = run->plan->stored_count,
        .fresh_rows = run->probe_rows,
        .fresh_row_count = run->probe_count,
        .stored_paths = run->stored_paths,
        .stored = run->stored,
        .stored_count = run->stored_count,
        .files = run->files,
        .file_count = run->file_count,
        .dependents = (const char *const *)run->dependents,
        .dependent_count = first,
        .workers = cbm_pipeline_worker_count(run->pipeline),
        .put_file = closure_put_dependent,
        .data = run,
    };
    const char *decline = cbm_rust_find_name_users(&users);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    run->value_end = first + users.method_files;
#endif
    if (!decline && run->names.count > 0) {
        cbm_log_info("incremental.closure_names", "names", itoa_buf((int)run->names.count), "users",
                     itoa_buf(run->dependent_count - first - users.method_files), "elapsed_ms",
                     itoa_buf((int)elapsed_ms(started)));
    }
    return decline;
}

/* The path of a surface that has an `impl` of the type `name` in `file`, or NULL. The module
 * tree finds the type under each path and import, as it does when the edge is written. */
static const char *edge_writer_implementor(void *data, int index, const char *file,
                                           const char *name) {
    closure_plan_run_t *run = data;
    const cbm_lsp_surface_row_t *row = &run->plan->stored_rows[index];
    if (!row->defs_json || !strstr(row->defs_json, "\"ir\":true")) {
        return NULL;
    }
    if (!run->rust_modules) {
        run->rust_modules =
            cbm_lsp_surface_rust_modules(run->plan->stored_rows, run->plan->stored_count);
    }
    return mori_rust_modules_implements(run->rust_modules, row->rel_path, file, name)
               ? row->rel_path
               : NULL;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The files whose own text writes an edge that starts in `?2`. */
static const char closure_edge_writers_sql[] =
    /* A method outside the file of its type (Go, C++) writes the type's edge. */
    "SELECT t.file_path, NULL FROM nodes s CROSS JOIN edges e ON e.source_id = s.id"
    " CROSS JOIN nodes t ON t.id = e.target_id WHERE s.project = ?1 AND s.file_path = ?2"
    " AND t.file_path <> ?2 AND (e.type = 'DEFINES_METHOD'"
    /* Go matches a type with an interface by the methods of both. */
    " OR (?2 LIKE '%.go' AND e.type IN ('IMPLEMENTS', 'OVERRIDE')))"
    " UNION SELECT s.file_path, NULL FROM nodes t CROSS JOIN edges e ON e.target_id = t.id"
    " CROSS JOIN nodes s ON s.id = e.source_id WHERE ?2 LIKE '%.go' AND t.project = ?1"
    " AND t.file_path = ?2 AND s.file_path <> ?2 AND e.type = 'DEFINES_METHOD'"
    /* A Rust impl can lie in any file: the surfaces tell where. */
    " UNION SELECT NULL, s.name FROM nodes s CROSS JOIN edges e ON e.source_id = s.id"
    " WHERE ?2 LIKE '%.rs' AND s.project = ?1 AND s.file_path = ?2 AND e.type = 'IMPLEMENTS'"
    /* The other files of a definition with variants are read again as well
     * (closure_add_variant_partners), so their edges need their writers too. */
    " UNION SELECT o.file_path, NULL FROM nodes s CROSS JOIN edges d ON d.source_id = s.id"
    " CROSS JOIN nodes t ON t.id = d.target_id CROSS JOIN edges e ON e.target_id = t.id"
    " CROSS JOIN nodes o ON o.id = e.source_id"
    " WHERE s.project = ?1 AND s.file_path = ?2 AND s.label IN ('File', 'Module')"
    " AND d.type = 'DEFINES' AND e.type = 'DEFINES' AND o.label IN ('File', 'Module')"
    " AND json_array_length(t.properties, '$.variants') > 1 AND o.file_path NOT IN (?2, '')"
    /* The file that registers a route writes the HANDLES edge of the handler,
     * and has a CALLS edge to the route. Each of the two needs the other. */
    " UNION SELECT o.file_path, NULL FROM nodes s CROSS JOIN edges e ON e.source_id = s.id"
    " CROSS JOIN edges p ON p.target_id = e.target_id CROSS JOIN nodes o ON o.id = p.source_id"
    " WHERE s.project = ?1 AND s.file_path = ?2 AND o.file_path NOT IN (?2, '')"
    " AND ((e.type = 'HANDLES' AND p.type = 'CALLS'"
    " AND json_extract(p.properties, '$.via') = 'route_registration')"
    " OR (e.type = 'CALLS' AND p.type = 'HANDLES'"
    " AND json_extract(e.properties, '$.via') = 'route_registration'))";

/* Re-read `path` too, unless it is in the queue already. */
static bool closure_queue_writer(closure_plan_run_t *run, CBMHashTable *left, const char **queue,
                                 int *count, const char *path) {
    const char *writer = cbm_ht_get(left, path);
    if (!writer) {
        return true;
    }
    char *copy = strdup(writer);
    if (!copy) {
        return false;
    }
    run->dependents[run->dependent_count++] = copy;
    queue[(*count)++] = copy;
    cbm_ht_delete(left, writer);
    return true;
}

/* Reading a file again drops the edges that start in it. Some of them are
 * written by another file, so that file must be read again too. */
static const char *closure_edge_writers_in_c(closure_plan_run_t *run) {
    /* `a.ts` and `a.md` share the QN of their module, `a.c` and `a.h` those of
     * their functions as well. The graph has one node for both files. */
    char **modules = calloc((size_t)run->file_count + SKIP_ONE, sizeof(*modules));
    CBMHashTable *last_of = cbm_ht_create((size_t)run->file_count + SKIP_ONE);
    int *before = calloc((size_t)run->file_count + SKIP_ONE, sizeof(*before));
    int delta = run->n_changed + run->n_deleted;
    size_t cap = (size_t)delta + (size_t)run->dependent_count + (size_t)run->file_count + SKIP_ONE;
    char **dependents = realloc(run->dependents, cap * sizeof(*dependents));
    if (dependents) {
        run->dependents = dependents;
    }
    const char **queue = calloc(cap, sizeof(*queue));
    CBMHashTable *left = cbm_ht_create((size_t)run->file_count * 2 + SKIP_ONE);
    sqlite3_stmt *stmt = NULL;
    bool ok = modules && last_of && before && dependents && queue && left &&
              sqlite3_prepare_v2(cbm_store_get_db(run->store), closure_edge_writers_sql,
                                 CBM_NOT_FOUND, &stmt, NULL) == SQLITE_OK;
    int count = 0;
    int first_dependent = run->dependent_count;
    for (int i = 0; ok && i < run->file_count; i++) {
        cbm_ht_set(left, run->files[i].rel_path, (void *)run->files[i].rel_path);
        modules[i] = cbm_pipeline_fqn_module(run->project, run->files[i].rel_path);
        ok = modules[i] != NULL;
        if (ok) {
            before[i] = (int)(uintptr_t)cbm_ht_set(last_of, modules[i], (void *)(uintptr_t)(i + 1));
        }
    }
    for (int i = 0; ok && i < delta; i++) {
        queue[count++] = run->changed_paths[i];
        cbm_ht_delete(left, run->changed_paths[i]);
    }
    for (int i = 0; ok && i < run->dependent_count; i++) {
        if (cbm_ht_get(left, run->dependents[i])) {
            queue[count++] = run->dependents[i];
            cbm_ht_delete(left, run->dependents[i]);
        }
    }
    for (int i = 0; ok && i < count; i++) {
        char *module = cbm_pipeline_fqn_module(run->project, queue[i]);
        ok = module != NULL;
        for (int j = ok ? (int)(uintptr_t)cbm_ht_get(last_of, module) : 0; ok && j > 0;
             j = before[j - SKIP_ONE]) {
            ok = closure_queue_writer(run, left, queue, &count, run->files[j - SKIP_ONE].rel_path);
        }
        free(module);
        sqlite3_reset(stmt);
        sqlite3_bind_text(stmt, 1, run->project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
        sqlite3_bind_text(stmt, 2, queue[i], CBM_NOT_FOUND, SQLITE_TRANSIENT);
        int rc = SQLITE_ERROR;
        while (ok && (rc = sqlite3_step(stmt)) == SQLITE_ROW) {
            const char *path = (const char *)sqlite3_column_text(stmt, 0);
            const char *type = (const char *)sqlite3_column_text(stmt, 1);
            for (int j = 0; ok && j < (path ? SKIP_ONE : run->plan->stored_count); j++) {
                const char *writer =
                    path ? path : edge_writer_implementor(run, j, queue[i], type ? type : "");
                ok = !writer || closure_queue_writer(run, left, queue, &count, writer);
            }
        }
        ok = ok && rc == SQLITE_DONE;
    }
    mori_rust_modules_free(run->rust_modules);
    run->rust_modules = NULL;
    sqlite3_finalize(stmt);
    cbm_ht_free(last_of);
    for (int i = 0; modules && i < run->file_count; i++) {
        free(modules[i]);
    }
    free(modules);
    free(before);
    cbm_ht_free(left);
    free(queue);
    if (run->dependent_count > first_dependent) {
        cbm_log_info("incremental.closure_edge_writers", "files",
                     itoa_buf(run->dependent_count - first_dependent));
    }
    return ok ? NULL : "edge_writer_query_failed";
}
#endif

static bool edge_writer_put(void *data, const char *path) {
    closure_plan_run_t *run = data;
    char *copy = strdup(path);
    if (copy) {
        run->dependents[run->dependent_count++] = copy;
    }
    return copy != NULL;
}

/* Reading a file again drops the edges that start in it. Some of them are
 * written by another file, so that file must be read again too. */
static const char *closure_plan_find_edge_writers(closure_plan_run_t *run) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    run->named_end = run->dependent_count;
#endif
    int first = run->dependent_count;
    size_t cap = (size_t)first + (size_t)run->file_count + SKIP_ONE;
    char **dependents = realloc(run->dependents, cap * sizeof(*dependents));
    if (dependents) {
        run->dependents = dependents;
    }
    const char **files = calloc((size_t)run->file_count + SKIP_ONE, sizeof(*files));
    bool ok = dependents && files;
    if (ok) {
        for (int i = 0; i < run->file_count; i++) {
            files[i] = run->files[i].rel_path;
        }
        cbm_edge_writer_paths_t paths = {
            .files = files,
            .file_count = run->file_count,
            .changed = (const char *const *)run->changed_paths,
            .changed_count = run->n_changed + run->n_deleted,
            .dependents = (const char *const *)run->dependents,
            .dependent_count = first,
        };
        ok = cbm_rust_edge_writers(run->store, run->project, &paths, run, edge_writer_implementor,
                                   run->plan->stored_count, edge_writer_put);
    }
    mori_rust_modules_free(run->rust_modules);
    run->rust_modules = NULL;
    free(files);
    if (run->dependent_count > first) {
        cbm_log_info("incremental.closure_edge_writers", "files",
                     itoa_buf(run->dependent_count - first));
    }
    return ok ? NULL : "edge_writer_query_failed";
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The files that edge_writers.rs or the C code adds, one per line. */
const char *cbm_pipeline_test_edge_writers(bool rust, cbm_store_t *store, const char *project,
                                           cbm_file_info_t *files, int file_count, char **changed,
                                           int changed_count, const char *dependent,
                                           cbm_lsp_surface_row_t *surfaces, int surface_count,
                                           char *out, size_t size) {
    closure_plan_t plan = {.stored_rows = surfaces, .stored_count = surface_count};
    closure_plan_run_t run = {.plan = &plan,
                              .store = store,
                              .project = project,
                              .files = files,
                              .file_count = file_count,
                              .changed_paths = changed,
                              .n_changed = changed_count};
    if (dependent) {
        run.dependents = malloc(sizeof(*run.dependents));
        if (!run.dependents || !edge_writer_put(&run, dependent)) {
            free(run.dependents);
            return "alloc";
        }
    }
    const char *reason =
        rust ? closure_plan_find_edge_writers(&run) : closure_edge_writers_in_c(&run);
    size_t used = 0;
    out[0] = '\0';
    for (int i = 0; i < run.dependent_count; i++) {
        if (!reason && used < size) {
            used += (size_t)snprintf(out + used, size - used, "%s\n", run.dependents[i]);
        }
        free(run.dependents[i]);
    }
    free(run.dependents);
    return reason;
}
#endif

static const char *closure_plan_check_infra_dependents(closure_plan_run_t *run) {
    /* These get their edges from a pass over all files of their kind. */
    if (cbm_rust_refuse_kubernetes(run->store, run->project, cbm_pipeline_repo_path(run->pipeline),
                                   (const char *const *)run->dependents, run->dependent_count,
                                   run->dependent_count)) {
        return "k8s_dependent";
    }
    if (cbm_rust_refuse_terraform((const char *const *)run->dependents, run->dependent_count)) {
        return "terraform_dependent";
    }
    if (closure_touches_infra_routes(run, run->dependents, run->dependent_count,
                                     run->dependent_count)) {
        return "infra_route_dependent";
    }
    return cbm_rust_refuse_ansible_dependent(
        run->store, run->project, (const char *const *)run->dependents, run->dependent_count);
}

static void closure_member_trace(const closure_plan_run_t *run, char step, const char *path) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (run->member_test && run->member_test->observe) {
        run->member_test->observe(run->member_test->userdata, step, path);
    }
#else
    (void)run;
    (void)step;
    (void)path;
#endif
}

static bool closure_member_discovered(const closure_plan_run_t *run, const char *path) {
    closure_member_trace(run, 'D', path);
    return cbm_ht_get(run->files_by_path, path) != NULL;
}

static bool closure_member_contains(const closure_plan_run_t *run, const char *path) {
    closure_member_trace(run, 'H', path);
    return cbm_ht_get(run->closure_set, path) != NULL;
}

static void closure_member_insert(closure_plan_run_t *run, const char *path) {
    closure_member_trace(run, 'I', path);
    cbm_ht_set(run->closure_set, path, (void *)path);
}

static const char *closure_member_variants(closure_plan_run_t *run) {
    closure_member_trace(run, 'V', NULL);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (run->member_test) {
        const char *decline = run->member_test->variant_decline;
        const char *path = run->member_test->variant_path;
        if (!decline && path) {
            const cbm_file_info_t *file = cbm_ht_get(run->files_by_path, path);
            cbm_ht_set(run->closure_set, file->rel_path, file->rel_path);
        }
        return decline;
    }
#endif
    closure_variants_t variants = {
        .store = run->store,
        .project = run->project,
        .closure_set = run->closure_set,
        .files_by_path = run->files_by_path,
        .paths = run->changed_paths,
        .path_count = run->n_changed + run->n_deleted,
        .changed_count = run->n_changed,
        .dependents = run->dependents,
        .dependent_count = run->dependent_count,
    };
    return closure_add_variant_partners(&variants);
}

static bool closure_member_binds_lines(const closure_plan_run_t *run, const char *path) {
    closure_member_trace(run, 'L', path);
    const cbm_file_info_t *file = cbm_ht_get(run->files_by_path, path);
    return file && cbm_doclinks_binds_lines(file->language);
}

static void closure_member_count_line(closure_plan_run_t *run) {
    run->n_row_dependents++;
}

static void closure_member_name_rows(closure_plan_run_t *run) {
    closure_member_trace(run, 'N', NULL);
    if (cbm_ht_count(run->removed_names) > 0) {
        cbm_rust_doc_rows_of_names(run->plan->doc_rows, run->plan->doc_row_count, doc_row_has_name,
                                   run->removed_names, doc_row_put, run->row_deps);
    }
}

static void closure_member_path_rows(closure_plan_run_t *run) {
    closure_member_trace(run, 'M', NULL);
    cbm_rust_doc_rows_of_members(run->plan->doc_rows, run->plan->doc_row_count,
                                 (const char *const *)run->changed_paths,
                                 run->n_changed + run->n_deleted, doc_row_put, run->row_deps);
}

typedef struct closure_member_ops closure_member_ops_t;
typedef bool (*closure_member_row_fn)(closure_plan_run_t *, const char *,
                                      const closure_member_ops_t *);

typedef struct {
    char *const *changed;
    int changed_count;
    char *const *dependents;
    int dependent_count;
    char *const *line_docs;
    int line_doc_count;
} closure_member_paths_t;

struct closure_member_ops {
    bool (*discovered)(const closure_plan_run_t *, const char *);
    bool (*contains)(const closure_plan_run_t *, const char *);
    void (*insert)(closure_plan_run_t *, const char *);
    const char *(*variants)(closure_plan_run_t *);
    bool (*binds_lines)(const closure_plan_run_t *, const char *);
    void (*count_line)(closure_plan_run_t *);
    void (*name_rows)(closure_plan_run_t *);
    void (*path_rows)(closure_plan_run_t *);
    void (*walk_rows)(closure_plan_run_t *, closure_member_row_fn, const closure_member_ops_t *);
};

extern const char *mori_closure_expand_members(closure_plan_run_t *run,
                                               const closure_member_paths_t *paths,
                                               const closure_member_ops_t *ops);

typedef struct {
    closure_plan_run_t *run;
    closure_member_row_fn admit;
    const closure_member_ops_t *ops;
    int added;
} closure_member_row_walk_t;

static void closure_member_row_visit(const char *path, void *value, void *userdata) {
    (void)value;
    closure_member_row_walk_t *walk = userdata;
    if (walk->admit(walk->run, path, walk->ops)) {
        walk->added++;
    }
}

static void closure_member_walk_rows(closure_plan_run_t *run, closure_member_row_fn admit,
                                     const closure_member_ops_t *ops) {
    closure_member_trace(run, 'W', NULL);
    closure_member_row_walk_t walk = {.run = run, .admit = admit, .ops = ops};
    cbm_ht_foreach(run->row_deps, closure_member_row_visit, &walk);
    /* This metric counts new unresolved-row owners, replacing the line count. */
    run->n_row_dependents = walk.added;
}

static const char *closure_plan_expand_members(closure_plan_run_t *run) {
    static const closure_member_ops_t ops = {
        .discovered = closure_member_discovered,
        .contains = closure_member_contains,
        .insert = closure_member_insert,
        .variants = closure_member_variants,
        .binds_lines = closure_member_binds_lines,
        .count_line = closure_member_count_line,
        .name_rows = closure_member_name_rows,
        .path_rows = closure_member_path_rows,
        .walk_rows = closure_member_walk_rows,
    };
    const closure_member_paths_t paths = {
        .changed = run->changed_paths,
        .changed_count = run->n_changed,
        .dependents = run->dependents,
        .dependent_count = run->dependent_count,
        .line_docs = run->line_docs,
        .line_doc_count = run->line_doc_count,
    };
    return mori_closure_expand_members(run, &paths, &ops);
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
bool cbm_pipeline_test_closure_members(const cbm_closure_members_test_input_t *input,
                                       cbm_closure_members_test_report_fn report) {
    closure_plan_t plan = {.doc_rows = input->rows, .doc_row_count = input->row_count};
    closure_plan_run_t run = {
        .plan = &plan,
        .files_by_path = cbm_ht_create(0),
        .closure_set = cbm_ht_create(0),
        .removed_names = cbm_ht_create(0),
        .row_deps = cbm_ht_create(0),
        .changed_paths = input->changed_paths,
        .n_changed = input->changed_count,
        .n_deleted = input->deleted_count,
        .dependents = input->dependents,
        .dependent_count = input->dependent_count,
        .line_docs = input->line_docs,
        .line_doc_count = input->line_doc_count,
        .member_test = input,
    };
    bool ready = run.files_by_path && run.closure_set && run.removed_names && run.row_deps;
    if (ready) {
        for (int i = 0; i < input->file_count; i++) {
            cbm_ht_set(run.files_by_path, input->files[i].rel_path, &input->files[i]);
        }
        if (input->preseed) {
            cbm_ht_set(run.closure_set, input->preseed, (void *)input->preseed);
        }
        if (input->removed_name) {
            cbm_ht_set(run.removed_names, input->removed_name, (void *)input->removed_name);
        }
        const char *decline = closure_plan_expand_members(&run);
        report(input->userdata, decline, run.closure_set, run.n_row_dependents);
    }
    cbm_ht_free(run.row_deps);
    cbm_ht_free(run.removed_names);
    cbm_ht_free(run.closure_set);
    cbm_ht_free(run.files_by_path);
    return ready;
}
#endif

static int closure_plan_member_count(const closure_plan_run_t *run) {
    return (int)cbm_ht_count(run->closure_set);
}

static const char *closure_plan_materialize(closure_plan_run_t *run, int closure_count) {
    run->plan->files = (cbm_file_info_t *)calloc((size_t)(closure_count ? closure_count : 1),
                                                 sizeof(cbm_file_info_t));
    if (!run->plan->files) {
        return "alloc";
    }
    run->plan->count = 0;
    for (int i = 0; i < run->file_count; i++) {
        if (cbm_ht_get(run->closure_set, run->files[i].rel_path)) {
            run->plan->files[run->plan->count++] = run->files[i];
        }
    }
    return NULL;
}

static const char *closure_plan_check_graphql_plan(closure_plan_run_t *run) {
    return closure_graphql_decline_plan(
        run->store, run->project, cbm_pipeline_repo_path(run->pipeline), run->plan, run->stored,
        run->stored_count, run->files, run->file_count);
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* Why the last plan declined, or the files that it reads again, one per line. After
 * them the names that it looked for and the files with a stored link, with a `=`. */
static char closure_last_plan[CBM_SZ_64K];
static size_t closure_last_plan_used;

const char *cbm_pipeline_test_last_plan(void) {
    return closure_last_plan;
}

static void closure_plan_note_line(const char *what, const char *text, int kind) {
    size_t room = sizeof(closure_last_plan) - closure_last_plan_used;
    int length =
        kind ? snprintf(closure_last_plan + closure_last_plan_used, room, "%s%s %d\n", what, text,
                        kind)
             : snprintf(closure_last_plan + closure_last_plan_used, room, "%s%s\n", what, text);
    if (length > 0 && (size_t)length < room) {
        closure_last_plan_used += (size_t)length;
    }
}

static void closure_plan_note(const closure_plan_run_t *run, const char *decline) {
    closure_last_plan_used = 0;
    closure_plan_note_line("", decline ? decline : "repair", 0);
    for (int i = 0; !decline && i < run->plan->count; i++) {
        closure_plan_note_line("", run->plan->files[i].rel_path, 0);
    }
    for (size_t i = 0; i < run->names.count; i++) {
        closure_plan_note_line("= name ", run->names.items[i].text, run->names.items[i].kind);
    }
    for (size_t i = 0; i < run->go_methods.count; i++) {
        closure_plan_note_line("= method ", run->go_methods.items[i].text, 0);
    }
    for (int i = 0; !decline && i < run->dependent_count; i++) {
        closure_plan_note_line(i < run->linked_end  ? "= linked "
                               : i < run->value_end ? "= value "
                               : i < run->named_end ? "= named "
                                                    : "= writer ",
                               run->dependents[i], 0);
        for (int f = 0; i >= run->value_end && i < run->named_end && f < run->file_count; f++) {
            const cbm_file_info_t *file = &run->files[f];
            if (strcmp(file->rel_path, run->dependents[i]) != 0) {
                continue;
            }
            for (size_t n = 0; n < run->names.count; n++) {
                closure_scan_file_t scan = {.path = file->path,
                                            .rel_path = file->rel_path,
                                            .markdown = file->language == CBM_LANG_MARKDOWN};
                if (mori_closure_find_names(&run->names.items[n], 1, &scan, 1, 1) && scan.hit) {
                    closure_plan_note_line("=   by ", run->names.items[n].text,
                                           run->names.items[n].kind);
                }
            }
        }
    }
}
#else
#define closure_plan_note(run, decline) ((void)0)
#endif

static int closure_plan_finish(closure_plan_run_t *run, const char *decline) {
    closure_plan_note(run, decline);
    if (!decline) {
        run->plan->n_changed = run->n_changed;
        run->plan->n_dependents = run->dependent_count;
        /* Two calls, not one: itoa_buf recycles a four-slot ring, so six
         * conversions in a single call print two corrupted fields (observed:
         * surface_changed reporting the elapsed-ms value at kernel scale). */
        cbm_log_info("incremental.closure_plan", "changed", itoa_buf(run->n_changed),
                     "surface_changed", itoa_buf(run->n_surface_changed), "deleted",
                     itoa_buf(run->n_deleted), "dependents", itoa_buf(run->dependent_count));
        cbm_log_info("incremental.closure_plan_done", "closure", itoa_buf(run->plan->count),
                     "doc_link_dependents", itoa_buf(run->n_row_dependents), "elapsed_ms",
                     itoa_buf((int)elapsed_ms(run->started)));
    }
    cbm_path_alias_collection_free(run->plan_aliases);
    free(run->probe_files);
    cbm_store_free_lsp_surfaces(run->probe_rows, run->probe_count);
    cbm_store_free_dependent_files(run->dependents, run->dependent_count);
    cbm_store_free_dependent_files(run->line_docs, run->line_doc_count);
    free(run->changed_paths);
    cbm_ht_free(run->files_by_path);
    cbm_ht_free(run->closure_set);
    cbm_ht_free(run->row_deps); /* keys borrowed from plan->doc_rows */
    cbm_ht_free(run->stored_paths);
    free(run->names.items);
    cbm_arena_destroy(&run->names.arena);
    free(run->go_methods.items);
    cbm_arena_destroy(&run->go_methods.arena);
    surface_name_set_free(run->removed_names);
    if (decline) {
        cbm_log_info("incremental.closure_decline", "reason", decline, "elapsed_ms",
                     itoa_buf((int)elapsed_ms(run->started)));
        cbm_pipeline_note_route(run->pipeline, "full", decline);
        cbm_store_free_lsp_surfaces(run->plan->stored_rows, run->plan->stored_count);
        int fatal_rc = run->plan->fatal_rc;
        cbm_store_free_doc_links(run->plan->doc_rows, run->plan->doc_row_count);
        memset(run->plan, 0, sizeof(*run->plan));
        run->plan->fatal_rc = fatal_rc;
        return 0;
    }
    return 1;
}

/* Build a repair plan without mutating the stored generation. Returns 1
 * on success or 0 with a logged decline and any fatal status in *plan. */
static int closure_try_plan(cbm_pipeline_t *p, cbm_store_t *store, const char *project,
                            cbm_file_info_t *files, int file_count, const cbm_file_hash_t *stored,
                            int stored_count, const cbm_file_hash_t *fresh, int fresh_count,
                            closure_plan_t *plan) {
    closure_plan_run_t run = {
        .pipeline = p,
        .store = store,
        .project = project,
        .files = files,
        .file_count = file_count,
        .stored = stored,
        .stored_count = stored_count,
        .fresh = fresh,
        .fresh_count = fresh_count,
        .plan = plan,
    };
    static const closure_plan_ops_t ops = {
        .budget_floor_files = CLOSURE_BUDGET_FLOOR_FILES,
        .budget_percent = CLOSURE_BUDGET_PERCENT,
        .classify_manifest = closure_plan_classify_manifest,
        .check_doc_scope = closure_plan_check_doc_scope,
        .check_k8s = closure_plan_check_k8s,
        .check_terraform = closure_plan_check_terraform,
        .check_graphql = closure_plan_check_graphql,
        .check_ansible = closure_plan_check_ansible,
        .check_stem_marks = closure_plan_check_stem_marks,
        .check_env_join = closure_plan_check_env_join,
        .probe_surfaces_and_dependents = closure_plan_probe_surfaces_and_dependents,
        .find_name_users = closure_plan_find_name_users,
        .find_edge_writers = closure_plan_find_edge_writers,
        .check_infra_dependents = closure_plan_check_infra_dependents,
        .expand_members = closure_plan_expand_members,
        .member_count = closure_plan_member_count,
        .materialize = closure_plan_materialize,
        .check_graphql_plan = closure_plan_check_graphql_plan,
        .finish = closure_plan_finish,
    };
    return mori_closure_plan(&run, &ops, file_count);
}

static bool incremental_retained_capture_complete(cbm_store_t *store, const char *project) {
    cbm_coverage_meta_t meta = {0};
    bool complete = cbm_store_coverage_meta_get(store, project, &meta) == CBM_STORE_OK &&
                    meta.coverage_version >= CBM_UNRESOLVED_CALL_COVERAGE_VERSION &&
                    meta.unresolved_calls_complete;
    cbm_store_coverage_meta_clear(&meta);
    return complete;
}

typedef struct {
    const char *root;
    const char *const *purge_paths;
    int purge_count;
    const cbm_lsp_surface_row_t *fresh_rows;
    int fresh_count;
    const cbm_pipeline_generation_t *generation;
    /* Stored files that discovery missed and that are not surely gone. */
    const cbm_file_hash_t *kept;
    int kept_count;
    const cbm_pipeline_t *pipeline;
} closure_publish_t;

/* Keep the SQLite statement and native row layout on the storage side. The
 * clone already has the retained files' surfaces, so only replace purged rows. */
static bool closure_replace_surfaces(const closure_publish_t *run, cbm_store_t *staging) {
    const char *project = run->generation->project;
    sqlite3 *db = cbm_store_get_db(staging);
    sqlite3_stmt *del = NULL;
    if (!db ||
        sqlite3_prepare_v2(db, "DELETE FROM lsp_surface WHERE project = ?1 AND rel_path = ?2",
                           CBM_NOT_FOUND, &del, NULL) != SQLITE_OK) {
        return false;
    }
    bool ok = true;
    for (int i = 0; ok && i < run->purge_count; i++) {
        sqlite3_reset(del);
        sqlite3_bind_text(del, 1, project, CBM_NOT_FOUND, SQLITE_TRANSIENT);
        sqlite3_bind_text(del, 2, run->purge_paths[i], CBM_NOT_FOUND, SQLITE_TRANSIENT);
        ok = sqlite3_step(del) == SQLITE_DONE;
    }
    sqlite3_finalize(del);
    return ok && cbm_store_upsert_lsp_surface_batch(staging, run->fresh_rows, run->fresh_count) ==
                     CBM_STORE_OK;
}

static bool closure_refresh_project(cbm_pipeline_t *p, cbm_store_t *staging, const char *project) {
    struct timespec t;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    cbm_pipeline_set_committed_counts(p, cbm_store_count_nodes(staging, project),
                                      cbm_store_count_edges(staging, project));
    cbm_log_info("delta.committed_counts", "elapsed_ms", itoa_buf((int)elapsed_ms(t)));
    /* The cloned project row still points to the last full build's root. */
    return cbm_store_upsert_project(staging, project, cbm_pipeline_repo_path(p)) == CBM_STORE_OK;
}

/* A file that the repair itself read must not have moved: the plan compared
 * its declarations before the repair read it again. */
static bool closure_settle_manifest(const closure_publish_t *run, const cbm_file_hash_t *baseline,
                                    int baseline_count, cbm_file_hash_t **fresh, int *count) {
    return cbm_pipeline_settle_manifest(run->root, baseline, baseline_count, fresh, count,
                                        (char *const *)run->purge_paths, run->purge_count);
}

static bool closure_publish_cancelled(cbm_pipeline_t *p) {
    return atomic_load(cbm_pipeline_cancelled_ptr(p)) != 0;
}

/* The order in which a manifest is stored. */
static int compare_manifest_paths(const void *left, const void *right) {
    return strcmp(((const cbm_file_hash_t *)left)->rel_path,
                  ((const cbm_file_hash_t *)right)->rel_path);
}

static int closure_install_stage(const closure_publish_t *run, char *stage,
                                 const cbm_file_hash_t *manifest, int count) {
    struct timespec t;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    cbm_pipeline_generation_t generation = *run->generation;
    generation.manifest = manifest;
    generation.manifest_count = count;
    /* The nodes of a kept file stay, so its row must stay too. No file has this
     * digest: the next run checks the file again, and reads it if it can, also if
     * its text is the old one. Files that it calls may have changed since. */
    cbm_file_hash_t *rows = NULL;
    if (run->kept_count > 0) {
        rows = malloc((size_t)(count + run->kept_count) * sizeof(*rows));
        if (!rows) {
            cbm_pipeline_discard_stage(stage);
            free(stage);
            return CBM_PIPELINE_ABORT_PRESERVE_DB;
        }
        memcpy(rows, manifest, (size_t)count * sizeof(*rows));
        for (int i = 0; i < run->kept_count; i++) {
            if (count > 0 && bsearch(&run->kept[i], manifest, (size_t)count, sizeof(*manifest),
                                     compare_manifest_paths)) {
                continue; /* the manifest has the file, with its digest */
            }
            /* Such a file never has nodes. Without aliases it is no input either, and a
             * row for it would start a repair in every run. A closed file can still
             * have them: its row tells a later run to look at the calls again. */
            if (closure_is_alias_config(NULL, run->kept[i].rel_path) &&
                !closure_path_closed(run->pipeline, run->kept[i].rel_path)) {
                continue;
            }
            cbm_file_hash_t *row = &rows[generation.manifest_count++];
            *row = run->kept[i];
            row->project = generation.project;
            if (!row->sha256 || strcmp(row->sha256, CBM_FILE_HASH_TAKEN_OVER) != 0) {
                row->sha256 = CBM_FILE_HASH_KEPT;
            }
        }
        generation.manifest = rows;
    }
    int rc = cbm_pipeline_publish_staged(stage, &generation, false, true);
    free(rows);
    cbm_log_info("delta.publish_total", "elapsed_ms", itoa_buf((int)elapsed_ms(t)));
    return rc;
}

typedef struct {
    int force_full;
    int abort_preserve_db;
    int discover_limit;
    int resource_limit;
    void (*before_manifest)(void);
    bool (*cancelled)(cbm_pipeline_t *);
    bool (*settle)(const closure_publish_t *, const cbm_file_hash_t *, int, cbm_file_hash_t **,
                   int *);
    bool (*replace_surfaces)(const closure_publish_t *, cbm_store_t *);
    bool (*refresh_project)(cbm_pipeline_t *, cbm_store_t *, const char *);
    int (*install)(const closure_publish_t *, char *, const cbm_file_hash_t *, int);
} closure_publish_ops_t;

/* Before install, stage/store still belong to the C caller. Rust clears
 * both slots when handing the closed stage to the shared publisher. */
extern int mori_closure_publish(const closure_publish_t *run, const closure_publish_ops_t *ops,
                                cbm_pipeline_t *p, const char *project,
                                const cbm_file_hash_t *baseline, int baseline_count,
                                cbm_store_t **staging, char **stage);

static const closure_publish_ops_t closure_publish_ops = {
    .force_full = CBM_PIPELINE_FORCE_FULL_REINDEX,
    .abort_preserve_db = CBM_PIPELINE_ABORT_PRESERVE_DB,
    .discover_limit = CBM_DISCOVER_LIMIT_EXCEEDED,
    .resource_limit = CBM_PIPELINE_RESOURCE_LIMIT,
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    .before_manifest = cbm_pipeline_persist_test_run_before_final_manifest,
#endif
    .cancelled = closure_publish_cancelled,
    .settle = closure_settle_manifest,
    .replace_surfaces = closure_replace_surfaces,
    .refresh_project = closure_refresh_project,
    .install = closure_install_stage,
};

/* ── Delta-repair orchestration (closure route) ──────────────────
 *
 * The closure route's executor: clone the live generation, repair the
 * closure against proxy nodes carrying real database ids, patch the clone
 * transactionally, publish through the shared staged tail. No full graph
 * load, no full dump. Repair failures discard the stage and request a full
 * rebuild. Publication returns its own abort, resource or persist status.
 *
 * Takes ownership of changed_files/deleted/mode_skipped/old_cov/plan and
 * closes `store` (the routing read connection). */
typedef struct {
    cbm_pipeline_t *pipeline;
    const char *db_path;
    const char *project;
    const cbm_file_hash_t *baseline_manifest;
    int baseline_count;
    closure_plan_t *plan;
    cbm_file_info_t *changed_files;
    int changed_count;
    char **deleted;
    int deleted_count;
    cbm_file_hash_t *mode_skipped;
    int mode_skipped_count;
    cbm_coverage_row_t *old_cov;
    int old_cov_count;
    bool retained_unresolved_complete;
    cbm_store_t *route_store;
    const cbm_file_info_t *files;
    int file_count;
    struct timespec started;
    struct timespec repair_start;
    struct timespec snapshot_start;

    char *stage;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    incr_test_open_stage_t test_open_stage;
    incr_test_rehydrate_schedule_t test_rehydrate_schedule;
    incr_test_rebuild_t test_rebuild;
    incr_test_patch_t test_patch;
    bool test_fail_purge_sql;
#endif
    cbm_store_t *staging;
    cbm_delta_saved_edge_t *snapshot;
    int snapshot_count;
    cbm_gbuf_t *gbuf;
    cbm_registry_t *registry;
    cbm_path_alias_collection_t *path_aliases;
    CBMHashTable *stale_surface_set;
    closure_resolve_t cr;
    bool cr_arena_live;
    const char **purge_paths;
    bool *purge_stored;         /* the index held purge_paths[i] */
    bool purged_definitions;    /* a purged file held a definition */
    bool doc_candidates_merged; /* the staged rows are complete */
    int purge_count;
    cbm_coverage_row_t *cov;
    cbm_stem_marks_t stem_marks;
    cbm_envjoin_base_t envjoin_base;
    cbm_doclink_scope_t *doc_base;
    int doc_base_count;
    cbm_doc_link_row_t *doc_fresh;
    int doc_fresh_count;
    cbm_doc_link_row_t *doc_rows;
    int doc_row_count;
    bool doc_failed;
    CBMArena decl_arena;
    const char **decl_files;
    int decl_count;
    const char **hub_images;
    int hub_count;
    int64_t max_db_id;
} closure_run_t;

typedef struct {
    int force_full;
    int abort_preserve;
    bool (*open_stage)(closure_run_t *);
    bool (*snapshot_and_purge)(closure_run_t *);
    bool (*rehydrate)(closure_run_t *);
    int (*rebuild)(closure_run_t *);
    bool (*patch)(closure_run_t *);
    bool (*refresh_git)(closure_run_t *);
    int (*publish)(closure_run_t *);
    void (*finish)(closure_run_t *, int);
} closure_execute_ops_t;

extern int mori_closure_execute(closure_run_t *run, const closure_execute_ops_t *ops,
                                bool git_only);

typedef struct {
    void (*prepare)(closure_run_t *);
    bool (*clone)(closure_run_t *);
    bool (*open)(closure_run_t *);
} closure_open_stage_ops_t;

extern bool mori_closure_open_stage(closure_run_t *run, const closure_open_stage_ops_t *ops);

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
static void closure_observe_stage_step(closure_run_t *run, char step) {
    if (run->test_open_stage.observe) {
        run->test_open_stage.observe(run->test_open_stage.userdata, step, run->stage);
    }
}
#endif

static void closure_prepare_stage(closure_run_t *run) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_stage_step(run, 'P');
#endif
    cbm_store_close(run->route_store);
    /* The repair re-extracts files: their Module QNs follow the stem
     * collisions of the whole discovered set, as in a full run. */
    cbm_stem_marks_init(&run->stem_marks, run->project, run->files, run->file_count);
    /* The env join's inputs in the files the repair leaves alone. */
    cbm_arena_init_lazy(&run->envjoin_base.arena, CBM_SZ_4K);
    cbm_arena_init_lazy(&run->decl_arena, CBM_SZ_4K);
}

static bool closure_clone_stage(closure_run_t *run) {
    const char *clone_from = run->db_path;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_stage_step(run, 'C');
    if (run->test_open_stage.clone_from) {
        clone_from = run->test_open_stage.clone_from;
    }
#endif
    struct timespec t;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    if (cbm_delta_stage_clone(clone_from, &run->stage) != 0) {
        return false;
    }
    cbm_log_info("delta.clone", "elapsed_ms", itoa_buf((int)elapsed_ms(t)));
    return true;
}

static bool closure_open_writable_stage(closure_run_t *run) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_stage_step(run, 'O');
#endif
    struct timespec t;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    run->staging = cbm_store_open_path(run->stage);
    if (!run->staging) {
        return false;
    }
    cbm_log_info("delta.staging_open", "elapsed_ms", itoa_buf((int)elapsed_ms(t)));
    return true;
}

static bool closure_execute_open_stage(closure_run_t *run) {
    static const closure_open_stage_ops_t ops = {
        .prepare = closure_prepare_stage,
        .clone = closure_clone_stage,
        .open = closure_open_writable_stage,
    };
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (atomic_exchange(&g_incr_test_open_stage_pending, false)) {
        run->test_open_stage = g_incr_test_open_stage;
    }
#endif
    return mori_closure_open_stage(run, &ops);
}

typedef struct {
    void (*load_build_declarers)(void *);
    bool (*load_image_components)(void *);
    bool (*build_purge_paths)(void *);
    bool (*snapshot_inbound)(void *);
    bool (*purge)(void *);
} closure_purge_ops_t;

extern bool mori_closure_prepare_purge(void *run, const closure_purge_ops_t *ops);

static void closure_load_build_declarers(void *data) {
    closure_run_t *run = data;
    /* Save declarers before the purge drops any of their edges. */
    run->decl_count =
        cbm_delta_build_decl_files(run->staging, run->project, &run->decl_arena, &run->decl_files);
    run->decl_count = run->decl_count > 0 ? run->decl_count : 0;
}

static bool closure_load_image_components(void *data) {
    closure_run_t *run = data;
    run->hub_count =
        cbm_delta_image_components(run->staging, run->project, &run->decl_arena, &run->hub_images);
    return run->hub_count >= 0;
}

static const char *closure_file_path(void *data, int file) {
    return ((closure_run_t *)data)->files[file].rel_path;
}

static bool closure_purge_folder(void *data, const char *path, size_t len) {
    closure_run_t *run = data;
    const char *folder = cbm_arena_strndup(&run->decl_arena, path, len);
    if (!folder) {
        return false;
    }
    run->purge_paths[run->purge_count++] = folder;
    return true;
}

static bool closure_build_purge_paths(void *data) {
    closure_run_t *run = data;
    /* Purge set = closure files + deleted files + the folders these leave
     * empty. */
    run->purge_count = run->changed_count + run->deleted_count;
    size_t folders = 0;
    for (int i = 0; i < run->deleted_count; i++) {
        for (const char *at = run->deleted[i]; (at = strchr(at, '/')) != NULL; at++) {
            folders++;
        }
    }
    run->purge_paths =
        (const char **)calloc((size_t)run->purge_count + folders + SKIP_ONE, sizeof(char *));
    if (!run->purge_paths) {
        return false;
    }
    for (int i = 0; i < run->changed_count; i++) {
        run->purge_paths[i] = run->changed_files[i].rel_path;
    }
    for (int i = 0; i < run->deleted_count; i++) {
        run->purge_paths[run->changed_count + i] = run->deleted[i];
    }
    static const cbm_folder_ops_t ops = {.file = closure_file_path, .folder = closure_purge_folder};
    return cbm_rust_emptied_folders(run, &ops, (const char *const *)run->deleted,
                                    run->deleted_count, run->file_count);
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C code that src/pipeline/purge_folders.rs replaces, for comparison. */
bool cbm_pipeline_test_emptied_folders_c(void *data, const cbm_folder_ops_t *ops,
                                         const char *const *deleted, int deleted_count,
                                         int file_count) {
    for (int i = 0; i < deleted_count; i++) {
        const char *rel = deleted[i];
        for (const char *at = strchr(rel, '/'); at; at = strchr(at + SKIP_ONE, '/')) {
            size_t len = (size_t)(at - rel);
            bool used = false;
            for (int j = 0; j < i && !used; j++) { /* already listed */
                used = strncmp(deleted[j], rel, len) == 0 && deleted[j][len] == '/';
            }
            for (int j = 0; j < file_count && !used; j++) {
                const char *other = ops->file(data, j);
                used = strncmp(other, rel, len) == 0 && other[len] == '/';
            }
            if (!used && !ops->folder(data, rel, len)) {
                return false;
            }
        }
    }
    return true;
}
#endif

static bool closure_snapshot_inbound(void *data) {
    closure_run_t *run = data;
    cbm_clock_gettime(CLOCK_MONOTONIC, &run->snapshot_start);
    run->purge_stored = calloc((size_t)run->purge_count + SKIP_ONE, sizeof(*run->purge_stored));
    if (!run->purge_stored) {
        return false;
    }
    for (int i = 0; i < run->changed_count + run->deleted_count; i++) {
        int defines = cbm_delta_file_defines(run->staging, run->project, run->purge_paths[i],
                                             &run->purge_stored[i]);
        if (defines < 0) {
            return false;
        }
        run->purged_definitions = run->purged_definitions || defines;
    }
    return cbm_delta_snapshot_inbound(run->staging, run->project, run->purge_paths,
                                      run->purge_count, &run->snapshot, &run->snapshot_count) == 0;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
static bool closure_inject_purge_sql_failure(sqlite3 *db) {
    /* FAIL keeps the first deleted row in the clone when the second row aborts. */
    static const char sql[] =
        "CREATE TEMP TABLE closure_purge_test_count (n INTEGER);"
        "INSERT INTO closure_purge_test_count VALUES (0);"
        "CREATE TEMP TRIGGER closure_purge_test_abort BEFORE DELETE ON main.nodes BEGIN "
        "UPDATE closure_purge_test_count SET n = n + 1; "
        "SELECT CASE WHEN (SELECT n FROM closure_purge_test_count) = 2 "
        "THEN RAISE(FAIL, 'closure purge test fault') END; END;";
    return db && sqlite3_exec(db, sql, NULL, NULL, NULL) == SQLITE_OK;
}
#endif

static bool closure_purge_staging(void *data) {
    closure_run_t *run = data;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    sqlite3 *db = NULL;
    int nodes_before = 0;
    if (run->test_fail_purge_sql) {
        db = cbm_store_get_db(run->staging);
        if (!closure_inject_purge_sql_failure(db)) {
            return false;
        }
        nodes_before = cbm_store_count_nodes(run->staging, run->project);
    }
#endif
    if (cbm_delta_purge(run->staging, run->project, run->purge_paths, run->purge_count) != 0) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
        if (db && sqlite3_extended_errcode(db) == SQLITE_CONSTRAINT_TRIGGER) {
            int partial_nodes = cbm_store_count_nodes(run->staging, run->project);
            atomic_store(&g_incr_test_purge_sql_failed,
                         partial_nodes >= 0 && partial_nodes < nodes_before);
        }
#endif
        return false;
    }
    cbm_log_info("delta.snapshot_purge", "captured", itoa_buf(run->snapshot_count), "purged_files",
                 itoa_buf(run->purge_count), "elapsed_ms",
                 itoa_buf((int)elapsed_ms(run->snapshot_start)));
    return true;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
typedef struct {
    char fail;
    char *trace;
    int count;
} closure_purge_trace_t;

static bool closure_record_purge_step(void *data, char step) {
    closure_purge_trace_t *trace = data;
    if (trace->count == 5) {
        trace->trace[0] = '!';
        return false;
    }
    trace->trace[trace->count++] = step;
    return trace->fail != step;
}

static void closure_trace_declarers(void *data) {
    (void)closure_record_purge_step(data, 'D');
}

static bool closure_trace_images(void *data) {
    return closure_record_purge_step(data, 'I');
}

static bool closure_trace_paths(void *data) {
    return closure_record_purge_step(data, 'A');
}

static bool closure_trace_snapshot(void *data) {
    return closure_record_purge_step(data, 'S');
}

static bool closure_trace_purge(void *data) {
    return closure_record_purge_step(data, 'P');
}

bool cbm_pipeline_incremental_test_purge_trace(char fail, char trace[6]) {
    static const closure_purge_ops_t ops = {
        .load_build_declarers = closure_trace_declarers,
        .load_image_components = closure_trace_images,
        .build_purge_paths = closure_trace_paths,
        .snapshot_inbound = closure_trace_snapshot,
        .purge = closure_trace_purge,
    };
    memset(trace, 0, 6);
    closure_purge_trace_t run = {.fail = fail, .trace = trace};
    return mori_closure_prepare_purge(&run, &ops);
}
#endif

static bool closure_execute_snapshot_and_purge(closure_run_t *run) {
    static const closure_purge_ops_t ops = {
        .load_build_declarers = closure_load_build_declarers,
        .load_image_components = closure_load_image_components,
        .build_purge_paths = closure_build_purge_paths,
        .snapshot_inbound = closure_snapshot_inbound,
        .purge = closure_purge_staging,
    };
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_stage_step(run, 'S');
    run->test_fail_purge_sql = atomic_exchange(&g_incr_test_fail_purge_sql, false);
#endif
    return mori_closure_prepare_purge(run, &ops);
}

typedef struct {
    closure_run_t *run;
    struct timespec started;
    closure_stored_defs_t *stored;
    int count;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    incr_test_rehydrate_t test_workers;
    int failed_worker;
#endif
} closure_rehydrate_run_t;

typedef struct {
    bool (*create_graph)(closure_rehydrate_run_t *);
    bool (*preseed)(closure_rehydrate_run_t *);
    bool (*load_envjoin)(closure_rehydrate_run_t *);
    bool (*seed_registry)(closure_rehydrate_run_t *);
    bool (*decode)(closure_rehydrate_run_t *, closure_decoded_rows_t *);
    void (*reject_decode)(closure_rehydrate_run_t *, int row);
    bool (*assemble)(closure_rehydrate_run_t *, int64_t total);
} closure_rehydrate_ops_t;

extern bool mori_closure_rehydrate(closure_rehydrate_run_t *run,
                                   const closure_rehydrate_ops_t *ops);
extern bool mori_closure_rows_readable(closure_rehydrate_run_t *run,
                                       const closure_rehydrate_ops_t *ops);

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
static void closure_observe_rehydrate_step(closure_run_t *run, char step, int result) {
    if (run->test_rehydrate_schedule.observe) {
        run->test_rehydrate_schedule.observe(run->test_rehydrate_schedule.userdata, step, result);
    }
}

static bool closure_rehydrate_shadow_table(closure_run_t *run, char fault, const char *sql) {
    if (run->test_rehydrate_schedule.fault != fault) {
        return true;
    }
    sqlite3 *db = cbm_store_get_db(run->staging);
    return db && sqlite3_exec(db, sql, NULL, NULL, NULL) == SQLITE_OK;
}
#endif

static bool closure_rehydrate_create_graph(closure_rehydrate_run_t *rehydrate) {
    closure_run_t *run = rehydrate->run;
    cbm_clock_gettime(CLOCK_MONOTONIC, &rehydrate->started);
    run->gbuf = cbm_gbuf_new(run->project, cbm_pipeline_repo_path(run->pipeline));
    return run->gbuf != NULL;
}

static bool closure_rehydrate_preseed(closure_rehydrate_run_t *rehydrate) {
    closure_run_t *run = rehydrate->run;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (!closure_rehydrate_shadow_table(run, 'P', "CREATE TEMP VIEW nodes AS SELECT 0 AS unused")) {
        return false;
    }
#endif
    run->max_db_id = cbm_delta_preseed(run->staging, run->project, run->gbuf);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rehydrate_step(run, 'P', run->max_db_id < 0 ? -1 : 0);
#endif
    return run->max_db_id >= 0;
}

static bool closure_rehydrate_load_envjoin(closure_rehydrate_run_t *rehydrate) {
    closure_run_t *run = rehydrate->run;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (!closure_rehydrate_shadow_table(run, 'E', "CREATE TEMP VIEW edges AS SELECT 0 AS unused")) {
        return false;
    }
#endif
    int rc = cbm_delta_envjoin_base(run->staging, run->project, &run->envjoin_base);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rehydrate_step(run, 'E', rc);
#endif
    return rc == 0;
}

static bool closure_rehydrate_seed_registry(closure_rehydrate_run_t *rehydrate) {
    closure_run_t *run = rehydrate->run;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (run->test_rehydrate_schedule.fault != 'R')
#endif
    {
        run->registry = cbm_registry_new();
    }
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rehydrate_step(run, 'R', run->registry ? 0 : -1);
#endif
    if (!run->registry) {
        return false;
    }
    if (!registry_seed_from_gbuf(run->registry, run->gbuf, run->staging, run->project, run->files,
                                 run->file_count)) {
        return false;
    }
    cbm_log_info("delta.preseed_done", "registry", itoa_buf(cbm_registry_size(run->registry)),
                 "elapsed_ms", itoa_buf((int)elapsed_ms(rehydrate->started)));
    return true;
}

static bool closure_rehydrate_decode(closure_rehydrate_run_t *rehydrate,
                                     closure_decoded_rows_t *decoded) {
    closure_run_t *run = rehydrate->run;
    /* Stale-surface set + rehydrated base defs, exactly as the plan computed
     * them. The stale set owns copies of keys from the purge list. */
    run->stale_surface_set = cbm_ht_create((size_t)(run->purge_count) * PAIR_LEN + CBM_SZ_64);
    if (!run->stale_surface_set) {
        return false;
    }
    for (int i = 0; i < run->purge_count; i++) {
        char *key = strdup(run->purge_paths[i]);
        if (!key) {
            return false;
        }
        cbm_ht_set(run->stale_surface_set, key, key);
    }
    cbm_arena_init(&run->cr.arena);
    run->cr_arena_live = true;
    cbm_clock_gettime(CLOCK_MONOTONIC, &rehydrate->started);
    int workers = cbm_pipeline_worker_count(run->pipeline);
    if (workers > run->plan->stored_count) {
        workers = run->plan->stored_count;
    }
    if (workers < 1) {
        workers = 1;
    }
    run->cr.rehydrate_arenas = (CBMArena *)calloc((size_t)workers, sizeof(CBMArena));
    if (!run->cr.rehydrate_arenas) {
        return false;
    }
    run->cr.rehydrate_arena_count = workers;
    for (int w = 0; w < workers; w++) {
        cbm_arena_init(&run->cr.rehydrate_arenas[w]);
    }
    closure_decode_t decode = {.arenas = run->cr.rehydrate_arenas};
    int refuse = -1;
    int unstarted = -1;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    decode.corrupt_row = run->test_rehydrate_schedule.fault == 'D' ? 1 : -1;
    rehydrate->test_workers = incr_test_take_rehydrate();
    refuse = rehydrate->test_workers.fail_worker;
#endif
    rehydrate->stored = cbm_rust_stored_defs_read(
        run->plan->stored_rows, run->plan->stored_count, (const char *const *)run->purge_paths,
        run->purge_count, workers, cbm_thread_default_stack_size(), refuse, closure_decode_row,
        &decode, decoded, &unstarted);
    rehydrate->count = decoded->count;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    rehydrate->failed_worker = unstarted;
    closure_observe_rehydrate_step(run, 'D', decoded->count);
#endif
    return true;
}

static void closure_rehydrate_reject_decode(closure_rehydrate_run_t *rehydrate, int row) {
    cbm_log_error("delta.rehydrate_failed", "path",
                  cbm_rust_stored_defs_path(rehydrate->stored, row));
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rehydrate_step(rehydrate->run, 'X', row);
#endif
}

static bool closure_rehydrate_assemble(closure_rehydrate_run_t *rehydrate, int64_t total) {
    closure_run_t *run = rehydrate->run;
    run->cr.base_defs = cbm_arena_alloc(&run->cr.arena, (size_t)total * sizeof(*run->cr.base_defs));
    run->cr.base_files = cbm_arena_alloc(&run->cr.arena, ((size_t)rehydrate->count + 1) *
                                                             sizeof(*run->cr.base_files));
    if (!run->cr.base_defs || !run->cr.base_files) {
        return false;
    }
    run->cr.files = run->files;
    run->cr.file_count = run->file_count;
    run->cr.rust_modules = mori_rust_modules_new();
    run->cr.base_file_count =
        cbm_rust_stored_defs_place(rehydrate->stored, run->cr.base_defs, sizeof(*run->cr.base_defs),
                                   run->cr.base_files, run->cr.rust_modules);
    run->cr.base_def_count = (int)total;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rehydrate_step(run, 'A', run->cr.base_def_count);
#endif
    return true;
}

/* `read_only` checks the stored rows and loads nothing else. */
static bool closure_read_rows(closure_run_t *run, bool read_only) {
    static const closure_rehydrate_ops_t ops = {
        .create_graph = closure_rehydrate_create_graph,
        .preseed = closure_rehydrate_preseed,
        .load_envjoin = closure_rehydrate_load_envjoin,
        .seed_registry = closure_rehydrate_seed_registry,
        .decode = closure_rehydrate_decode,
        .reject_decode = closure_rehydrate_reject_decode,
        .assemble = closure_rehydrate_assemble,
    };
    closure_rehydrate_run_t rehydrate = {.run = run};
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (atomic_exchange(&g_incr_test_rehydrate_schedule_pending, false)) {
        run->test_rehydrate_schedule = g_incr_test_rehydrate_schedule;
    }
#endif
    bool ok = read_only ? mori_closure_rows_readable(&rehydrate, &ops)
                        : mori_closure_rehydrate(&rehydrate, &ops);
    cbm_rust_stored_defs_free(rehydrate.stored);
    if (!ok) {
        return false;
    }
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (rehydrate.test_workers.observe) {
        rehydrate.test_workers.observe(rehydrate.test_workers.userdata, rehydrate.failed_worker,
                                       run->cr.base_defs, run->cr.base_def_count);
    }
#endif
    cbm_log_info("delta.rehydrate", "defs", itoa_buf(run->cr.base_def_count), "elapsed_ms",
                 itoa_buf((int)elapsed_ms(rehydrate.started)));
    return true;
}

static bool closure_execute_rehydrate(closure_run_t *run) {
    return closure_read_rows(run, false);
}

typedef struct {
    closure_run_t *run;
    cbm_pipeline_ctx_t *ctx;
} closure_rebuild_run_t;

typedef struct {
    int (*files)(closure_rebuild_run_t *);
    int (*k8s)(closure_rebuild_run_t *);
    int (*cancel)(closure_rebuild_run_t *);
    int (*postpasses)(closure_rebuild_run_t *);
} closure_rebuild_ops_t;

extern int mori_closure_rebuild(closure_rebuild_run_t *run, const closure_rebuild_ops_t *ops);

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
static void closure_observe_rebuild_step(closure_run_t *run, char step, int result) {
    if (run->test_rebuild.observe) {
        run->test_rebuild.observe(run->test_rebuild.userdata, step, result);
    }
}
#endif

static int closure_rebuild_files(closure_rebuild_run_t *rebuild) {
    closure_run_t *run = rebuild->run;
    int rc =
        execute_incremental_files(rebuild->ctx, run->changed_files, run->changed_count, &run->cr);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rebuild_step(run, 'E', rc);
#endif
    return rc;
}

static int closure_rebuild_k8s(closure_rebuild_run_t *rebuild) {
    closure_run_t *run = rebuild->run;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (run->test_rebuild.fault == 'K') {
        cbm_pipeline_k8s_test_fail_prep_once();
    }
#endif
    int rc = cbm_pipeline_pass_k8s(rebuild->ctx, run->changed_files, run->changed_count);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rebuild_step(run, 'K', rc);
#endif
    return rc;
}

static int closure_rebuild_cancel(closure_rebuild_run_t *rebuild) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_run_t *run = rebuild->run;
    if (run->test_rebuild.fault == 'C') {
        cbm_pipeline_cancel(run->pipeline);
    }
#endif
    int rc = cbm_pipeline_check_cancel(rebuild->ctx);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rebuild_step(run, 'C', rc);
#endif
    return rc;
}

static int closure_rebuild_postpasses(closure_rebuild_run_t *rebuild) {
    closure_run_t *run = rebuild->run;
    int rc = execute_incremental_postpasses(rebuild->ctx, run->changed_files, run->changed_count,
                                            run->project, false);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rebuild_step(run, 'P', rc);
#endif
    return rc;
}

/* The namespace that each discovered file declared in the stored generation, in
 * the order of run->files. Lives in run->decl_arena; NULL on an error. */
static const char **closure_stored_packages(closure_run_t *run) {
    const char **names =
        cbm_arena_alloc(&run->decl_arena, ((size_t)run->file_count + SKIP_ONE) * sizeof(*names));
    CBMHashTable *rows = cbm_ht_create((size_t)run->plan->stored_count + SKIP_ONE);
    if (!names || !rows) {
        cbm_ht_free(rows);
        return NULL;
    }
    for (int i = 0; i < run->plan->stored_count; i++) {
        cbm_ht_set(rows, run->plan->stored_rows[i].rel_path, &run->plan->stored_rows[i]);
    }
    for (int i = 0; i < run->file_count; i++) {
        const cbm_lsp_surface_row_t *row = cbm_ht_get(rows, run->files[i].rel_path);
        names[i] = row ? cbm_lsp_surface_package(&run->decl_arena, row->defs_json) : NULL;
    }
    cbm_ht_free(rows);
    return names;
}

static int closure_execute_rebuild(closure_run_t *run) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rehydrate_step(run, 'B', 0);
    if (atomic_exchange(&g_incr_test_rebuild_pending, false)) {
        run->test_rebuild = g_incr_test_rebuild;
    }
#endif
    char **excluded_dirs = NULL;
    int excluded_count = 0;
    cbm_pipeline_get_excluded(run->pipeline, &excluded_dirs, &excluded_count);
    run->path_aliases = cbm_load_path_aliases_excluded(cbm_pipeline_repo_path(run->pipeline),
                                                       excluded_dirs, excluded_count);
    /* Doc-link scopes of every file this repair does not re-extract. */
    if (cbm_doclinks_scopes_from_surfaces(run->plan->stored_rows, run->plan->stored_count,
                                          run->stale_surface_set, &run->doc_base,
                                          &run->doc_base_count) != 0) {
        cbm_log_error("delta.err", "phase", "doc_link_scopes");
        return CBM_PIPELINE_FORCE_FULL_REINDEX;
    }
    const char **packages = closure_stored_packages(run);
    if (!packages) {
        return CBM_PIPELINE_FORCE_FULL_REINDEX;
    }
    cbm_pipeline_ctx_t ctx = {
        .project_name = run->project,
        .package_files = run->files,
        .package_names = packages,
        .package_count = run->file_count,
        .repo_path = cbm_pipeline_repo_path(run->pipeline),
        .gbuf = run->gbuf,
        .registry = run->registry,
        .cancelled = cbm_pipeline_cancelled_ptr(run->pipeline),
        .test_declarations = cbm_pipeline_test_declarations(run->pipeline),
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
        .test_fault_mask = cbm_pipeline_test_fault_mask(run->pipeline),
#endif
        .pipeline = run->pipeline,
        .mode = cbm_pipeline_get_mode(run->pipeline),
        .path_aliases = run->path_aliases,
        .excluded_dirs = excluded_dirs,
        .excluded_count = excluded_count,
        .doc_link_base = run->doc_base,
        .doc_link_base_count = run->doc_base_count,
        .build_decl_files = run->decl_files,
        .build_decl_count = run->decl_count,
        .stem_marks = &run->stem_marks,
        .envjoin_base = &run->envjoin_base,
    };
    cbm_pipeline_add_file_structure(run->pipeline, run->gbuf, NULL, &run->stem_marks,
                                    run->changed_files, run->changed_count);

    cbm_clock_gettime(CLOCK_MONOTONIC, &run->repair_start);
    static const closure_rebuild_ops_t ops = {
        .files = closure_rebuild_files,
        .k8s = closure_rebuild_k8s,
        .cancel = closure_rebuild_cancel,
        .postpasses = closure_rebuild_postpasses,
    };
    closure_rebuild_run_t rebuild = {.run = run, .ctx = &ctx};
    int phase_rc = mori_closure_rebuild(&rebuild, &ops);
    if (ctx.return_type_table) {
        for (int i = 0; i < ctx.return_type_table->count; i++) {
            free((void *)ctx.return_type_table->entries[i].return_type);
        }
        free((void *)ctx.return_type_table);
    }
    if (ctx.macro_table) {
        free((void *)ctx.macro_table);
    }
    cbm_pkgmap_free(cbm_pipeline_get_pkgmap());
    cbm_pipeline_set_pkgmap(NULL);
    cbm_pipeline_namespace_map_free(cbm_pipeline_get_nsmap());
    cbm_pipeline_set_nsmap(NULL);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_rebuild_step(run, 'T', phase_rc);
#endif
    if (phase_rc != 0) {
        cbm_log_error("delta.err", "phase", "extract_resolve", "rc", itoa_buf(phase_rc));
    }
    return phase_rc;
}

typedef struct {
    int (*image_guard)(void *);
    int (*doc_merge)(void *);
    int (*clear_build_edges)(void *);
    int (*clear_env_edges)(void *);
    int (*patch_graph)(void *);
    int (*prune_process)(void *);
    int (*prune_image)(void *);
    int (*prune_route)(void *);
    int (*refresh_git)(void *);
    int (*relatedness)(void *);
    int (*complexity)(void *);
    int (*importance)(void *);
} closure_patch_ops_t;

extern bool mori_closure_patch(void *run, const closure_patch_ops_t *ops);

static inline int closure_patch_result(closure_run_t *run, char step, int result) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (run->test_patch.observe) {
        run->test_patch.observe(run->test_patch.userdata, step, result, run->staging);
    }
#else
    (void)run;
    (void)step;
#endif
    return result;
}

static int closure_patch_image_guard(void *data) {
    closure_run_t *run = data;
    /* A changed component split would leave references outside the repair
     * pointing to the old Images. A full rebuild can re-point them. */
    if (!incr_image_components_equal(run->gbuf, run->hub_images, run->hub_count,
                                     &run->decl_arena)) {
        cbm_log_info("delta.fallback", "reason", "image_components_changed");
        cbm_pipeline_note_route(run->pipeline, "full", "image_components_changed");
        return closure_patch_result(run, 'I', CBM_NOT_FOUND);
    }
    cbm_log_info("delta.repair", "files", itoa_buf(run->changed_count), "elapsed_ms",
                 itoa_buf((int)elapsed_ms(run->repair_start)));
    return closure_patch_result(run, 'I', 0);
}

static int closure_patch_doc_rows(void *data) {
    closure_run_t *run = data;
    bool doc_ran = false;
    cbm_pipeline_take_doc_link_rows(run->pipeline, &run->doc_fresh, &run->doc_fresh_count,
                                    &run->doc_failed, &doc_ran);
    run->doc_failed = run->doc_failed || !doc_ran;
    int rc = cbm_doclinks_merge_rows(run->plan->doc_rows, run->plan->doc_row_count,
                                     run->stale_surface_set, run->doc_fresh, run->doc_fresh_count,
                                     &run->doc_rows, &run->doc_row_count);
    if (rc != 0) {
        cbm_log_error("delta.err", "phase", "doc_link_rows");
    }
    return closure_patch_result(run, 'D', rc);
}

/* Recomputed build and environment edges replace their staging sets wholesale. */
static int closure_patch_clear_build_edges(void *data) {
    closure_run_t *run = data;
    int rc = cbm_delta_drop_edges_from_label(run->staging, run->project, CBM_BUILD_EDGE_TYPE,
                                             CBM_BUILD_EDGE_SOURCE);
    return closure_patch_result(run, 'B', rc);
}

static int closure_patch_clear_env_edges(void *data) {
    closure_run_t *run = data;
    int rc = cbm_delta_drop_edges_from_label(run->staging, run->project, CBM_ENVJOIN_EDGE_TYPE,
                                             CBM_ENVJOIN_EDGE_SOURCE);
    return closure_patch_result(run, 'E', rc);
}

static int closure_patch_graph(void *data) {
    closure_run_t *run = data;
    struct timespec started;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_patch_result(run, 'a', 0);
#endif
    cbm_clock_gettime(CLOCK_MONOTONIC, &started);
    int rc = cbm_delta_patch(run->staging, run->project, run->gbuf, run->max_db_id, run->snapshot,
                             run->snapshot_count);
    if (rc == 0) {
        cbm_log_info("delta.patch_done", "elapsed_ms", itoa_buf((int)elapsed_ms(started)));
    }
    return closure_patch_result(run, 'A', rc);
}

/* Only the patched staging graph can tell whether these nodes lost their
 * last reference. The proxy buffer has no edges. */
static int closure_patch_prune_process(void *data) {
    closure_run_t *run = data;
    int rc = cbm_delta_drop_unreferenced(run->staging, run->project, "Process", SH_PROCESS_EDGES);
    return closure_patch_result(run, 'P', rc);
}

static int closure_patch_prune_image(void *data) {
    closure_run_t *run = data;
    int rc = cbm_delta_drop_unreferenced(run->staging, run->project, "Image", DK_IMAGE_EDGES);
    return closure_patch_result(run, 'M', rc);
}

static int closure_patch_prune_route(void *data) {
    closure_run_t *run = data;
    static const char *const LABELS[] = {"Route", "Decorator", "EnvVar", "Channel"};
    int rc = 0;
    for (size_t i = 0; rc >= 0 && i < sizeof(LABELS) / sizeof(LABELS[0]); i++) {
        rc = cbm_delta_drop_edgeless(run->staging, run->project, LABELS[i]);
    }
    return closure_patch_result(run, 'R', rc);
}

/* The purge dropped the history of every re-read file, and a commit moves the
 * history of files it did not touch, so the whole layer is recomputed. */
static int closure_patch_git(void *data) {
    closure_run_t *run = data;
    int rc = cbm_pipeline_refresh_git(run->pipeline, run->staging);
    if (rc != 0) {
        cbm_log_error("delta.err", "phase", "git_refresh");
    }
    return closure_patch_result(run, 'G', rc);
}

typedef struct {
    closure_run_t *run;
    cbm_pipeline_ctx_t ctx;
    struct timespec started;
} closure_related_t;

static int closure_related_defines(void *data, int file) {
    closure_run_t *run = ((closure_related_t *)data)->run;
    bool stored = false;
    return cbm_delta_file_defines(run->staging, run->project, run->purge_paths[file], &stored);
}

static int closure_related_load(closure_related_t *related) {
    closure_run_t *run = related->run;
    int rc = related->ctx.gbuf
                 ? cbm_delta_load_related(run->staging, run->project, related->ctx.gbuf)
                 : CBM_NOT_FOUND;
    cbm_log_info("pass.timing", "pass", "delta_related_load", "elapsed_ms",
                 itoa_buf((int)elapsed_ms(related->started)));
    return rc;
}

static int closure_related_routes(closure_related_t *related) {
    cbm_gbuf_t *gbuf = related->ctx.gbuf;
    int64_t first_new_id = cbm_gbuf_next_id(gbuf);
    cbm_pipeline_create_route_nodes(gbuf);
    return cbm_delta_write_routes(related->run->staging, related->run->project, gbuf, first_new_id);
}

static int closure_related_write(closure_related_t *related) {
    struct timespec writing;
    cbm_clock_gettime(CLOCK_MONOTONIC, &writing);
    int rc =
        cbm_delta_write_related(related->run->staging, related->run->project, related->ctx.gbuf);
    cbm_log_info("pass.timing", "pass", "delta_related_write", "elapsed_ms",
                 itoa_buf((int)elapsed_ms(writing)));
    return rc;
}

static int closure_related_documents(closure_related_t *related) {
    closure_run_t *run = related->run;
    const cbm_semantic_docs_t docs = {
        .paths = run->purge_paths,
        .stored = run->purge_stored,
        .changed_count = run->changed_count,
        .path_count = run->changed_count + run->deleted_count,
    };
    run->doc_candidates_merged = cbm_pipeline_pass_semantic_docs(&related->ctx, &docs);
    if (!run->doc_candidates_merged) {
        return 0;
    }
    int count = 0;
    const cbm_doc_candidate_t *rows = cbm_pipeline_doc_candidates(run->pipeline, &count);
    return cbm_delta_merge_doc_candidates(run->staging, run->project, run->purge_paths,
                                          run->changed_count, rows, count);
}

static int closure_related_step(void *data, cbm_related_step_t step) {
    closure_related_t *related = data;
    switch (step) {
    case CBM_RELATED_LOAD:
        return closure_related_load(related);
    case CBM_RELATED_ROUTES:
        return closure_related_routes(related);
    case CBM_RELATED_DECORATOR_TAGS:
        (void)mori_pipeline_pass_decorator_tags(related->ctx.gbuf, related->run->project);
        return 0;
    case CBM_RELATED_SIMILARITY:
        return cbm_pipeline_pass_similarity(&related->ctx);
    case CBM_RELATED_SEMANTIC_EDGES:
        return cbm_pipeline_pass_semantic_edges(&related->ctx);
    case CBM_RELATED_OVERRIDES:
        (void)cbm_pipeline_override_explicit(&related->ctx);
        return 0;
    case CBM_RELATED_WRITE:
        return closure_related_write(related);
    case CBM_RELATED_DOCUMENTS:
        return closure_related_documents(related);
    }
    return CBM_NOT_FOUND;
}

static int closure_patch_relatedness(void *data) {
    closure_run_t *run = data;
    static const cbm_related_ops_t ops = {
        .defines = closure_related_defines,
        .step = closure_related_step,
    };
    closure_related_t related = {
        .run = run,
        .ctx =
            {
                .project_name = run->project,
                .repo_path = cbm_pipeline_repo_path(run->pipeline),
                .gbuf = cbm_gbuf_new(run->project, cbm_pipeline_repo_path(run->pipeline)),
                .cancelled = cbm_pipeline_cancelled_ptr(run->pipeline),
                .pipeline = run->pipeline,
                .mode = cbm_pipeline_get_mode(run->pipeline),
            },
    };
    cbm_clock_gettime(CLOCK_MONOTONIC, &related.started);
    bool whole = false;
    int rc = cbm_rust_related_steps(&related, &ops, run->purged_definitions, run->changed_count,
                                    related.ctx.mode == CBM_MODE_FAST, &whole);
    cbm_gbuf_free(related.ctx.gbuf);
    if (rc != 0) {
        cbm_log_error("delta.err", "phase", "relatedness");
    } else {
        cbm_log_info("pass.timing", "pass", "delta_relatedness", "scope",
                     whole ? "all" : "documents", "elapsed_ms",
                     itoa_buf((int)elapsed_ms(related.started)));
    }
    return closure_patch_result(run, 'V', rc);
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
/* The C decision that src/pipeline/relatedness.rs replaces, for comparison. */
int cbm_pipeline_test_related_steps_c(void *data, const cbm_related_ops_t *ops, int purged,
                                      int changed, bool fast, bool *whole) {
    int defines = purged;
    for (int i = 0; i < changed && defines == 0; i++) {
        defines = ops->defines(data, i);
    }
    *whole = defines != 0;
    int rc = defines >= 0 ? ops->step(data, CBM_RELATED_LOAD) : CBM_NOT_FOUND;
    if (rc == 0) {
        rc = ops->step(data, CBM_RELATED_ROUTES);
    }
    if (rc == 0 && defines) {
        (void)ops->step(data, CBM_RELATED_DECORATOR_TAGS);
        if (!fast) {
            rc = ops->step(data, CBM_RELATED_SIMILARITY);
        }
        if (rc == 0) {
            rc = ops->step(data, CBM_RELATED_SEMANTIC_EDGES);
        }
        if (rc == 0) {
            (void)ops->step(data, CBM_RELATED_OVERRIDES);
            rc = ops->step(data, CBM_RELATED_WRITE);
        }
    } else if (rc == 0) {
        rc = ops->step(data, CBM_RELATED_DOCUMENTS);
    }
    return rc;
}
#endif

/* After patching and restoring inbound edges, scoring sees the complete graph. */
static int closure_patch_complexity(void *data) {
    closure_run_t *run = data;
    struct timespec started;
    cbm_clock_gettime(CLOCK_MONOTONIC, &started);
    int rc = cbm_pipeline_complexity_recompute_store(run->staging, run->project);
    if (rc != 0) {
        cbm_log_error("delta.err", "phase", "complexity_recompute");
    } else {
        cbm_log_info("pass.timing", "pass", "delta_complexity_store", "elapsed_ms",
                     itoa_buf((int)elapsed_ms(started)));
    }
    return closure_patch_result(run, 'C', rc);
}

static int closure_patch_importance(void *data) {
    closure_run_t *run = data;
    struct timespec started;
    cbm_clock_gettime(CLOCK_MONOTONIC, &started);
    int rc = cbm_pipeline_importance_recompute_store(run->staging, run->project);
    if (rc != 0) {
        cbm_log_error("delta.err", "phase", "importance_recompute");
    } else {
        cbm_log_info("pass.timing", "pass", "delta_importance_store", "elapsed_ms",
                     itoa_buf((int)elapsed_ms(started)));
    }
    return closure_patch_result(run, 'S', rc);
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
typedef struct {
    char fault;
    int status;
    char *trace;
    int count;
} closure_patch_trace_t;

static int closure_patch_record(void *data, char step) {
    closure_patch_trace_t *trace = data;
    if (trace->count == 12) {
        trace->trace[0] = '!';
        return CBM_NOT_FOUND;
    }
    trace->trace[trace->count++] = step;
    return trace->fault == step ? trace->status : 0;
}

#define TRACE_PATCH(name, phase)                  \
    static int trace_patch_##name(void *data) {   \
        return closure_patch_record(data, phase); \
    }

TRACE_PATCH(image_guard, 'I')
TRACE_PATCH(doc_merge, 'D')
TRACE_PATCH(clear_build_edges, 'B')
TRACE_PATCH(clear_env_edges, 'E')
TRACE_PATCH(patch_graph, 'A')
TRACE_PATCH(prune_process, 'P')
TRACE_PATCH(prune_image, 'M')
TRACE_PATCH(prune_route, 'R')
TRACE_PATCH(refresh_git, 'G')
TRACE_PATCH(relatedness, 'V')
TRACE_PATCH(complexity, 'C')
TRACE_PATCH(importance, 'S')
#undef TRACE_PATCH

bool cbm_pipeline_incremental_test_patch_trace(char fault, int status, char trace[13]) {
    static const closure_patch_ops_t ops = {
        .image_guard = trace_patch_image_guard,
        .doc_merge = trace_patch_doc_merge,
        .clear_build_edges = trace_patch_clear_build_edges,
        .clear_env_edges = trace_patch_clear_env_edges,
        .patch_graph = trace_patch_patch_graph,
        .prune_process = trace_patch_prune_process,
        .prune_image = trace_patch_prune_image,
        .prune_route = trace_patch_prune_route,
        .refresh_git = trace_patch_refresh_git,
        .relatedness = trace_patch_relatedness,
        .complexity = trace_patch_complexity,
        .importance = trace_patch_importance,
    };
    memset(trace, 0, 13);
    closure_patch_trace_t run = {.fault = fault, .status = status, .trace = trace};
    return mori_closure_patch(&run, &ops);
}
#endif

static bool closure_execute_patch(closure_run_t *run) {
    static const closure_patch_ops_t ops = {
        .image_guard = closure_patch_image_guard,
        .doc_merge = closure_patch_doc_rows,
        .clear_build_edges = closure_patch_clear_build_edges,
        .clear_env_edges = closure_patch_clear_env_edges,
        .patch_graph = closure_patch_graph,
        .prune_process = closure_patch_prune_process,
        .prune_image = closure_patch_prune_image,
        .prune_route = closure_patch_prune_route,
        .refresh_git = closure_patch_git,
        .relatedness = closure_patch_relatedness,
        .complexity = closure_patch_complexity,
        .importance = closure_patch_importance,
    };
    return mori_closure_patch(run, &ops);
}

/* No file changed, so the clone keeps its graph and every stored row. Only the
 * document candidates go if this run does not want them. */
static bool closure_execute_refresh_git(closure_run_t *run) {
    if (!closure_read_rows(run, true)) {
        return false;
    }
    run->doc_rows = run->plan->doc_rows;
    run->doc_row_count = run->plan->doc_row_count;
    run->plan->doc_rows = NULL;
    run->plan->doc_row_count = 0;
    run->doc_candidates_merged = cbm_pipeline_doc_candidates_enabled(run->pipeline);
    cbm_pipeline_note_git_only(run->pipeline);
    return closure_patch_git(run) == 0;
}

extern void mori_closure_coverage_build(const cbm_closure_coverage_input_t *input,
                                        cbm_coverage_row_t *rows, size_t capacity,
                                        bool rows_available, cbm_closure_coverage_result_t *result);

static void closure_coverage_build_rust(const cbm_closure_coverage_input_t *input,
                                        cbm_coverage_row_t *rows, size_t capacity,
                                        bool rows_available,
                                        cbm_closure_coverage_result_t *result) {
    mori_closure_coverage_build(input, rows, capacity, rows_available, result);
    CBM_MSAN_WRITTEN(result, sizeof(*result));
    if (rows && result->count > 0 && (size_t)result->count <= capacity) {
        CBM_MSAN_WRITTEN(rows, (size_t)result->count * sizeof(*rows));
    }
}

static bool closure_coverage_capacity(const cbm_closure_coverage_input_t *input, size_t *capacity) {
    const int counts[] = {
        input->old_count,      input->error_count,   input->unresolved_count,
        input->excluded_count, input->ignored_count,
    };
    size_t total = 0;
    for (size_t i = 0; i < sizeof(counts) / sizeof(counts[0]); i++) {
        if (counts[i] < 0 || (size_t)counts[i] > (size_t)INT_MAX - total) {
            return false;
        }
        total += (size_t)counts[i];
    }
    if (total > (size_t)PTRDIFF_MAX / sizeof(cbm_coverage_row_t)) {
        return false;
    }
    *capacity = total;
    return true;
}

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
void cbm_pipeline_test_closure_coverage(const cbm_closure_coverage_input_t *input,
                                        cbm_coverage_row_t *rows, bool rows_available,
                                        cbm_closure_coverage_result_t *result) {
    size_t capacity = 0;
    bool valid = closure_coverage_capacity(input, &capacity);
    closure_coverage_build_rust(input, rows, capacity, valid && rows_available, result);
}
#endif

static int closure_execute_publish(closure_run_t *run) {
    cbm_closure_coverage_input_t coverage = {
        .stale = run->stale_surface_set,
        .old_rows = run->old_cov,
        .old_count = run->old_cov_count,
        .retained_complete = run->retained_unresolved_complete,
    };
    cbm_pipeline_get_file_errors(run->pipeline, &coverage.errors, &coverage.error_count);
    cbm_pipeline_get_excluded(run->pipeline, &coverage.excluded, &coverage.excluded_count);
    cbm_pipeline_get_ignored(run->pipeline, &coverage.ignored, &coverage.ignored_count,
                             &coverage.ignored_total);
    cbm_pipeline_get_unresolved_calls(run->pipeline, &coverage.unresolved,
                                      &coverage.unresolved_count, &coverage.current_complete);
    size_t capacity = 0;
    bool valid = closure_coverage_capacity(&coverage, &capacity);
    if (valid && capacity > 0) {
        run->cov = malloc(capacity * sizeof(*run->cov));
    }
    bool available = valid && (capacity == 0 || run->cov != NULL);
    cbm_closure_coverage_result_t payload;
    closure_coverage_build_rust(&coverage, run->cov, capacity, available, &payload);

    int candidate_count = 0;
    const cbm_doc_candidate_t *candidates =
        cbm_pipeline_doc_candidates(run->pipeline, &candidate_count);
    cbm_pipeline_generation_t generation = {
        .gbuf = NULL,
        .final_db_path = run->db_path,
        .project = run->project,
        .cancelled = cbm_pipeline_cancelled_ptr(run->pipeline),
        .coverage = run->cov,
        .coverage_count = payload.count,
        .coverage_meta =
            {
                .index_mode = incr_mode_name(cbm_pipeline_get_mode(run->pipeline)),
                .recording_status = payload.recording_status,
                .ignored_files_stored = coverage.ignored_count,
                .ignored_files_total = coverage.ignored_total,
                .coverage_version = CBM_SEMANTIC_INDEX_VERSION,
                .hash_records_complete = true,
                .unresolved_calls_complete = payload.unresolved_complete,
                .indexed_checkout_sha = cbm_pipeline_indexed_checkout_sha(run->pipeline),
            },
        .surface_rows = NULL,
        .surface_row_count = 0,
        .surfaces_in_place = true,
        .doc_link_rows = run->doc_rows,
        .doc_link_row_count = run->doc_row_count,
        .doc_links_failed = run->doc_failed,
        .doc_candidates = candidates,
        .doc_candidate_count = candidate_count,
        .doc_candidates_in_place = run->doc_candidates_merged,
    };
    const closure_publish_t publish = {
        .root = cbm_pipeline_repo_path(run->pipeline),
        .purge_paths = run->purge_paths,
        .purge_count = run->purge_count,
        .fresh_rows = run->cr.fresh_rows,
        .fresh_count = run->cr.fresh_count,
        .generation = &generation,
        .kept = run->mode_skipped,
        .kept_count = run->mode_skipped_count,
        .pipeline = run->pipeline,
    };
    cbm_log_info("incremental.closure_publish", "implementation", "rust");
    int result = mori_closure_publish(&publish, &closure_publish_ops, run->pipeline, run->project,
                                      run->baseline_manifest, run->baseline_count, &run->staging,
                                      &run->stage);
    if (!run->stage) {
        cbm_log_info("incremental.done_delta", "elapsed_ms",
                     itoa_buf((int)elapsed_ms(run->started)));
    }
    return result;
}

static void closure_execute_finish(closure_run_t *run, int result) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    closure_observe_stage_step(run, 'F');
    closure_observe_rehydrate_step(run, 'F', result);
    closure_observe_rebuild_step(run, 'F', result);
#endif
    if (run->staging) {
        cbm_store_close(run->staging);
    }
    if (run->stage) {
        cbm_pipeline_discard_stage(run->stage);
        free(run->stage);
    }
    if (result == CBM_PIPELINE_FORCE_FULL_REINDEX) {
        cbm_log_warn("delta.fallback", "reason", "delta_failed_full_rebuild");
        const char *reason = NULL;
        if (strcmp(cbm_pipeline_route(run->pipeline, &reason), "full") != 0) {
            cbm_pipeline_note_route(run->pipeline, "full", "repair_failed");
        }
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
        incr_test_set_last_route(CBM_INCREMENTAL_ROUTE_FORCED_FULL);
#endif
    }
    cbm_delta_free_snapshot(run->snapshot, run->snapshot_count);
    cbm_arena_destroy(&run->decl_arena);
    cbm_stem_marks_free(&run->stem_marks);
    cbm_envjoin_base_free(&run->envjoin_base);
    surface_name_set_free(run->stale_surface_set);
    cbm_doclinks_free_scopes(run->doc_base, run->doc_base_count);
    cbm_doclinks_free_rows(run->doc_fresh, run->doc_fresh_count);
    cbm_doclinks_free_rows(run->doc_rows, run->doc_row_count);
    if (run->cr_arena_live) {
        cbm_store_free_lsp_surfaces(run->cr.fresh_rows, run->cr.fresh_count);
        if (run->cr.def_modules) {
            for (int i = 0; i < run->cr.def_module_count; i++) {
                free(run->cr.def_modules[i]);
            }
        }
        free(run->cr.def_modules);
        for (int i = 0; i < run->cr.rehydrate_arena_count; i++) {
            cbm_arena_destroy(&run->cr.rehydrate_arenas[i]);
        }
        free(run->cr.rehydrate_arenas);
        mori_rust_modules_free(run->cr.rust_modules);
        cbm_arena_destroy(&run->cr.arena);
    }
    free(run->cov);
    free(run->purge_paths);
    free(run->purge_stored);
    if (run->registry) {
        cbm_registry_free(run->registry);
    }
    cbm_path_alias_collection_free(run->path_aliases);
    if (run->gbuf) {
        cbm_gbuf_free(run->gbuf);
    }
    closure_plan_free(run->plan);
    free(run->changed_files);
    for (int i = 0; i < run->deleted_count; i++) {
        free(run->deleted[i]);
    }
    free(run->deleted);
    free_mode_skipped(run->mode_skipped, run->mode_skipped_count);
    cbm_store_free_coverage(run->old_cov, run->old_cov_count);
}

static int run_closure_delta(cbm_pipeline_t *p, const char *db_path, const char *project,
                             const cbm_file_hash_t *baseline_manifest, int baseline_count,
                             closure_plan_t *plan, cbm_file_info_t *changed_files, int ci,
                             char **deleted, int deleted_count, cbm_file_hash_t *mode_skipped,
                             int mode_skipped_count, cbm_coverage_row_t *old_cov, int old_cov_count,
                             bool retained_unresolved_complete, cbm_store_t *route_store,
                             const cbm_file_info_t *files, int file_count, struct timespec t0) {
    closure_run_t run = {
        .pipeline = p,
        .db_path = db_path,
        .project = project,
        .baseline_manifest = baseline_manifest,
        .baseline_count = baseline_count,
        .plan = plan,
        .changed_files = changed_files,
        .changed_count = ci,
        .deleted = deleted,
        .deleted_count = deleted_count,
        .mode_skipped = mode_skipped,
        .mode_skipped_count = mode_skipped_count,
        .old_cov = old_cov,
        .old_cov_count = old_cov_count,
        .retained_unresolved_complete = retained_unresolved_complete,
        .route_store = route_store,
        .files = files,
        .file_count = file_count,
        .started = t0,
    };
    static const closure_execute_ops_t ops = {
        .force_full = CBM_PIPELINE_FORCE_FULL_REINDEX,
        .abort_preserve = CBM_PIPELINE_ABORT_PRESERVE_DB,
        .open_stage = closure_execute_open_stage,
        .snapshot_and_purge = closure_execute_snapshot_and_purge,
        .rehydrate = closure_execute_rehydrate,
        .rebuild = closure_execute_rebuild,
        .patch = closure_execute_patch,
        .refresh_git = closure_execute_refresh_git,
        .publish = closure_execute_publish,
        .finish = closure_execute_finish,
    };
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (atomic_exchange(&g_incr_test_patch_pending, false)) {
        run.test_patch = g_incr_test_patch;
    }
#endif
    return mori_closure_execute(&run, &ops, plan->git_only && ci == 0 && deleted_count == 0);
}

/* ── Incremental pipeline entry point ────────────────────────────── */

typedef struct {
    cbm_store_t *store;
    const char *project;
    const cbm_file_hash_t *stored;
    int stored_count;
    const cbm_file_hash_t *baseline;
    int baseline_count;
    cbm_coverage_meta_t coverage;
    cbm_doc_link_reason_count_t *reasons;
    int reason_count;
    cbm_doc_link_row_t *samples;
    int sample_count;
} exact_generation_t;

static int exact_generation_read_coverage(void *opaque, cbm_exact_coverage_t *out) {
    exact_generation_t *run = opaque;
    cbm_coverage_meta_t *meta = &run->coverage;
    int rc = cbm_store_coverage_meta_get(run->store, run->project, meta);
    *out = (cbm_exact_coverage_t){meta->index_mode, meta->coverage_version,
                                  meta->hash_records_complete, meta->unresolved_calls_complete};
    return rc;
}

static int exact_generation_read_docs(void *opaque, cbm_exact_doc_summary_t *out) {
    exact_generation_t *run = opaque;
    bool present = false;
    int rc =
        cbm_store_doc_links_summary(run->store, run->project, &run->reasons, &run->reason_count,
                                    &run->samples, &run->sample_count, 0, &present);
    *out = (cbm_exact_doc_summary_t){run->reasons, run->reason_count, present};
    return rc;
}

static void exact_generation_release_docs(void *opaque) {
    exact_generation_t *run = opaque;
    cbm_store_free_doc_link_reasons(run->reasons, run->reason_count);
    cbm_store_free_doc_links(run->samples, run->sample_count);
}

static bool exact_generation_compare_manifests(void *opaque) {
    exact_generation_t *run = opaque;
    bool exact = cbm_pipeline_semantic_manifests_equal(run->stored, run->stored_count,
                                                       run->baseline, run->baseline_count);
    cbm_log_info("incremental.manifest_compare", "implementation", "rust");
    return exact;
}

static void exact_generation_release_coverage(void *opaque) {
    exact_generation_t *run = opaque;
    cbm_store_coverage_meta_clear(&run->coverage);
}

/* Report both proof flags even when the manifests differ. The staged route
 * uses the flags to decide whether it can repair the stored generation. */
static bool incr_generation_exact(cbm_pipeline_t *p, cbm_store_t *store, const char *project,
                                  const cbm_file_hash_t *stored, int stored_count,
                                  const cbm_file_hash_t *baseline_manifest, int baseline_count,
                                  bool *metadata_current_out, bool *doc_links_current_out) {
    static const cbm_exact_generation_ops_t ops = {
        .store_ok = CBM_STORE_OK,
        .coverage_version = CBM_SEMANTIC_INDEX_VERSION,
        .read_coverage = exact_generation_read_coverage,
        .read_docs = exact_generation_read_docs,
        .release_docs = exact_generation_release_docs,
        .compare_manifests = exact_generation_compare_manifests,
        .release_coverage = exact_generation_release_coverage,
    };
    exact_generation_t run = {
        .store = store,
        .project = project,
        .stored = stored,
        .stored_count = stored_count,
        .baseline = baseline_manifest,
        .baseline_count = baseline_count,
    };
    return mori_incremental_exact_generation(&run, &ops, incr_mode_name(cbm_pipeline_get_mode(p)),
                                             metadata_current_out, doc_links_current_out);
}

bool cbm_pipeline_incremental_generation_exact(cbm_pipeline_t *p, cbm_store_t *store,
                                               const cbm_file_hash_t *baseline_manifest,
                                               int baseline_count) {
    const char *project = cbm_pipeline_project_name(p);
    cbm_file_hash_t *stored = NULL;
    int stored_count = 0;
    if (!store ||
        cbm_store_get_file_hashes(store, project, &stored, &stored_count) != CBM_STORE_OK) {
        return false;
    }
    bool metadata_current = false;
    bool doc_links_current = false;
    bool exact = incr_generation_exact(p, store, project, stored, stored_count, baseline_manifest,
                                       baseline_count, &metadata_current, &doc_links_current);
    cbm_store_free_file_hashes(stored, stored_count);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (exact) {
        incr_test_set_last_route(CBM_INCREMENTAL_ROUTE_NOOP);
    }
#endif
    return exact;
}

typedef struct {
    cbm_pipeline_t *pipeline;
    cbm_store_t *store;
    const char *project;
    cbm_file_info_t *files;
    int file_count;
    const cbm_file_hash_t *stored;
    int stored_count;
    const cbm_file_hash_t *baseline;
    int baseline_count;
    closure_plan_t *closure;
    bool metadata_current;
    bool doc_links_current;
} staged_generation_proof_t;

static bool staged_generation_current(void *data) {
    staged_generation_proof_t *proof = data;
    return incr_generation_exact(proof->pipeline, proof->store, proof->project, proof->stored,
                                 proof->stored_count, proof->baseline, proof->baseline_count,
                                 &proof->metadata_current, &proof->doc_links_current);
}

static cbm_index_plan_result_t staged_generation_plan(void *data) {
    staged_generation_proof_t *proof = data;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (atomic_exchange(&g_incr_test_fatal_plan, false)) {
        proof->closure->fatal_rc = CBM_PIPELINE_ABORT_PRESERVE_DB;
        return CBM_INDEX_PLAN_FATAL;
    }
#endif
    /* SwiftPM target paths are global resolution inputs. Compare them before
     * allowing a source-only closure repair. */
    proof->metadata_current = mori_closure_swift_metadata_current(
        proof->metadata_current, proof->stored, proof->stored_count, proof->baseline,
        proof->baseline_count);
    if (proof->metadata_current &&
        closure_try_plan(proof->pipeline, proof->store, proof->project, proof->files,
                         proof->file_count, proof->stored, proof->stored_count, proof->baseline,
                         proof->baseline_count, proof->closure)) {
        return CBM_INDEX_PLAN_READY;
    }
    return proof->closure->fatal_rc ? CBM_INDEX_PLAN_FATAL : CBM_INDEX_PLAN_DECLINED;
}

static const char *staged_route_name(cbm_index_route_t route) {
    switch (route) {
    case CBM_INDEX_ROUTE_NOOP:
        return "noop";
    case CBM_INDEX_ROUTE_CLOSURE:
        return "closure";
    case CBM_INDEX_ROUTE_FULL_MODE:
    case CBM_INDEX_ROUTE_FULL_DECLINED:
        return "full";
    case CBM_INDEX_ROUTE_FATAL:
        return "fatal";
    }
    return "unknown";
}

typedef struct {
    const char *db_path;
    struct timespec started;
    staged_generation_proof_t proof;
    closure_plan_t plan;
    char **deleted;
    int deleted_count;
    cbm_file_hash_t *mode_skipped;
    int mode_skipped_count;
    bool retained_unresolved_complete;
    cbm_coverage_row_t *old_cov;
    int old_cov_count;
    cbm_file_info_t *changed_files;
} incremental_entry_t;

typedef struct {
    int not_found;
    int abort_preserve;
    int force_full;
    bool (*open_store)(incremental_entry_t *);
    bool (*read_hashes)(incremental_entry_t *);
    void (*release_hashes)(incremental_entry_t *);
    void (*close_store)(incremental_entry_t *);
    cbm_index_exact_fn exact;
    cbm_index_plan_fn plan;
    void (*note_route)(incremental_entry_t *, cbm_index_route_t);
    int (*note_outcome)(incremental_entry_t *, cbm_index_route_t);
    bool (*classify_absent)(incremental_entry_t *);
    bool (*read_coverage)(incremental_entry_t *);
    void (*discard_preparation)(incremental_entry_t *);
    void (*materialize)(incremental_entry_t *);
    int (*execute)(incremental_entry_t *);
} incremental_entry_ops_t;

extern int mori_run_incremental_entry(incremental_entry_t *entry, staged_generation_proof_t *proof,
                                      bool force_full_on_mismatch,
                                      const incremental_entry_ops_t *ops);

static bool incremental_entry_open_store(incremental_entry_t *entry) {
    entry->proof.store = cbm_store_open_path_query(entry->db_path);
    if (!entry->proof.store) {
        cbm_log_error("incremental.err", "msg", "open_db_failed", "path", entry->db_path);
    }
    return entry->proof.store != NULL;
}

static bool incremental_entry_read_hashes(incremental_entry_t *entry) {
    cbm_file_hash_t *stored = NULL;
    staged_generation_proof_t *proof = &entry->proof;
    if (cbm_store_get_file_hashes(proof->store, proof->project, &stored, &proof->stored_count) !=
        CBM_STORE_OK) {
        cbm_log_error("incremental.err", "msg", "manifest_read_failed", "project", proof->project);
        return false;
    }
    proof->stored = stored;
    return true;
}

static void incremental_entry_release_hashes(incremental_entry_t *entry) {
    cbm_store_free_file_hashes((cbm_file_hash_t *)entry->proof.stored, entry->proof.stored_count);
}

static void incremental_entry_close_store(incremental_entry_t *entry) {
    cbm_store_close(entry->proof.store);
}

static void incremental_entry_note_route(incremental_entry_t *entry, cbm_index_route_t route) {
    (void)entry;
    cbm_log_info("pipeline.index_route", "implementation", "rust", "generation", "staged",
                 "outcome", staged_route_name(route));
}

static int incremental_entry_note_outcome(incremental_entry_t *entry, cbm_index_route_t route) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    incr_test_set_last_route(route == CBM_INDEX_ROUTE_NOOP ? CBM_INCREMENTAL_ROUTE_NOOP
                             : route == CBM_INDEX_ROUTE_CLOSURE
                                 ? CBM_INCREMENTAL_ROUTE_CLOSURE_REPAIR
                                 : CBM_INCREMENTAL_ROUTE_FORCED_FULL);
#endif
    cbm_pipeline_t *p = entry->proof.pipeline;
    if (route == CBM_INDEX_ROUTE_CLOSURE) {
        cbm_pipeline_note_route(p, "repair", NULL);
        cbm_log_info("incremental.route", "route", "closure_repair", "files",
                     itoa_buf(entry->plan.count));
    } else if (route == CBM_INDEX_ROUTE_NOOP) {
        cbm_pipeline_note_route(p, "unchanged", NULL);
        cbm_log_info("incremental.noop", "reason", "semantic_manifest_equal");
    } else if (route == CBM_INDEX_ROUTE_FATAL) {
        return entry->plan.fatal_rc;
    } else {
        const char *reason = route == CBM_INDEX_ROUTE_FULL_MODE ? "mode_downgrade_changed"
                             : entry->proof.metadata_current && !entry->proof.doc_links_current
                                 ? "doc_links_not_current"
                                 : "semantic_manifest_changed";
        cbm_log_info("incremental.force_full", "reason", reason);
        /* The plan names the input that stopped it, if it got that far. */
        const char *declined = NULL;
        (void)cbm_pipeline_route(p, &declined);
        bool general = strcmp(reason, "semantic_manifest_changed") == 0;
        cbm_pipeline_note_route(p, "full", general && declined ? declined : reason);
    }
    return 0;
}

static bool incremental_entry_classify_absent(incremental_entry_t *entry) {
    const staged_generation_proof_t *proof = &entry->proof;
    cbm_absent_files_t absent;
    bool complete =
        find_deleted_files(cbm_pipeline_repo_path(proof->pipeline), proof->files, proof->file_count,
                           proof->stored, proof->stored_count, &absent);
    entry->deleted = absent.deleted;
    entry->deleted_count = absent.deleted_count;
    entry->mode_skipped = absent.kept;
    entry->mode_skipped_count = absent.kept_count;
    if (!complete) {
        return false;
    }
    cbm_log_info("incremental.classify", "changed", itoa_buf(entry->plan.count), "unchanged", "0",
                 "deleted", itoa_buf(entry->deleted_count), "mode_skipped",
                 itoa_buf(entry->mode_skipped_count));
    return true;
}

static bool incremental_entry_read_coverage(incremental_entry_t *entry) {
    const staged_generation_proof_t *proof = &entry->proof;
    entry->retained_unresolved_complete =
        incremental_retained_capture_complete(proof->store, proof->project);
    if (cbm_store_coverage_get(proof->store, proof->project, &entry->old_cov,
                               &entry->old_cov_count) != CBM_STORE_OK) {
        cbm_log_error("incremental.err", "msg", "coverage_read_failed", "project", proof->project);
        return false;
    }
    return true;
}

static void incremental_entry_discard_preparation(incremental_entry_t *entry) {
    cbm_store_free_coverage(entry->old_cov, entry->old_cov_count);
    for (int i = 0; i < entry->deleted_count; i++) {
        free(entry->deleted[i]);
    }
    free(entry->deleted);
    free_mode_skipped(entry->mode_skipped, entry->mode_skipped_count);
    incremental_entry_close_store(entry);
    closure_plan_free(&entry->plan);
}

static void incremental_entry_materialize(incremental_entry_t *entry) {
    int count = entry->plan.count;
    entry->changed_files = count > 0 ? malloc((size_t)count * sizeof(*entry->changed_files)) : NULL;
    for (int i = 0; i < count; i++) {
        entry->changed_files[i] = entry->plan.files[i];
    }
    cbm_log_info("incremental.reparse", "files", itoa_buf(count));
}

static int incremental_entry_execute(incremental_entry_t *entry) {
    const staged_generation_proof_t *proof = &entry->proof;
    /* The executor takes ownership of the prepared repair and query store. */
    return run_closure_delta(proof->pipeline, entry->db_path, proof->project, proof->baseline,
                             proof->baseline_count, &entry->plan, entry->changed_files,
                             entry->plan.count, entry->deleted, entry->deleted_count,
                             entry->mode_skipped, entry->mode_skipped_count, entry->old_cov,
                             entry->old_cov_count, entry->retained_unresolved_complete,
                             proof->store, proof->files, proof->file_count, entry->started);
}

int cbm_pipeline_run_incremental(cbm_pipeline_t *p, const char *db_path, cbm_file_info_t *files,
                                 int file_count, const cbm_file_hash_t *baseline_manifest,
                                 int baseline_count, bool force_full_on_mismatch) {
    struct timespec t0;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t0);
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    incr_test_set_last_route(CBM_INCREMENTAL_ROUTE_NONE);
#endif
    static const incremental_entry_ops_t ops = {
        .not_found = CBM_NOT_FOUND,
        .abort_preserve = CBM_PIPELINE_ABORT_PRESERVE_DB,
        .force_full = CBM_PIPELINE_FORCE_FULL_REINDEX,
        .open_store = incremental_entry_open_store,
        .read_hashes = incremental_entry_read_hashes,
        .release_hashes = incremental_entry_release_hashes,
        .close_store = incremental_entry_close_store,
        .exact = staged_generation_current,
        .plan = staged_generation_plan,
        .note_route = incremental_entry_note_route,
        .note_outcome = incremental_entry_note_outcome,
        .classify_absent = incremental_entry_classify_absent,
        .read_coverage = incremental_entry_read_coverage,
        .discard_preparation = incremental_entry_discard_preparation,
        .materialize = incremental_entry_materialize,
        .execute = incremental_entry_execute,
    };
    incremental_entry_t entry = {
        .db_path = db_path,
        .started = t0,
        .proof =
            {
                .pipeline = p,
                .project = cbm_pipeline_project_name(p),
                .files = files,
                .file_count = file_count,
                .baseline = baseline_manifest,
                .baseline_count = baseline_count,
            },
    };
    entry.proof.closure = &entry.plan;
    return mori_run_incremental_entry(&entry, &entry.proof, force_full_on_mismatch, &ops);
}
