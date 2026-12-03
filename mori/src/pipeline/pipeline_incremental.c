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
static atomic_bool g_incr_test_force_legacy_partial = false;
static atomic_int g_incr_test_last_route = CBM_INCREMENTAL_ROUTE_NONE;

void cbm_pipeline_incremental_test_fail_result_cache_alloc_once(void) {
    atomic_store(&g_incr_test_fail_result_cache_alloc, true);
}

void cbm_pipeline_incremental_test_force_legacy_partial_once(void) {
    atomic_store(&g_incr_test_force_legacy_partial, true);
}

cbm_incremental_route_t cbm_pipeline_incremental_test_last_route(void) {
    return (cbm_incremental_route_t)atomic_load(&g_incr_test_last_route);
}

void cbm_pipeline_incremental_test_reset_faults(void) {
    atomic_store(&g_incr_test_fail_result_cache_alloc, false);
    atomic_store(&g_incr_test_force_legacy_partial, false);
    atomic_store(&g_incr_test_last_route, CBM_INCREMENTAL_ROUTE_NONE);
    cbm_pipeline_persist_test_reset_faults();
}

static bool incr_test_take_result_cache_alloc_failure(void) {
    return atomic_exchange(&g_incr_test_fail_result_cache_alloc, false);
}

static bool incr_test_take_force_legacy_partial(void) {
    return atomic_exchange(&g_incr_test_force_legacy_partial, false);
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

/* #1300: the purge of stale per-file nodes can run for a long time on a large
 * persisted graph (reported: hundreds of files against ~268k stored hashes),
 * and it logged nothing between incremental.edge_snapshot and
 * incremental.purge — a stall there and a clean exit left no trace of where
 * the run was. Progress is counts only: a ceiling stride keeps it to at most
 * INCR_PURGE_PROGRESS_STEPS lines plus the final one, never one per file. */
enum { INCR_PURGE_PROGRESS_STEPS = 20 };

static void incr_purge_progress(int done, int total, struct timespec start) {
    int stride = (total + INCR_PURGE_PROGRESS_STEPS - SKIP_ONE) / INCR_PURGE_PROGRESS_STEPS;
    if (stride < SKIP_ONE) {
        stride = SKIP_ONE;
    }
    if (done % stride == 0 || done == total) {
        cbm_log_info("incremental.purge.progress", "files_done", itoa_buf(done), "files_total",
                     itoa_buf(total), "elapsed_ms", itoa_buf((int)elapsed_ms(start)));
    }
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
    cbm_pipeline_t *frozen; /* optional cooperative frozen checkpoint */
} semantic_manifest_builder_t;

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

static bool semantic_manifest_is_virtual_path(const char *rel_path) {
    return rel_path &&
           strncmp(rel_path, CBM_SEMANTIC_INPUT_PREFIX, strlen(CBM_SEMANTIC_INPUT_PREFIX)) == 0;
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

static int semantic_manifest_hash_file_ex(const char *abs_path, char out[CBM_SHA256_HEX_LEN + 1],
                                          int64_t *mtime_ns, int64_t *size,
                                          cbm_pipeline_t *frozen) {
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

static int semantic_manifest_hash_file(const char *path, char out[CBM_SHA256_HEX_LEN + 1],
                                       int64_t *mtime, int64_t *size) {
    return semantic_manifest_hash_file_ex(path, out, mtime, size, NULL);
}

static int semantic_manifest_add(semantic_manifest_builder_t *builder, const char *project,
                                 const char *rel_path, const char *abs_path) {
    if (cbm_pipeline_frozen_checkpoint(builder->frozen))
        return CBM_NOT_FOUND;
    if (!rel_path || !rel_path[0]) {
        return 0;
    }
    /* Reserved rows are synthetic and can never be supplied by discovery. */
    if (semantic_manifest_is_virtual_path(rel_path)) {
        return CBM_NOT_FOUND;
    }
    if (mori_manifest_contains(builder->rows, rel_path)) {
        return 0;
    }
    char sha[CBM_SHA256_HEX_LEN + 1];
    int64_t mtime_ns = 0;
    int64_t size = 0;
    if (semantic_manifest_hash_file_ex(abs_path, sha, &mtime_ns, &size, builder->frozen) != 0) {
        cbm_log_error("semantic_manifest.err", "path", abs_path);
        return CBM_NOT_FOUND;
    }
    return mori_manifest_add_digest(builder->rows, project, rel_path, sha, mtime_ns, size);
}

static void semantic_manifest_git_digest(const cbm_git_context_t *git_ctx,
                                         char out[CBM_SHA256_HEX_LEN + 1]) {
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

static int semantic_manifest_walk_controls(semantic_manifest_builder_t *builder,
                                           const char *project, const char *abs_dir,
                                           const char *rel_dir, int depth, char **excluded_dirs,
                                           int excluded_count);

/* Control files are the only regular files the walk records. */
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
    bool control = semantic_manifest_control_name(rel_dir, name);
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
    return info.is_regular && control ? semantic_manifest_add(builder, project, rel_path, abs_path)
                                      : 0;
}

static int semantic_manifest_walk_controls(semantic_manifest_builder_t *builder,
                                           const char *project, const char *abs_dir,
                                           const char *rel_dir, int depth, char **excluded_dirs,
                                           int excluded_count) {
    enum { MANIFEST_WALK_MAX_DEPTH = 64 };
    if (depth >= MANIFEST_WALK_MAX_DEPTH)
        return 0;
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

/* Parallel pre-hash of the discovery list. Hashing dominates manifest cost
 * (tens of thousands of file reads; single-threaded it was the second-
 * largest block of a kernel-scale incremental run after publication), and
 * semantic_manifest_hash_file is pure per-file work, so the files fan out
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
        w->rcs[i] = semantic_manifest_hash_file(w->files[i].path, w->shas[i], &w->mtimes[i],
                                                &w->sizes[i]) == 0
                        ? 0
                        : -1;
    }
    return NULL;
}

enum { MANIFEST_PARALLEL_MIN_FILES = 64 };

typedef struct {
    const cbm_pipeline_t *pipeline;
    const char *project;
    const char *repo_path;
    const cbm_file_info_t *files;
    int file_count;
    char **excluded_dirs;
    int excluded_count;
    const cbm_git_context_t *git_ctx;
    const cbm_userconfig_t *userconfig;
} semantic_manifest_inputs_t;

static int semantic_manifest_collect(void *context, mori_manifest_t *rows) {
    const semantic_manifest_inputs_t *inputs = context;
    const char *project = inputs->project;
    const char *repo_path = inputs->repo_path;
    const cbm_file_info_t *files = inputs->files;
    int file_count = inputs->file_count;
    char **excluded_dirs = inputs->excluded_dirs;
    int excluded_count = inputs->excluded_count;
    const cbm_userconfig_t *userconfig = inputs->userconfig;
    semantic_manifest_builder_t builder = {.rows = rows};
    int rc = 0;
    char git_digest[CBM_SHA256_HEX_LEN + 1];
    char absent_config_digest[CBM_SHA256_HEX_LEN + 1];
    semantic_manifest_git_digest(inputs->git_ctx, git_digest);
    cbm_sha256_hex("cbm-userconfig-unavailable-v1", strlen("cbm-userconfig-unavailable-v1"),
                   absent_config_digest);
    const char *global_config_digest =
        userconfig ? userconfig->global_source_sha256 : absent_config_digest;
    const char *project_config_digest =
        userconfig ? userconfig->project_source_sha256 : absent_config_digest;
    rc = mori_manifest_add_digest(rows, project, CBM_SEMANTIC_INPUT_GIT_CONTEXT, git_digest, 0, 0);
    if (rc == 0) {
        rc = mori_manifest_add_digest(rows, project, CBM_SEMANTIC_INPUT_GLOBAL_CONFIG,
                                      global_config_digest, 0, 0);
    }
    if (rc == 0) {
        rc = mori_manifest_add_digest(rows, project, CBM_SEMANTIC_INPUT_PROJECT_CONFIG,
                                      project_config_digest, 0, 0);
    }
    struct timespec t_hash;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t_hash);
    int hash_workers = cbm_pipeline_worker_count(inputs->pipeline);
    if (rc == 0 && file_count >= MANIFEST_PARALLEL_MIN_FILES && hash_workers > SKIP_ONE) {
        char (*shas)[CBM_SHA256_HEX_LEN + 1] = malloc((size_t)file_count * sizeof(*shas));
        int64_t *mtimes = calloc((size_t)file_count, sizeof(int64_t));
        int64_t *sizes = calloc((size_t)file_count, sizeof(int64_t));
        int8_t *rcs = calloc((size_t)file_count, sizeof(int8_t));
        cbm_thread_t *threads = calloc((size_t)hash_workers, sizeof(cbm_thread_t));
        manifest_hash_worker_t *workers = calloc((size_t)hash_workers, sizeof(*workers));
        if (shas && mtimes && sizes && rcs && threads && workers) {
            int spawned = 0;
            for (int w = 0; w < hash_workers; w++) {
                workers[w] = (manifest_hash_worker_t){.files = files,
                                                      .file_count = file_count,
                                                      .worker_id = w,
                                                      .worker_count = hash_workers,
                                                      .shas = shas,
                                                      .mtimes = mtimes,
                                                      .sizes = sizes,
                                                      .rcs = rcs};
                if (cbm_thread_create(&threads[w], 0, manifest_hash_worker, &workers[w]) != 0) {
                    break;
                }
                spawned++;
            }
            /* Workers that failed to spawn leave their stride to this
             * thread: run the remaining strides inline so every index is
             * covered exactly once. */
            for (int w = spawned; w < hash_workers; w++) {
                workers[w] = (manifest_hash_worker_t){.files = files,
                                                      .file_count = file_count,
                                                      .worker_id = w,
                                                      .worker_count = hash_workers,
                                                      .shas = shas,
                                                      .mtimes = mtimes,
                                                      .sizes = sizes,
                                                      .rcs = rcs};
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
            for (int i = 0; rc == 0 && i < file_count; i++) {
                rc = semantic_manifest_add(&builder, project, files[i].rel_path, files[i].path);
            }
        }
        free(shas);
        free(mtimes);
        free(sizes);
        free(rcs);
        free(threads);
        free(workers);
    } else {
        for (int i = 0; rc == 0 && i < file_count; i++) {
            rc = semantic_manifest_add(&builder, project, files[i].rel_path, files[i].path);
        }
    }
    cbm_log_info("pass.timing", "pass", "semantic_manifest_hash", "files", itoa_buf(file_count),
                 "workers", itoa_buf(hash_workers), "elapsed_ms",
                 itoa_buf((int)elapsed_ms(t_hash)));
    if (rc == 0) {
        rc = semantic_manifest_walk_controls(&builder, project, repo_path, "", 0, excluded_dirs,
                                             excluded_count);
    }
    if (rc == 0) {
        cbm_path_alias_collection_t *aliases =
            cbm_load_path_aliases_excluded(repo_path, excluded_dirs, excluded_count);
        if (aliases) {
            for (int i = 0; rc == 0 && i < aliases->count; i++) {
                const char *rel = aliases->scopes[i].source_rel_path;
                if (!rel) {
                    continue;
                }
                char abs_path[CBM_SZ_4K];
                int n = snprintf(abs_path, sizeof(abs_path), "%s/%s", repo_path, rel);
                rc = (n < 0 || n >= (int)sizeof(abs_path))
                         ? CBM_NOT_FOUND
                         : semantic_manifest_add(&builder, project, rel, abs_path);
            }
            cbm_path_alias_collection_free(aliases);
        }
    }
    return rc;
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
    semantic_manifest_inputs_t inputs = {
        .pipeline = p,
        .project = project,
        .repo_path = repo_path,
        .files = files,
        .file_count = file_count,
        .excluded_dirs = excluded_dirs,
        .excluded_count = excluded_count,
        .git_ctx = git_ctx,
        .userconfig = userconfig,
    };
    return mori_manifest_build(&inputs, semantic_manifest_collect, NULL, out, out_count);
}

/* Frozen manifests use the same rows and source controls, but never ambient
 * config/Git refresh, parallel hashing, or non-cancellable qsort. */
static int frozen_manifest_seed(semantic_manifest_builder_t *builder, cbm_pipeline_t *p) {
    const char *project = cbm_pipeline_project_name(p);
    const cbm_userconfig_t *config = cbm_pipeline_frozen_config(p);
    char git_digest[CBM_SHA256_HEX_LEN + 1];
    semantic_manifest_git_digest(cbm_pipeline_frozen_git(p), git_digest);
    int rc = mori_manifest_add_digest(builder->rows, project, CBM_SEMANTIC_INPUT_GIT_CONTEXT,
                                      git_digest, 0, 0);
    if (rc == 0)
        rc = mori_manifest_add_digest(builder->rows, project, CBM_SEMANTIC_INPUT_GLOBAL_CONFIG,
                                      config->global_source_sha256, 0, 0);
    if (rc == 0)
        rc = mori_manifest_add_digest(builder->rows, project, CBM_SEMANTIC_INPUT_PROJECT_CONFIG,
                                      config->project_source_sha256, 0, 0);
    return rc;
}

static int frozen_manifest_aliases(semantic_manifest_builder_t *builder, cbm_pipeline_t *p,
                                   char **excluded, int excluded_count) {
    const char *root = cbm_pipeline_repo_path(p);
    cbm_path_alias_collection_t *aliases =
        cbm_load_path_aliases_excluded(root, excluded, excluded_count);
    int rc = cbm_pipeline_frozen_checkpoint(p);
    if (!aliases)
        return rc; /* Existing API conflates no aliases with unavailable aliases. */
    for (int i = 0; rc == 0 && i < aliases->count; i++) {
        rc = cbm_pipeline_frozen_checkpoint(p);
        const char *rel = aliases->scopes[i].source_rel_path;
        if (rc != 0 || !rel)
            continue;
        char abs_path[CBM_SZ_4K];
        int n = snprintf(abs_path, sizeof(abs_path), "%s/%s", root, rel);
        rc = n < 0 || (size_t)n >= sizeof(abs_path)
                 ? CBM_NOT_FOUND
                 : semantic_manifest_add(builder, cbm_pipeline_project_name(p), rel, abs_path);
    }
    cbm_path_alias_collection_free(aliases);
    return rc;
}

typedef struct {
    cbm_pipeline_t *pipeline;
    const cbm_file_info_t *files;
    int file_count;
    char **excluded;
    int excluded_count;
} frozen_manifest_inputs_t;

static int frozen_manifest_collect(void *context, mori_manifest_t *rows) {
    const frozen_manifest_inputs_t *inputs = context;
    cbm_pipeline_t *p = inputs->pipeline;
    const cbm_file_info_t *files = inputs->files;
    int file_count = inputs->file_count;
    char **excluded = inputs->excluded;
    int excluded_count = inputs->excluded_count;
    semantic_manifest_builder_t builder = {.rows = rows, .frozen = p};
    int rc = cbm_pipeline_frozen_checkpoint(p);
    if (rc == 0)
        rc = frozen_manifest_seed(&builder, p);
    if (rc == 0 && file_count > 0)
        cbm_pipeline_frozen_manifest_dispatch(p);
    for (int i = 0; rc == 0 && i < file_count; i++) {
        rc = cbm_pipeline_frozen_checkpoint(p);
        if (rc == 0)
            rc = semantic_manifest_add(&builder, cbm_pipeline_project_name(p), files[i].rel_path,
                                       files[i].path);
    }
    if (rc == 0)
        rc = semantic_manifest_walk_controls(&builder, cbm_pipeline_project_name(p),
                                             cbm_pipeline_repo_path(p), "", 0, excluded,
                                             excluded_count);
    if (rc == 0)
        rc = frozen_manifest_aliases(&builder, p, excluded, excluded_count);
    return rc;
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
    frozen_manifest_inputs_t inputs = {
        .pipeline = p,
        .files = files,
        .file_count = file_count,
        .excluded = excluded,
        .excluded_count = excluded_count,
    };
    return mori_manifest_build(&inputs, frozen_manifest_collect, p, out, out_count);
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

/* ── File classification ─────────────────────────────────────────── */

/* Classify discovered files against stored hashes using mtime+size.
 * Returns a boolean array: changed[i] = true if files[i] needs re-parsing.
 * Caller must free the returned array. */
static bool *classify_files(cbm_file_info_t *files, int file_count, cbm_file_hash_t *stored,
                            int stored_count, int *out_changed, int *out_unchanged) {
    bool *changed = calloc((size_t)file_count, sizeof(bool));
    if (!changed) {
        return NULL;
    }

    int n_changed = 0;
    int n_unchanged = 0;

    /* Build lookup: rel_path -> stored hash */
    CBMHashTable *ht =
        cbm_ht_create(stored_count > 0 ? (size_t)stored_count * PAIR_LEN : CBM_SZ_64);
    for (int i = 0; i < stored_count; i++) {
        cbm_ht_set(ht, stored[i].rel_path, &stored[i]);
    }

    for (int i = 0; i < file_count; i++) {
        cbm_file_hash_t *h = cbm_ht_get(ht, files[i].rel_path);
        if (!h) {
            /* New file */
            changed[i] = true;
            n_changed++;
            continue;
        }

        /* #1714: compare against the SAME source the hash writer used. The
         * manifest hash is written from cbm_path_info_utf8 (see
         * semantic_manifest_hash_file), so a stat()-based comparison is
         * internally inconsistent: on Windows stat() truncates mtime to
         * seconds while the recorded value carries FILETIME nanoseconds, which
         * made every file look changed on each incremental pass. */
        cbm_path_info_t info;
        if (cbm_path_info_utf8(files[i].path, &info) != 0) {
            changed[i] = true;
            n_changed++;
            continue;
        }

        if (info.mtime_ns != h->mtime_ns || info.size != h->size) {
            changed[i] = true;
            n_changed++;
        } else {
            n_unchanged++;
        }
    }

    cbm_ht_free(ht);
    *out_changed = n_changed;
    *out_unchanged = n_unchanged;
    return changed;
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
static int find_deleted_files(const char *repo_path, cbm_file_info_t *files, int file_count,
                              cbm_file_hash_t *stored, int stored_count, char ***out_deleted,
                              cbm_file_hash_t **out_mode_skipped, int *out_mode_skipped_count) {
    *out_deleted = NULL;
    *out_mode_skipped = NULL;
    *out_mode_skipped_count = 0;

    if (!repo_path) {
        /* Misconfigured pipeline. Preserve everything rather than risk
         * silently re-introducing the destructive overwrite this function
         * was rewritten to prevent. */
        cbm_log_error("incremental.err", "msg", "find_deleted_files_null_repo_path");
        return 0;
    }

    CBMHashTable *current = cbm_ht_create((size_t)file_count * PAIR_LEN);
    for (int i = 0; i < file_count; i++) {
        cbm_ht_set(current, files[i].rel_path, &files[i]);
    }

    int del_count = 0;
    int del_cap = CBM_SZ_64;
    char **deleted = malloc((size_t)del_cap * sizeof(char *));
    if (!deleted) {
        cbm_log_error("incremental.err", "msg", "find_deleted_files_oom");
        cbm_ht_free(current);
        return 0;
    }

    int ms_count = 0;
    int ms_cap = CBM_SZ_64;
    cbm_file_hash_t *mode_skipped = malloc((size_t)ms_cap * sizeof(cbm_file_hash_t));
    if (!mode_skipped) {
        cbm_log_error("incremental.err", "msg", "find_deleted_files_oom_ms");
        free(deleted);
        cbm_ht_free(current);
        return 0;
    }

    for (int i = 0; i < stored_count; i++) {
        if (semantic_manifest_is_virtual_path(stored[i].rel_path)) {
            continue; /* synthetic semantic inputs are not repository files */
        }
        if (cbm_ht_get(current, stored[i].rel_path)) {
            continue; /* still visited by current pass */
        }
        /* Not in current discovery — check if it's truly deleted or just
         * mode-skipped (excluded by FAST_SKIP_DIRS etc.). */
        bool preserve = false;
        char abs_path[CBM_SZ_4K];
        int n = snprintf(abs_path, sizeof(abs_path), "%s/%s", repo_path, stored[i].rel_path);
        if (n < 0 || n >= (int)sizeof(abs_path)) {
            /* Truncation or encoding error — can't reliably stat. Preserve. */
            cbm_log_warn("incremental.path_truncated", "rel_path", stored[i].rel_path);
            preserve = true;
        } else {
            struct stat st;
            if (stat(abs_path, &st) == 0) {
                /* File exists on disk — mode-skipped, not deleted. */
                preserve = true;
            } else if (errno != ENOENT && errno != ENOTDIR) {
                /* Transient or permission error — fail safe by preserving.
                 * EACCES, EIO, ELOOP, ENAMETOOLONG, etc. */
                cbm_log_warn("incremental.stat_uncertain", "rel_path", stored[i].rel_path, "errno",
                             itoa_buf(errno));
                preserve = true;
            }
        }

        if (preserve) {
            /* Carry forward the existing hash row so subsequent reindexes
             * can correctly classify this file. */
            if (ms_count >= ms_cap) {
                ms_cap *= PAIR_LEN;
                cbm_file_hash_t *tmp = realloc(mode_skipped, (size_t)ms_cap * sizeof(*tmp));
                if (!tmp) {
                    cbm_log_error("incremental.err", "msg", "find_deleted_files_realloc_oom_ms");
                    break;
                }
                mode_skipped = tmp;
            }
            char *rp = strdup(stored[i].rel_path);
            char *sh = stored[i].sha256 ? strdup(stored[i].sha256) : NULL;
            if (!rp || (stored[i].sha256 && !sh)) {
                /* OOM mid-record. Drop this entry rather than persist a
                 * row with a NULL rel_path that would silently fail the
                 * NOT NULL constraint in upsert and reintroduce the
                 * orphaned-node bug. */
                cbm_log_error("incremental.err", "msg", "find_deleted_files_strdup_oom", "rel_path",
                              stored[i].rel_path);
                free(rp);
                free(sh);
                break;
            }
            mode_skipped[ms_count].project = NULL; /* unused by upsert API */
            mode_skipped[ms_count].rel_path = rp;
            mode_skipped[ms_count].sha256 = sh;
            mode_skipped[ms_count].mtime_ns = stored[i].mtime_ns;
            mode_skipped[ms_count].size = stored[i].size;
            ms_count++;
            continue;
        }

        /* File is truly gone — record for purge. */
        if (del_count >= del_cap) {
            del_cap *= PAIR_LEN;
            char **tmp = realloc(deleted, (size_t)del_cap * sizeof(char *));
            if (!tmp) {
                cbm_log_error("incremental.err", "msg", "find_deleted_files_realloc_oom");
                break;
            }
            deleted = tmp;
        }
        deleted[del_count++] = strdup(stored[i].rel_path);
    }

    cbm_ht_free(current);
    *out_deleted = deleted;
    *out_mode_skipped = mode_skipped;
    *out_mode_skipped_count = ms_count;
    return del_count;
}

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

/* ── Inbound cross-file edge preservation (incremental correctness) ──
 *
 * The purge step (cbm_gbuf_delete_by_file) removes a changed file's nodes,
 * and the cascade then drops every edge referencing them — INCLUDING inbound
 * edges whose source lives in an UNCHANGED file (e.g. StudyService.grade ->
 * SM2.review, or a Folder -> File containment edge). Because incremental only
 * re-parses the changed files, the resolution passes never regenerate those
 * inbound edges, so the graph silently loses cross-file CALLS / CALL_REFERENCE / USAGE /
 * CONTAINS_FILE / INHERITS / ... edges on every edit and diverges from a
 * clean full reindex (which resolves every file).
 *
 * Fix: snapshot the inbound cross-file edges into changed files BEFORE the
 * purge, keyed by endpoint qualified_name (stable across re-parse), then
 * re-link them AFTER re-resolution + post-passes. Notes:
 *   - Only edges whose target is in a changed file and whose source is NOT
 *     are snapshotted; edges out of a changed file are regenerated when that
 *     file is re-resolved.
 *   - Edge types recomputed wholesale by post-passes (SIMILAR_TO,
 *     SEMANTICALLY_RELATED) are skipped — re-linking a stale snapshot could
 *     add edges a full reindex would not produce.
 *   - cbm_gbuf_insert_edge dedups, so re-linking an edge the resolver already
 *     recreated is a harmless no-op.
 *   - A target whose qualified_name no longer exists (symbol deleted or
 *     renamed by the edit) is dropped — matching full-reindex semantics. */

typedef struct {
    char *source_qn;
    char *target_qn;
    char *type;
    char *props;
} cbm_saved_edge_t;

typedef struct {
    cbm_gbuf_t *gbuf;
    CBMHashTable *changed_paths; /* rel_path -> non-NULL sentinel (membership set) */
    cbm_saved_edge_t *items;
    int count;
    int cap;
} cbm_edge_capture_t;

/* Edge types that must NOT be re-linked from the pre-purge snapshot, because a
 * full reindex (re)computes them via a pass whose result can differ from the
 * snapshot — restoring a stale copy could leave wrong properties or even an
 * edge a full reindex would not produce:
 *   - SIMILAR_TO / SEMANTICALLY_RELATED: rebuilt wholesale by the incremental
 *     post-passes (similarity / semantic_edges) over a drifting corpus.
 *   - FILE_CHANGES_WITH (git-history coupling) and DATA_FLOWS (route data flow):
 *     produced only by full-pipeline post-passes (githistory / route_nodes)
 *     that do NOT run during incremental; they remain a known incremental
 *     limitation rather than something to restore stale.
 * Every other edge type IS safe to re-link, by one of two routes that both
 * match a full reindex: edges re-emitted by the per-file resolution passes that
 * run incrementally (CALLS, CALL_REFERENCE, USAGE, DEFINES, DEFINES_METHOD, INHERITS,
 * IMPLEMENTS) are deduped on re-link, while structural containment edges
 * (CONTAINS_FILE, CONTAINS_FOLDER) — which the full-only structure pass does
 * NOT regenerate incrementally — are preserved precisely by this snapshot. */
static bool incr_edge_type_is_recomputed(const char *type) {
    return type && (strcmp(type, "SIMILAR_TO") == 0 || strcmp(type, "SEMANTICALLY_RELATED") == 0 ||
                    strcmp(type, "FILE_CHANGES_WITH") == 0 || strcmp(type, "DATA_FLOWS") == 0);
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

/* The files whose File node the shell pass marked as running a container
 * build (pass_shell.c), from the full-load buffer, into arena `a`; returns
 * how many. */
static int incr_build_decl_files(const cbm_gbuf_t *gb, CBMArena *a, const char ***out) {
    const cbm_gbuf_node_t **nodes = NULL;
    int n = 0;
    *out = NULL;
    if (cbm_gbuf_find_by_label(gb, "File", &nodes, &n) != 0 || n == 0) {
        return 0;
    }
    const char **items = cbm_arena_alloc(a, (size_t)n * sizeof(*items));
    int k = 0;
    for (int i = 0; items && i < n; i++) {
        const char *p = nodes[i]->properties_json;
        if (nodes[i]->file_path && p && strstr(p, "\"declares_build\":true")) {
            items[k++] = cbm_arena_strdup(a, nodes[i]->file_path);
        }
    }
    *out = items;
    return k;
}

/* cbm_gbuf_foreach_edge visitor: snapshot inbound cross-file edges into
 * changed files so they survive the purge and can be re-linked afterward. */
static void incr_capture_inbound_edge(const cbm_gbuf_edge_t *edge, void *userdata) {
    cbm_edge_capture_t *cap = (cbm_edge_capture_t *)userdata;
    if (incr_edge_type_is_recomputed(edge->type)) {
        return;
    }
    const cbm_gbuf_node_t *src = cbm_gbuf_find_by_id(cap->gbuf, edge->source_id);
    const cbm_gbuf_node_t *tgt = cbm_gbuf_find_by_id(cap->gbuf, edge->target_id);
    if (!src || !tgt || !src->qualified_name || !tgt->qualified_name || !src->file_path ||
        !tgt->file_path) {
        return;
    }
    /* Keep only edges that the purge would orphan permanently: target is in a
     * changed file (its node is deleted + re-created), source is NOT (its file
     * is never re-parsed, so the resolver won't regenerate the edge). */
    if (!cbm_ht_get(cap->changed_paths, tgt->file_path) ||
        cbm_ht_get(cap->changed_paths, src->file_path)) {
        return;
    }
    if (cap->count >= cap->cap) {
        int ncap = (cap->cap > 0) ? cap->cap * PAIR_LEN : CBM_SZ_64;
        cbm_saved_edge_t *tmp = realloc(cap->items, (size_t)ncap * sizeof(*tmp));
        if (!tmp) {
            cbm_log_warn("incremental.edge_snapshot_oom", "captured", itoa_buf(cap->count));
            return; /* best-effort: stop capturing, keep what we have */
        }
        cap->items = tmp;
        cap->cap = ncap;
    }
    cbm_saved_edge_t *s = &cap->items[cap->count];
    s->source_qn = strdup(src->qualified_name);
    s->target_qn = strdup(tgt->qualified_name);
    s->type = strdup(edge->type);
    s->props = strdup(edge->properties_json ? edge->properties_json : "{}");
    if (!s->source_qn || !s->target_qn || !s->type || !s->props) {
        free(s->source_qn);
        free(s->target_qn);
        free(s->type);
        free(s->props);
        return;
    }
    cap->count++;
}

/* Re-link snapshotted inbound edges to the freshly re-created target nodes.
 * Returns the number of edges re-linked. */
static int incr_restore_inbound_edges(cbm_gbuf_t *gbuf, cbm_edge_capture_t *cap) {
    int restored = 0;
    for (int i = 0; i < cap->count; i++) {
        cbm_saved_edge_t *s = &cap->items[i];
        const cbm_gbuf_node_t *src = cbm_gbuf_find_by_qn(gbuf, s->source_qn);
        const cbm_gbuf_node_t *tgt = cbm_gbuf_find_by_qn(gbuf, s->target_qn);
        if (src && tgt) {
            cbm_gbuf_insert_edge(gbuf, src->id, tgt->id, s->type, s->props);
            restored++;
        }
    }
    return restored;
}

static void incr_free_edge_capture(cbm_edge_capture_t *cap) {
    for (int i = 0; i < cap->count; i++) {
        free(cap->items[i].source_qn);
        free(cap->items[i].target_qn);
        free(cap->items[i].type);
        free(cap->items[i].props);
    }
    free(cap->items);
    cap->items = NULL;
    cap->count = 0;
    cap->cap = 0;
}

/* ── Persist file hashes ─────────────────────────────────────────── */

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

/* Seed the registry from every registry symbol in the graph buffer, with
 * languages taken from the discovered files (see registry_visitor). */
static void registry_seed_from_gbuf(cbm_registry_t *registry, const cbm_gbuf_t *gbuf,
                                    const char *project, const cbm_file_info_t *files,
                                    int file_count) {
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
    if (seed.lang_by_path) {
        cbm_ht_free(seed.lang_by_path);
    }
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
    /* Variant partners of partners: real chains are one step (a header and
     * its source, a set of Go build-tagged files); a longer one declines. */
    CLOSURE_VARIANT_ROUNDS_MAX = 8,
};

typedef struct {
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
} closure_resolve_t;

typedef struct {
    cbm_file_info_t *files; /* heap array; entries borrow strings from the
                             * caller's discovery array */
    int count;
    int n_changed;
    int n_dependents;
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
 *     change to it is GLOBAL (it sets the global usings of a whole project);
 *   - a REMOVED name can make another file's unresolved reference resolve (an
 *     overload group shrinks) or change its reason: the files whose rows
 *     mention it re-resolve with the closure;
 *   - an unresolved `path::member` row (missing, ambiguous) depends on the
 *     member's file as a whole, its text included (a member the file writes
 *     without a definition is no missing member, doc_links_md.c) and the size
 *     of a same-named group: the files whose such rows name a changed or
 *     deleted file, by its base name, re-resolve with the closure. */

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
              surface_removed_names(stored_json, fresh_json, removed) == 0;
    cbm_free(CBM_MEM_CLASS_OTHER, stored_dl);
    cbm_free(CBM_MEM_CLASS_OTHER, fresh_dl);
    return ok;
}

typedef struct {
    CBMHashTable *closure;
    CBMHashTable *files;
    int added;
} row_dep_walk_t;

/* Add a row-named dependent to the closure when discovery still has it (a
 * deleted file's rows are dropped by the carry-forward anyway). */
static void row_dep_visitor(const char *key, void *value, void *userdata) {
    (void)value;
    row_dep_walk_t *walk = (row_dep_walk_t *)userdata;
    if (!cbm_ht_get(walk->files, key) || cbm_ht_get(walk->closure, key)) {
        return;
    }
    cbm_ht_set(walk->closure, key, (void *)key);
    walk->added++;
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

/* Is an unresolved row's reason one a member lookup gives (doc_links_md.c)? */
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

/* Doc-link carry-forward state of the legacy partial route: the previous
 * rows, the stored scopes of the files it does not re-extract, and the set
 * of re-extracted or deleted paths whose old rows it replaces. */
typedef struct {
    cbm_doc_link_row_t *old_rows;
    int old_count;
    cbm_doclink_scope_t *scopes;
    int scope_count;
    CBMHashTable *replaced; /* heap keys (value = key) */
    bool ok;
} legacy_doc_t;

static void legacy_doc_load(legacy_doc_t *d, cbm_store_t *store, const char *project,
                            const cbm_file_info_t *changed, int ci, char *const *deleted,
                            int deleted_count) {
    memset(d, 0, sizeof(*d));
    d->replaced = cbm_ht_create(CBM_SZ_64);
    d->ok = d->replaced != NULL;
    for (int i = 0; d->ok && i < ci; i++) {
        d->ok = name_set_add_n(d->replaced, changed[i].rel_path, strlen(changed[i].rel_path));
    }
    for (int i = 0; d->ok && i < deleted_count; i++) {
        d->ok = name_set_add_n(d->replaced, deleted[i], strlen(deleted[i]));
    }
    if (d->ok && cbm_store_doc_links_get(store, project, &d->old_rows, &d->old_count, NULL) !=
                     CBM_STORE_OK) {
        d->ok = false;
    }
    cbm_lsp_surface_row_t *surf = NULL;
    int surf_count = 0;
    if (d->ok && cbm_store_get_lsp_surfaces(store, project, &surf, &surf_count) == CBM_STORE_OK &&
        cbm_doclinks_scopes_from_surfaces(surf, surf_count, d->replaced, &d->scopes,
                                          &d->scope_count) != 0) {
        d->ok = false;
    }
    cbm_store_free_lsp_surfaces(surf, surf_count);
    if (!d->ok) {
        cbm_log_error("doc_links.error", "phase", "legacy_carry_forward", "reason", "read");
    }
}

static void legacy_doc_free(legacy_doc_t *d) {
    cbm_store_free_doc_links(d->old_rows, d->old_count);
    cbm_doclinks_free_scopes(d->scopes, d->scope_count);
    surface_name_set_free(d->replaced);
    memset(d, 0, sizeof(*d));
}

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
        cbm_free(CBM_MEM_CLASS_EXTRACT, def_starts);
        all_def_count = closure->base_def_count + fresh_count;
        if (all_def_count > 0) {
            all_defs = (CBMLSPDef *)cbm_arena_alloc(&closure->arena,
                                                    (size_t)all_def_count * sizeof(CBMLSPDef));
        }
        if (all_defs) {
            if (closure->base_def_count > 0) {
                memcpy(all_defs, closure->base_defs,
                       (size_t)closure->base_def_count * sizeof(CBMLSPDef));
            }
            if (fresh_count > 0) {
                memcpy(all_defs + closure->base_def_count, fresh_defs,
                       (size_t)fresh_count * sizeof(CBMLSPDef));
            }
            module_def_index = cbm_pxc_build_module_def_index(all_defs, all_def_count);
            /* Tier-2 shared registries are an amortization: the full
             * pipeline pays one build over all defs to make 85k per-file
             * resolves O(1). A floor-sized closure resolves a handful of
             * files, so the build (minutes-scale over multi-million-def
             * corpora) can never pay for itself — the per-file fallback
             * path, filtered through module_def_index, is the SAME
             * pre-Tier-2 resolution code the full pipeline still uses
             * for languages without a shared registry, so convergence
             * is unaffected; only the amortization strategy changes. */
            if (ci > CLOSURE_BUDGET_FLOOR_FILES) {
                CBMArena *xa = &closure->arena;
                run->cross_registries.go = cbm_go_build_cross_registry(xa, all_defs, all_def_count);
                run->cross_registries.python =
                    cbm_py_build_cross_registry(xa, all_defs, all_def_count);
                run->cross_registries.c = cbm_c_build_cross_registry(xa, all_defs, all_def_count);
                run->cross_registries.cs = cbm_cs_build_cross_registry(xa, all_defs, all_def_count);
                run->cross_registries.ts = cbm_ts_build_cross_registry(xa, all_defs, all_def_count);
                run->cross_registries.java =
                    cbm_java_build_cross_registry(xa, all_defs, all_def_count);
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

/* Closure repair and the test-only partial route lend native state to Rust
 * for the lifetime of the pass sequence. */
static int execute_incremental_files(cbm_pipeline_ctx_t *ctx, cbm_file_info_t *files, int count,
                                     closure_resolve_t *closure) {
    incremental_file_run_t run = {.ctx = ctx, .files = files, .count = count, .closure = closure};
    int workers =
        cbm_pipeline_is_frozen(ctx->pipeline) ? 1 : cbm_pipeline_worker_count(ctx->pipeline);
    return cbm_rust_incremental_execute(&run, &incremental_file_ops, count, workers,
                                        closure != NULL);
}

/* Closure repair scores importance in SQLite after applying its patch.
 * The legacy path holds the whole graph and scores it after all other passes. */
static int execute_incremental_postpasses(cbm_pipeline_ctx_t *ctx, cbm_file_info_t *files,
                                          int count, const char *project, bool score_importance) {
    incremental_file_run_t run = {.ctx = ctx, .files = files, .count = count, .project = project};
    return cbm_rust_incremental_postpasses(&run, &incremental_file_ops,
                                           ctx->mode <= CBM_MODE_MODERATE, score_importance,
                                           CBM_NOT_FOUND);
}

/* Publish the test-only legacy partial result through the same atomic
 * generation boundary as full indexing. */
typedef struct {
    const cbm_doc_link_row_t *rows;
    int count;
    bool failed;
} legacy_doc_rows_t;

static int dump_and_persist(cbm_gbuf_t *gbuf, const char *db_path, const char *project,
                            atomic_int *cancelled, const cbm_file_hash_t *manifest,
                            int manifest_count, const cbm_coverage_row_t *cov, int cov_count,
                            const cbm_coverage_meta_t *meta_template,
                            const cbm_lsp_surface_row_t *surface_rows, int surface_row_count,
                            legacy_doc_rows_t doc, const cbm_doc_candidate_t *doc_candidates,
                            int doc_candidate_count) {
    struct timespec t;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    cbm_pipeline_generation_t generation = {
        .gbuf = gbuf,
        .final_db_path = db_path,
        .project = project,
        .cancelled = cancelled,
        .manifest = manifest,
        .manifest_count = manifest_count,
        .coverage = cov,
        .coverage_count = cov_count,
        .coverage_meta = meta_template ? *meta_template : (cbm_coverage_meta_t){0},
        .surface_rows = surface_rows,
        .surface_row_count = surface_row_count,
        .doc_link_rows = doc.rows,
        .doc_link_row_count = doc.count,
        .doc_links_failed = doc.failed,
        .doc_candidates = doc_candidates,
        .doc_candidate_count = doc_candidate_count,
    };
    int rc = cbm_pipeline_publish_generation(&generation);
    cbm_log_info("incremental.dump", "rc", itoa_buf(rc), "elapsed_ms",
                 itoa_buf((int)elapsed_ms(t)));
    if (rc != 0) {
        return rc;
    }
    return 0;
}

/* Parallel base-def rehydration: rows are independent, so the JSON decode
 * fans out across workers on a stride; assembly back into one array stays
 * in ROW ORDER, so the registration input is byte-for-byte the sequence
 * the serial loop produced. Measured 35s serial at kernel scale (2.37M
 * defs) -- the single largest delta block after the query-plan fixes. */
typedef struct {
    const cbm_lsp_surface_row_t *const *rows;
    int row_count;
    int worker_id;
    int worker_count;
    CBMArena *arena;      /* this worker's arena (owned by cr) */
    CBMLSPDef **row_defs; /* per-row result pointers */
    int *row_counts;      /* per-row def counts; -1 = decode failure */
} rehydrate_worker_t;

static void *rehydrate_worker(void *arg) {
    rehydrate_worker_t *w = (rehydrate_worker_t *)arg;
    for (int i = w->worker_id; i < w->row_count; i += w->worker_count) {
        CBMLSPDef *defs = NULL;
        int count = cbm_lsp_surface_defs_from_json(w->arena, w->rows[i]->defs_json, &defs);
        w->row_defs[i] = defs;
        w->row_counts[i] = count;
    }
    return NULL;
}

/* Probe-extract a set of files into a throwaway graph to compute their
 * FRESH surfaces without touching the real state. Parses the changed files
 * once more than strictly necessary (the executor re-extracts them into the
 * real graph after the purge); the changed set is small by construction and
 * correctness stays trivially reasoned. Returns heap rows via out. */
static int closure_probe_surfaces(cbm_pipeline_t *p, const char *project,
                                  cbm_file_info_t *probe_files, int probe_count,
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
static const char *closure_add_variant_partners(cbm_store_t *store, const char *project,
                                                CBMHashTable *closure_set,
                                                CBMHashTable *files_by_path, char **paths,
                                                int path_count, int n_changed, char **dependents,
                                                int dependent_count) {
    int cap = path_count + dependent_count + CBM_SZ_64;
    const char **pending = cbm_alloc(CBM_MEM_CLASS_OTHER, (size_t)cap * sizeof(char *));
    if (!pending) {
        return "alloc";
    }
    int n = 0;
    for (int i = 0; i < path_count; i++) {
        pending[n++] = paths[i];
    }
    for (int i = 0; i < dependent_count; i++) {
        pending[n++] = dependents[i];
    }
    const char *decline = NULL;
    for (int round = 0; n > 0 && !decline; round++) {
        char **partners = NULL;
        int pc = 0;
        if (round == CLOSURE_VARIANT_ROUNDS_MAX) {
            decline = "variant_partner_rounds";
        } else if (cbm_store_get_variant_partner_files(store, project, pending, n, &partners,
                                                       &pc) != CBM_STORE_OK) {
            decline = "variant_partner_query_failed";
        }
        n = 0;
        for (int i = 0; i < pc && !decline; i++) {
            const cbm_file_info_t *fi = cbm_ht_get(files_by_path, partners[i]);
            if (!fi) {
                if (!closure_path_listed(paths + n_changed, path_count - n_changed, partners[i])) {
                    decline = "variant_partner_not_discovered";
                }
                continue;
            }
            if (cbm_ht_get(closure_set, fi->rel_path)) {
                continue;
            }
            cbm_ht_set(closure_set, fi->rel_path, (void *)fi->rel_path);
            if (n == cap) {
                cap *= PAIR_LEN;
                const char **grown =
                    cbm_realloc(CBM_MEM_CLASS_OTHER, pending, (size_t)cap * sizeof(char *));
                if (!grown) {
                    decline = "alloc";
                    break;
                }
                pending = grown;
            }
            pending[n++] = fi->rel_path;
        }
        cbm_store_free_dependent_files(partners, pc);
    }
    cbm_free(CBM_MEM_CLASS_OTHER, pending);
    return decline;
}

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
        found = !e->is_dir && cbm_build_path(e->name) &&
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
        }
    }
    (void)fclose(f);
    return buf;
}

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

/* The env join (envjoin.rs) reads each image's files from its
 * Dockerfile's Module, stored with the ignore patterns of its context: an
 * ignore file changing, or a deletion of a file an image copies (which
 * context a Dockerfile's sources resolve in can follow it), declines to the
 * full rebuild. Adding a file declines already. Returns the reason, or NULL. */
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
                                             int file_count, char **deleted, int n_deleted) {
    if (n_deleted <= 0) {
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
    for (int i = 0; i < n_deleted && !decline; i++) {
        const char *rel = deleted[i];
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

/* A Python file whose namespace metadata changed, or is unreadable, declines
 * the closure before any hash cutoff: its importers' bindings follow the
 * namespace order. A deleted file passes NULL for fresh_json. */
static const char *closure_python_namespace_decline(const char *stored_json,
                                                    const char *fresh_json) {
    int change = cbm_lsp_surface_python_change(stored_json, fresh_json);
    if (change < 0) {
        return "python_namespace_metadata_invalid";
    }
    return change > 0 ? "python_namespace_changed" : NULL;
}

static bool closure_is_swift_manifest(const char *path) {
    const char *slash = strrchr(path, '/');
    return strcmp(slash ? slash + SKIP_ONE : path, "Package.swift") == 0;
}

static const cbm_file_hash_t *closure_next_swift_manifest(const cbm_file_hash_t *rows, int count,
                                                          int *cursor) {
    while (*cursor < count) {
        const cbm_file_hash_t *row = &rows[(*cursor)++];
        if (closure_is_swift_manifest(row->rel_path)) {
            return row;
        }
    }
    return NULL;
}

static bool closure_manifest_rows_valid(const cbm_file_hash_t *rows, int count) {
    if (count < 0 || (count > 0 && !rows)) {
        return false;
    }
    for (int i = 0; i < count; i++) {
        if (!rows[i].rel_path || !rows[i].sha256) {
            return false;
        }
    }
    return true;
}

static bool closure_metadata_current(bool metadata_current, const cbm_file_hash_t *stored,
                                     int stored_count, const cbm_file_hash_t *fresh,
                                     int fresh_count) {
    if (!metadata_current || !closure_manifest_rows_valid(stored, stored_count) ||
        !closure_manifest_rows_valid(fresh, fresh_count)) {
        return false;
    }
    CBMHashTable *by_path = cbm_ht_create(CBM_SZ_64);
    if (!by_path) {
        return false;
    }
    int new_cursor = 0;
    int new_count = 0;
    const cbm_file_hash_t *row = closure_next_swift_manifest(fresh, fresh_count, &new_cursor);
    while (row) {
        cbm_ht_set(by_path, row->rel_path, (void *)row->sha256);
        new_count++;
        row = closure_next_swift_manifest(fresh, fresh_count, &new_cursor);
    }
    bool current = cbm_ht_count(by_path) == (uint32_t)new_count;
    int old_cursor = 0;
    int old_count = 0;
    row = closure_next_swift_manifest(stored, stored_count, &old_cursor);
    while (current && row) {
        const char *sha = cbm_ht_get(by_path, row->rel_path);
        current = sha && strcmp(sha, row->sha256) == 0;
        old_count++;
        row = closure_next_swift_manifest(stored, stored_count, &old_cursor);
    }
    cbm_ht_free(by_path);
    return current && old_count == new_count;
}

/* closure_graphql_decline over the completed closure. On a decline the
 * plan's file list is released. */
static const char *closure_graphql_decline_plan(cbm_store_t *store, const char *project,
                                                const char *repo_path, closure_plan_t *plan,
                                                const cbm_file_hash_t *stored, int stored_count,
                                                const cbm_file_info_t *files, int file_count) {
    char **planned = calloc((size_t)plan->count + SKIP_ONE, sizeof(*planned));
    for (int i = 0; planned && i < plan->count; i++) {
        planned[i] = plan->files[i].rel_path;
    }
    const char *decline = planned ? closure_graphql_decline(store, project, repo_path, planned,
                                                            plan->count, stored, stored_count,
                                                            files, file_count)
                                  : "alloc";
    free(planned);
    if (decline) {
        free(plan->files);
        plan->files = NULL;
        plan->count = 0;
    }
    return decline;
}

/* Matches ManifestDelta in closure_plan.rs. Output paths borrow the input rows. */
typedef struct {
    const cbm_file_hash_t *stored, *fresh;
    const char *semantic_input_prefix;
    char **paths; /* capacity stored_count + fresh_count */
    int stored_count, fresh_count;
    int changed_count, deleted_count;
} closure_manifest_delta_t;

typedef bool (*closure_path_fn)(void *context, const char *path);
extern const char *mori_closure_classify_manifest(closure_manifest_delta_t *delta, void *context,
                                                 closure_path_fn discovered,
                                                 closure_path_fn try_seed_alias);

typedef struct {
    CBMHashTable *files_by_path;
    CBMHashTable *closure_set;
    const cbm_file_info_t *files;
    int file_count;
    const cbm_path_alias_collection_t *aliases;
} closure_manifest_context_t;

static bool closure_manifest_discovered(void *data, const char *path) {
    const closure_manifest_context_t *context = data;
    return cbm_ht_get(context->files_by_path, path) != NULL;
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
    int n_surface_changed;
    int n_row_dependents;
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
    closure_plan_check_fn check_ansible_dependents;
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
    if (!run->files_by_path || !run->closure_set || !run->removed_names || !run->row_deps) {
        return "alloc";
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
    };
    closure_manifest_delta_t delta = {
        .stored = run->stored,
        .fresh = run->fresh,
        .semantic_input_prefix = CBM_SEMANTIC_INPUT_PREFIX,
        .paths = run->changed_paths,
        .stored_count = run->stored_count,
        .fresh_count = run->fresh_count,
    };
    const char *decline = mori_closure_classify_manifest(
        &delta, &manifest_context, closure_manifest_discovered, closure_manifest_seed_alias);
    cbm_log_info("incremental.closure_manifest", "implementation", "rust", "outcome",
                 decline ? decline : "classified");
    if (decline) {
        return decline;
    }
    run->n_changed = delta.changed_count;
    run->n_deleted = delta.deleted_count;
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

static const char *closure_plan_check_k8s(closure_plan_run_t *run) {
    return closure_k8s_decline(run->store, run->project, cbm_pipeline_repo_path(run->pipeline),
                               run->changed_paths, run->n_changed, run->n_deleted);
}

static const char *closure_plan_check_terraform(closure_plan_run_t *run) {
    return closure_terraform_decline(run->changed_paths, run->n_changed + run->n_deleted);
}

static const char *closure_plan_check_graphql(closure_plan_run_t *run) {
    return closure_graphql_decline(run->store, run->project, cbm_pipeline_repo_path(run->pipeline),
                                   run->changed_paths, run->n_changed + run->n_deleted, run->stored,
                                   run->stored_count, run->files, run->file_count);
}

static const char *closure_plan_check_ansible(closure_plan_run_t *run) {
    return closure_ansible_decline(run->store, run->project, cbm_pipeline_repo_path(run->pipeline),
                                   run->changed_paths, run->n_changed, run->n_deleted);
}

static const char *closure_plan_check_stem_marks(closure_plan_run_t *run) {
    return closure_stem_mark_decline(run->project, run->files, run->file_count,
                                     run->changed_paths + run->n_changed, run->n_deleted);
}

static const char *closure_plan_check_env_join(closure_plan_run_t *run) {
    return closure_envjoin_decline(run->store, run->project, run->changed_paths, run->n_changed,
                                   run->n_deleted);
}

typedef struct {
    closure_plan_run_t *run;
    CBMHashTable *rows_by_path;
    const char **dep_targets;
    const char **body_targets;
    int dep_target_count;
    int body_target_count;
    bool gone_scope_changed;
} closure_surface_plan_t;

typedef const char *(*closure_surface_check_fn)(closure_surface_plan_t *);

typedef struct {
    closure_surface_check_fn load_stored;
    closure_surface_check_fn load_doc_links;
    closure_surface_check_fn index_rows;
    closure_surface_check_fn probe;
    closure_surface_check_fn partition_targets;
    void (*release_row_index)(closure_surface_plan_t *);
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

static const char *closure_surface_index_rows(closure_surface_plan_t *state) {
    closure_plan_run_t *run = state->run;
    state->rows_by_path = cbm_ht_create((size_t)run->plan->stored_count * PAIR_LEN);
    if (!state->rows_by_path) {
        return "alloc";
    }
    for (int i = 0; i < run->plan->stored_count; i++) {
        cbm_ht_set(state->rows_by_path, run->plan->stored_rows[i].rel_path,
                   &run->plan->stored_rows[i]);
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
    int probe_rc = run->n_changed > 0
                       ? closure_probe_surfaces(run->pipeline, run->project, run->probe_files,
                                                run->n_changed, &run->probe_rows, &run->probe_count)
                       : 0;
    if (probe_rc != 0) {
        if (probe_rc == CBM_PIPELINE_ABORT_PRESERVE_DB) {
            run->plan->fatal_rc = probe_rc;
        }
        return "probe_failed";
    }
    return NULL;
}

static const char *closure_surface_partition_targets(closure_surface_plan_t *state) {
    closure_plan_run_t *run = state->run;
    /* Validate Python namespace metadata before any hash cutoff or dependent
     * query. Python changes require a full rebuild; other surface changes and
     * deletions seed the dependent query. */
    /* dep_targets, then the body-edited files (body_targets) in the same block */
    state->dep_targets = (const char **)calloc(
        (size_t)(run->n_changed + run->n_deleted + run->n_changed), sizeof(char *));
    if (!state->dep_targets) {
        return "alloc";
    }
    state->body_targets = state->dep_targets + run->n_changed + run->n_deleted;
    const char *why = NULL;
    for (int i = 0; i < run->n_changed && !why; i++) {
        const cbm_lsp_surface_row_t *stored_row =
            cbm_ht_get(state->rows_by_path, run->changed_paths[i]);
        const cbm_lsp_surface_row_t *fresh_row = NULL;
        for (int j = 0; j < run->probe_count; j++) {
            if (strcmp(run->probe_rows[j].rel_path, run->changed_paths[i]) == 0) {
                fresh_row = &run->probe_rows[j];
                break;
            }
        }
        if (!stored_row || !fresh_row) {
            why = "missing_surface_row";
            break;
        }
        why = closure_python_namespace_decline(stored_row->defs_json, fresh_row->defs_json);
        if (why) {
            break;
        }
        if (strcmp(stored_row->surface_sha, fresh_row->surface_sha) == 0) {
            /* body edit: the file re-resolves, and of the others only the
             * documents bound to its lines (below) */
            state->body_targets[state->body_target_count++] = run->changed_paths[i];
            continue;
        }
        bool added = false;
        if (surface_added_names(stored_row->defs_json, fresh_row->defs_json, &added) != 0 ||
            added) {
            why = "added_definition_names";
        } else if (!doc_scope_repairable(stored_row->defs_json, fresh_row->defs_json,
                                         run->removed_names)) {
            why = "doc_scope_changed";
        } else {
            run->n_surface_changed++;
            state->dep_targets[state->dep_target_count++] = run->changed_paths[i];
        }
    }
    /* A deleted file takes its declarations along. */
    for (int i = 0; i < run->n_deleted && !why; i++) {
        const cbm_lsp_surface_row_t *gone =
            cbm_ht_get(state->rows_by_path, run->changed_paths[run->n_changed + i]);
        why = closure_python_namespace_decline(gone ? gone->defs_json : NULL, NULL);
        if (why) {
            break;
        }
        state->dep_targets[state->dep_target_count++] = run->changed_paths[run->n_changed + i];
        if (gone && !doc_scope_repairable(gone->defs_json, NULL, run->removed_names)) {
            state->gone_scope_changed = true;
        }
    }
    return why;
}

static void closure_surface_release_row_index(closure_surface_plan_t *state) {
    cbm_ht_free(state->rows_by_path);
}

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

#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
static const char *closure_plan_probe_surfaces_and_dependents_c(closure_plan_run_t *run) {
    /* Load the previous generation's surfaces and probe the changed files'
     * fresh ones. Missing rows fail closed. */
    if (cbm_store_get_lsp_surfaces(run->store, run->project, &run->plan->stored_rows,
                                   &run->plan->stored_count) != CBM_STORE_OK ||
        run->plan->stored_count == 0) {
        return "no_surface_rows";
    }
    /* The previous doc_link_unresolved rows: carried forward by the repair.
     * A generation without them, or one whose doc-link layer failed, cannot
     * be repaired file by file. */
    {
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
    }
    CBMHashTable *rows_by_path = cbm_ht_create((size_t)run->plan->stored_count * PAIR_LEN);
    if (!rows_by_path) {
        return "alloc";
    }
    for (int i = 0; i < run->plan->stored_count; i++) {
        cbm_ht_set(rows_by_path, run->plan->stored_rows[i].rel_path, &run->plan->stored_rows[i]);
    }

    run->probe_files = (cbm_file_info_t *)calloc((size_t)(run->n_changed ? run->n_changed : 1),
                                                 sizeof(cbm_file_info_t));
    if (!run->probe_files) {
        cbm_ht_free(rows_by_path);
        return "alloc";
    }
    for (int i = 0; i < run->n_changed; i++) {
        cbm_file_info_t *info = cbm_ht_get(run->files_by_path, run->changed_paths[i]);
        if (!info) {
            cbm_ht_free(rows_by_path);
            return "changed_not_discovered";
        }
        run->probe_files[i] = *info;
    }
    int probe_rc = run->n_changed > 0
                       ? closure_probe_surfaces(run->pipeline, run->project, run->probe_files,
                                                run->n_changed, &run->probe_rows, &run->probe_count)
                       : 0;
    if (probe_rc != 0) {
        cbm_ht_free(rows_by_path);
        if (probe_rc == CBM_PIPELINE_ABORT_PRESERVE_DB) {
            run->plan->fatal_rc = probe_rc;
        }
        return "probe_failed";
    }

    /* Validate Python namespace metadata before any hash cutoff or dependent
     * query. Python changes require a full rebuild; other surface changes and
     * deletions seed the dependent query. */
    /* dep_targets, then the body-edited files (body_targets) in the same block */
    const char **dep_targets = (const char **)calloc(
        (size_t)(run->n_changed + run->n_deleted + run->n_changed), sizeof(char *));
    if (!dep_targets) {
        cbm_ht_free(rows_by_path);
        return "alloc";
    }
    const char **body_targets = dep_targets + run->n_changed + run->n_deleted;
    int body_target_count = 0;
    int dep_target_count = 0;
    /* The first file that declines the closure stops both loops; the one exit
     * below releases dep_targets and the row index for every reason. */
    const char *why = NULL;
    for (int i = 0; i < run->n_changed && !why; i++) {
        const cbm_lsp_surface_row_t *stored_row = cbm_ht_get(rows_by_path, run->changed_paths[i]);
        const cbm_lsp_surface_row_t *fresh_row = NULL;
        for (int j = 0; j < run->probe_count; j++) {
            if (strcmp(run->probe_rows[j].rel_path, run->changed_paths[i]) == 0) {
                fresh_row = &run->probe_rows[j];
                break;
            }
        }
        if (!stored_row || !fresh_row) {
            why = "missing_surface_row";
            break;
        }
        why = closure_python_namespace_decline(stored_row->defs_json, fresh_row->defs_json);
        if (why) {
            break;
        }
        if (strcmp(stored_row->surface_sha, fresh_row->surface_sha) == 0) {
            /* body edit: the file re-resolves, and of the others only the
             * documents bound to its lines (below) */
            body_targets[body_target_count++] = run->changed_paths[i];
            continue;
        }
        bool added = false;
        if (surface_added_names(stored_row->defs_json, fresh_row->defs_json, &added) != 0 ||
            added) {
            why = "added_definition_names";
        } else if (!doc_scope_repairable(stored_row->defs_json, fresh_row->defs_json,
                                         run->removed_names)) {
            why = "doc_scope_changed";
        } else {
            run->n_surface_changed++;
            dep_targets[dep_target_count++] = run->changed_paths[i];
        }
    }
    bool gone_scope_changed = false; /* a deleted file takes its declarations along */
    for (int i = 0; i < run->n_deleted && !why; i++) {
        const cbm_lsp_surface_row_t *gone =
            cbm_ht_get(rows_by_path, run->changed_paths[run->n_changed + i]);
        why = closure_python_namespace_decline(gone ? gone->defs_json : NULL, NULL);
        if (why) {
            break;
        }
        dep_targets[dep_target_count++] = run->changed_paths[run->n_changed + i];
        if (gone && !doc_scope_repairable(gone->defs_json, NULL, run->removed_names)) {
            gone_scope_changed = true;
        }
    }
    cbm_ht_free(rows_by_path);

    /* A body edit keeps a file's names but moves its lines: a document that
     * bound a reference by lines (`file#L3-L9`, :lines:) would keep a stale
     * target, so the documents with edges into a body-edited file re-resolve
     * too (added to the closure below). */
    bool dep_failed =
        !why &&
        ((dep_target_count > 0 &&
          cbm_store_get_dependent_files(run->store, run->project, dep_targets, dep_target_count,
                                        &run->dependents, &run->dependent_count) != CBM_STORE_OK) ||
         (body_target_count > 0 &&
          cbm_store_get_dependent_files(run->store, run->project, body_targets, body_target_count,
                                        &run->line_docs, &run->line_doc_count) != CBM_STORE_OK));
    free(dep_targets); /* body_targets with it */
    if (why) {
        return why;
    }
    if (dep_failed) {
        return "dependent_query_failed";
    }
    if (gone_scope_changed) {
        return "doc_scope_changed";
    }
    return NULL;
}
#endif

static const char *closure_plan_probe_surfaces_and_dependents(closure_plan_run_t *run) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (getenv("CBM_TEST_CLOSURE_PLAN_SURFACES_C")) {
        cbm_log_info("incremental.closure_surface_plan", "implementation", "c");
        return closure_plan_probe_surfaces_and_dependents_c(run);
    }
    cbm_log_info("incremental.closure_surface_plan", "implementation", "rust");
#endif
    static const closure_surface_ops_t ops = {
        .load_stored = closure_surface_load_stored,
        .load_doc_links = closure_surface_load_doc_links,
        .index_rows = closure_surface_index_rows,
        .probe = closure_surface_probe,
        .partition_targets = closure_surface_partition_targets,
        .release_row_index = closure_surface_release_row_index,
        .query_dependents = closure_surface_query_dependents,
        .release_targets = closure_surface_release_targets,
        .deleted_doc_scope_changed = closure_surface_deleted_doc_scope_changed,
    };
    closure_surface_plan_t state = {.run = run};
    return mori_closure_probe_surfaces_and_dependents(&state, &ops);
}

static const char *closure_plan_check_ansible_dependents(closure_plan_run_t *run) {
    return closure_ansible_dependent_decline(run->store, run->project, run->dependents,
                                             run->dependent_count);
}

static const char *closure_plan_expand_members(closure_plan_run_t *run) {
    /* Closure = changed ∪ dependents. Every member must be in the current
     * discovery (a dependent outside it cannot be re-resolved). */
    for (int i = 0; i < run->n_changed; i++) {
        if (!cbm_ht_get(run->closure_set, run->changed_paths[i])) {
            cbm_ht_set(run->closure_set, run->changed_paths[i], run->changed_paths[i]);
        }
    }
    for (int i = 0; i < run->dependent_count; i++) {
        if (!cbm_ht_get(run->files_by_path, run->dependents[i])) {
            return "dependent_not_discovered";
        }
        if (!cbm_ht_get(run->closure_set, run->dependents[i])) {
            cbm_ht_set(run->closure_set, run->dependents[i], run->dependents[i]);
        }
    }
    const char *decline = closure_add_variant_partners(
        run->store, run->project, run->closure_set, run->files_by_path, run->changed_paths,
        run->n_changed + run->n_deleted, run->n_changed, run->dependents, run->dependent_count);
    if (decline) {
        return decline;
    }
    /* the documents bound to a body-edited file's lines; code files stay out:
     * their references bind names, which a body edit keeps */
    for (int i = 0; i < run->line_doc_count; i++) {
        const cbm_file_info_t *info = cbm_ht_get(run->files_by_path, run->line_docs[i]);
        if (info && cbm_doclinks_binds_lines(info->language) &&
            !cbm_ht_get(run->closure_set, run->line_docs[i])) {
            cbm_ht_set(run->closure_set, run->line_docs[i], run->line_docs[i]);
            run->n_row_dependents++;
        }
    }
    /* Files whose unresolved doc-link references name something a changed or
     * deleted file no longer declares re-resolve too, and so do the files
     * whose unresolved `path::member` rows name a changed or deleted file. */
    doc_row_name_dependents(run->plan->doc_rows, run->plan->doc_row_count, run->removed_names,
                            run->row_deps);
    doc_row_member_dependents(run->plan->doc_rows, run->plan->doc_row_count, run->changed_paths,
                              run->n_changed + run->n_deleted, run->row_deps);
    {
        row_dep_walk_t walk = {
            .closure = run->closure_set, .files = run->files_by_path, .added = 0};
        cbm_ht_foreach(run->row_deps, row_dep_visitor, &walk);
        run->n_row_dependents = walk.added;
    }
    return NULL;
}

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

static int closure_plan_finish(closure_plan_run_t *run, const char *decline) {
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
    surface_name_set_free(run->removed_names);
    if (decline) {
        cbm_log_info("incremental.closure_decline", "reason", decline, "elapsed_ms",
                     itoa_buf((int)elapsed_ms(run->started)));
        cbm_store_free_lsp_surfaces(run->plan->stored_rows, run->plan->stored_count);
        int fatal_rc = run->plan->fatal_rc;
        cbm_store_free_doc_links(run->plan->doc_rows, run->plan->doc_row_count);
        memset(run->plan, 0, sizeof(*run->plan));
        run->plan->fatal_rc = fatal_rc;
        return 0;
    }
    return 1;
}

#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
static int closure_try_plan_c(cbm_pipeline_t *p, cbm_store_t *store, const char *project,
                            cbm_file_info_t *files, int file_count, const cbm_file_hash_t *stored,
                            int stored_count, const cbm_file_hash_t *fresh, int fresh_count,
                            closure_plan_t *plan) {
    memset(plan, 0, sizeof(*plan));
    struct timespec t;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    const char *decline = NULL;

    /* Index the discovery list by rel_path. */
    CBMHashTable *files_by_path = cbm_ht_create((size_t)file_count * PAIR_LEN + CBM_SZ_64);
    CBMHashTable *closure_set = cbm_ht_create(CBM_SZ_64);
    char **changed_paths = NULL;
    char **dependents = NULL;
    int dependent_count = 0;
    /* body-edited files (surface unchanged) and the documents bound to their
     * lines, which re-resolve with them */
    const char **body_targets = NULL;
    int body_target_count = 0;
    char **line_docs = NULL;
    int line_doc_count = 0;
    cbm_lsp_surface_row_t *probe_rows = NULL;
    int probe_count = 0;
    cbm_file_info_t *probe_files = NULL;
    cbm_path_alias_collection_t *plan_aliases = NULL;
    int n_changed = 0;
    int n_deleted = 0;
    int n_row_dependents = 0;
    /* names a changed or deleted file no longer declares (doc-link rows) */
    CBMHashTable *removed_names = cbm_ht_create(CBM_SZ_64);
    CBMHashTable *row_deps = cbm_ht_create(CBM_SZ_64);
    if (!files_by_path || !closure_set || !removed_names || !row_deps) {
        decline = "alloc";
        goto done;
    }
    for (int i = 0; i < file_count; i++) {
        cbm_ht_set(files_by_path, files[i].rel_path, &files[i]);
    }
    changed_paths = calloc((size_t)fresh_count + (size_t)stored_count, sizeof(*changed_paths));
    if (!changed_paths) {
        decline = "alloc";
        goto done;
    }
    plan_aliases = cbm_load_path_aliases_excluded(cbm_pipeline_repo_path(p), NULL, 0);
    closure_manifest_context_t manifest_context = {
        .files_by_path = files_by_path,
        .closure_set = closure_set,
        .files = files,
        .file_count = file_count,
        .aliases = plan_aliases,
    };
    closure_manifest_delta_t delta = {
        .stored = stored,
        .fresh = fresh,
        .semantic_input_prefix = CBM_SEMANTIC_INPUT_PREFIX,
        .paths = changed_paths,
        .stored_count = stored_count,
        .fresh_count = fresh_count,
    };
    decline = mori_closure_classify_manifest(&delta, &manifest_context, closure_manifest_discovered,
                                            closure_manifest_seed_alias);
    cbm_log_info("incremental.closure_manifest", "implementation", "rust", "outcome",
                 decline ? decline : "classified");
    if (decline) {
        goto done;
    }
    n_changed = delta.changed_count;
    n_deleted = delta.deleted_count;
    /* A doc-link scope input scopes files other than itself and has no scope
     * blob the surface comparison below could judge. */
    for (int i = 0; i < n_changed + n_deleted; i++) {
        if (cbm_doclinks_is_scope_input(changed_paths[i])) {
            decline = "doc_scope_input_changed";
            goto done;
        }
    }
    decline = closure_k8s_decline(store, project, cbm_pipeline_repo_path(p), changed_paths,
                                  n_changed, n_deleted);
    if (decline) {
        goto done;
    }
    decline = closure_terraform_decline(changed_paths, n_changed + n_deleted);
    if (decline) {
        goto done;
    }
    decline = closure_graphql_decline(store, project, cbm_pipeline_repo_path(p), changed_paths,
                                      n_changed + n_deleted, stored, stored_count, files,
                                      file_count);
    if (decline) {
        goto done;
    }
    decline = closure_ansible_decline(store, project, cbm_pipeline_repo_path(p), changed_paths,
                                      n_changed, n_deleted);
    if (decline) {
        goto done;
    }
    decline =
        closure_stem_mark_decline(project, files, file_count, changed_paths + n_changed, n_deleted);
    if (decline) {
        goto done;
    }
    decline = closure_envjoin_decline(store, project, changed_paths, n_changed, n_deleted);
    if (decline) {
        goto done;
    }

    /* Load the previous generation's surfaces and probe the changed files'
     * fresh ones. Missing rows fail closed. */
    if (cbm_store_get_lsp_surfaces(store, project, &plan->stored_rows, &plan->stored_count) !=
            CBM_STORE_OK ||
        plan->stored_count == 0) {
        decline = "no_surface_rows";
        goto done;
    }
    /* The previous doc_link_unresolved rows: carried forward by the repair.
     * A generation without them, or one whose doc-link layer failed, cannot
     * be repaired file by file. */
    {
        bool doc_present = false;
        if (cbm_store_doc_links_get(store, project, &plan->doc_rows, &plan->doc_row_count,
                                    &doc_present) != CBM_STORE_OK) {
            decline = "doc_links_read_failed";
            goto done;
        }
        if (!doc_present) {
            decline = "doc_links_missing";
            goto done;
        }
        for (int i = 0; i < plan->doc_row_count; i++) {
            if (!plan->doc_rows[i].rel_path || !plan->doc_rows[i].rel_path[0]) {
                decline = "doc_links_error";
                goto done;
            }
        }
    }
    CBMHashTable *rows_by_path = cbm_ht_create((size_t)plan->stored_count * PAIR_LEN);
    if (!rows_by_path) {
        decline = "alloc";
        goto done;
    }
    for (int i = 0; i < plan->stored_count; i++) {
        cbm_ht_set(rows_by_path, plan->stored_rows[i].rel_path, &plan->stored_rows[i]);
    }

    probe_files =
        (cbm_file_info_t *)calloc((size_t)(n_changed ? n_changed : 1), sizeof(cbm_file_info_t));
    if (!probe_files) {
        cbm_ht_free(rows_by_path);
        decline = "alloc";
        goto done;
    }
    for (int i = 0; i < n_changed; i++) {
        cbm_file_info_t *info = cbm_ht_get(files_by_path, changed_paths[i]);
        if (!info) {
            cbm_ht_free(rows_by_path);
            decline = "changed_not_discovered";
            goto done;
        }
        probe_files[i] = *info;
    }
    int probe_rc = n_changed > 0 ? closure_probe_surfaces(p, project, probe_files, n_changed,
                                                          &probe_rows, &probe_count)
                                 : 0;
    if (probe_rc != 0) {
        cbm_ht_free(rows_by_path);
        if (probe_rc == CBM_PIPELINE_ABORT_PRESERVE_DB) {
            plan->fatal_rc = probe_rc;
        }
        decline = "probe_failed";
        goto done;
    }

    /* Validate Python namespace metadata before any hash cutoff or dependent
     * query. Python changes require a full rebuild; other surface changes and
     * deletions seed the dependent query. */
    int n_surface_changed = 0;
    /* dep_targets, then the body-edited files (body_targets) in the same block */
    const char **dep_targets =
        (const char **)calloc((size_t)(n_changed + n_deleted + n_changed), sizeof(char *));
    if (!dep_targets) {
        cbm_ht_free(rows_by_path);
        decline = "alloc";
        goto done;
    }
    body_targets = dep_targets + n_changed + n_deleted;
    int dep_target_count = 0;
    /* The first file that declines the closure stops both loops; the one exit
     * below releases dep_targets and the row index for every reason. */
    const char *why = NULL;
    for (int i = 0; i < n_changed && !why; i++) {
        const cbm_lsp_surface_row_t *stored_row = cbm_ht_get(rows_by_path, changed_paths[i]);
        const cbm_lsp_surface_row_t *fresh_row = NULL;
        for (int j = 0; j < probe_count; j++) {
            if (strcmp(probe_rows[j].rel_path, changed_paths[i]) == 0) {
                fresh_row = &probe_rows[j];
                break;
            }
        }
        if (!stored_row || !fresh_row) {
            why = "missing_surface_row";
            break;
        }
        why = closure_python_namespace_decline(stored_row->defs_json, fresh_row->defs_json);
        if (why) {
            break;
        }
        if (strcmp(stored_row->surface_sha, fresh_row->surface_sha) == 0) {
            /* body edit: the file re-resolves, and of the others only the
             * documents bound to its lines (below) */
            body_targets[body_target_count++] = changed_paths[i];
            continue;
        }
        bool added = false;
        if (surface_added_names(stored_row->defs_json, fresh_row->defs_json, &added) != 0 ||
            added) {
            why = "added_definition_names";
        } else if (!doc_scope_repairable(stored_row->defs_json, fresh_row->defs_json,
                                         removed_names)) {
            why = "doc_scope_changed";
        } else {
            n_surface_changed++;
            dep_targets[dep_target_count++] = changed_paths[i];
        }
    }
    bool gone_scope_changed = false; /* a deleted file takes its declarations along */
    for (int i = 0; i < n_deleted && !why; i++) {
        const cbm_lsp_surface_row_t *gone = cbm_ht_get(rows_by_path, changed_paths[n_changed + i]);
        why = closure_python_namespace_decline(gone ? gone->defs_json : NULL, NULL);
        if (why) {
            break;
        }
        dep_targets[dep_target_count++] = changed_paths[n_changed + i];
        if (gone && !doc_scope_repairable(gone->defs_json, NULL, removed_names)) {
            gone_scope_changed = true;
        }
    }
    cbm_ht_free(rows_by_path);

    /* A body edit keeps a file's names but moves its lines: a document that
     * bound a reference by lines (`file#L3-L9`, :lines:) would keep a stale
     * target, so the documents with edges into a body-edited file re-resolve
     * too (added to the closure below). */
    bool dep_failed =
        !why && ((dep_target_count > 0 &&
                  cbm_store_get_dependent_files(store, project, dep_targets, dep_target_count,
                                                &dependents, &dependent_count) != CBM_STORE_OK) ||
                 (body_target_count > 0 &&
                  cbm_store_get_dependent_files(store, project, body_targets, body_target_count,
                                                &line_docs, &line_doc_count) != CBM_STORE_OK));
    free(dep_targets); /* body_targets with it */
    body_targets = NULL;
    if (why) {
        decline = why;
        goto done;
    }
    if (dep_failed) {
        decline = "dependent_query_failed";
        goto done;
    }
    if (gone_scope_changed) {
        decline = "doc_scope_changed";
        goto done;
    }
    decline = closure_ansible_dependent_decline(store, project, dependents, dependent_count);
    if (decline) {
        goto done;
    }

    /* Closure = changed ∪ dependents. Every member must be in the current
     * discovery (a dependent outside it cannot be re-resolved). */
    for (int i = 0; i < n_changed; i++) {
        if (!cbm_ht_get(closure_set, changed_paths[i])) {
            cbm_ht_set(closure_set, changed_paths[i], changed_paths[i]);
        }
    }
    for (int i = 0; i < dependent_count; i++) {
        if (!cbm_ht_get(files_by_path, dependents[i])) {
            decline = "dependent_not_discovered";
            goto done;
        }
        if (!cbm_ht_get(closure_set, dependents[i])) {
            cbm_ht_set(closure_set, dependents[i], dependents[i]);
        }
    }
    decline =
        closure_add_variant_partners(store, project, closure_set, files_by_path, changed_paths,
                                     n_changed + n_deleted, n_changed, dependents, dependent_count);
    if (decline) {
        goto done;
    }
    /* the documents bound to a body-edited file's lines; code files stay out:
     * their references bind names, which a body edit keeps */
    for (int i = 0; i < line_doc_count; i++) {
        const cbm_file_info_t *info = cbm_ht_get(files_by_path, line_docs[i]);
        if (info && cbm_doclinks_binds_lines(info->language) &&
            !cbm_ht_get(closure_set, line_docs[i])) {
            cbm_ht_set(closure_set, line_docs[i], line_docs[i]);
            n_row_dependents++;
        }
    }
    /* Files whose unresolved doc-link references name something a changed or
     * deleted file no longer declares re-resolve too, and so do the files
     * whose unresolved `path::member` rows name a changed or deleted file. */
    doc_row_name_dependents(plan->doc_rows, plan->doc_row_count, removed_names, row_deps);
    doc_row_member_dependents(plan->doc_rows, plan->doc_row_count, changed_paths,
                              n_changed + n_deleted, row_deps);
    {
        row_dep_walk_t walk = {.closure = closure_set, .files = files_by_path, .added = 0};
        cbm_ht_foreach(row_deps, row_dep_visitor, &walk);
        n_row_dependents = walk.added;
    }
    /* closure_count == 0 is legitimate: a deleted-only delta with no
     * dependents has nothing to re-parse, but the purge itself still needs
     * the executor. */
    int closure_count = (int)cbm_ht_count(closure_set);
    if (closure_count > CLOSURE_BUDGET_FLOOR_FILES &&
        closure_count * 100 > file_count * CLOSURE_BUDGET_PERCENT) {
        decline = "budget_exceeded";
        goto done;
    }

    plan->files = (cbm_file_info_t *)calloc((size_t)(closure_count ? closure_count : 1),
                                            sizeof(cbm_file_info_t));
    if (!plan->files) {
        decline = "alloc";
        goto done;
    }
    plan->count = 0;
    for (int i = 0; i < file_count; i++) {
        if (cbm_ht_get(closure_set, files[i].rel_path)) {
            plan->files[plan->count++] = files[i];
        }
    }
    decline = closure_graphql_decline_plan(store, project, cbm_pipeline_repo_path(p), plan, stored,
                                           stored_count, files, file_count);
    if (decline) {
        goto done;
    }
    plan->n_changed = n_changed;
    plan->n_dependents = dependent_count;
    /* Two calls, not one: itoa_buf recycles a four-slot ring, so six
     * conversions in a single call print two corrupted fields (observed:
     * surface_changed reporting the elapsed-ms value at kernel scale). */
    cbm_log_info("incremental.closure_plan", "changed", itoa_buf(n_changed), "surface_changed",
                 itoa_buf(n_surface_changed), "deleted", itoa_buf(n_deleted), "dependents",
                 itoa_buf(dependent_count));
    cbm_log_info("incremental.closure_plan_done", "closure", itoa_buf(plan->count),
                 "doc_link_dependents", itoa_buf(n_row_dependents), "elapsed_ms",
                 itoa_buf((int)elapsed_ms(t)));

done:
    cbm_path_alias_collection_free(plan_aliases);
    free(probe_files);
    cbm_store_free_lsp_surfaces(probe_rows, probe_count);
    cbm_store_free_dependent_files(dependents, dependent_count);
    cbm_store_free_dependent_files(line_docs, line_doc_count);
    free(changed_paths);
    cbm_ht_free(files_by_path);
    cbm_ht_free(closure_set);
    cbm_ht_free(row_deps); /* keys borrowed from plan->doc_rows */
    surface_name_set_free(removed_names);
    if (decline) {
        cbm_log_info("incremental.closure_decline", "reason", decline, "elapsed_ms",
                     itoa_buf((int)elapsed_ms(t)));
        cbm_store_free_lsp_surfaces(plan->stored_rows, plan->stored_count);
        int fatal_rc = plan->fatal_rc;
        cbm_store_free_doc_links(plan->doc_rows, plan->doc_row_count);
        memset(plan, 0, sizeof(*plan));
        plan->fatal_rc = fatal_rc;
        return 0;
    }
    return 1;
}
#endif

/* Build a repair plan without mutating the stored generation. Returns 1
 * on success or 0 with a logged decline and any fatal status in *plan. */
static int closure_try_plan(cbm_pipeline_t *p, cbm_store_t *store, const char *project,
                            cbm_file_info_t *files, int file_count, const cbm_file_hash_t *stored,
                            int stored_count, const cbm_file_hash_t *fresh, int fresh_count,
                            closure_plan_t *plan) {
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
    if (getenv("CBM_TEST_CLOSURE_PLAN_C")) {
        return closure_try_plan_c(p, store, project, files, file_count, stored, stored_count, fresh,
                                  fresh_count, plan);
    }
#endif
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
        .check_ansible_dependents = closure_plan_check_ansible_dependents,
        .expand_members = closure_plan_expand_members,
        .member_count = closure_plan_member_count,
        .materialize = closure_plan_materialize,
        .check_graphql_plan = closure_plan_check_graphql_plan,
        .finish = closure_plan_finish,
    };
    return mori_closure_plan(&run, &ops, file_count);
}

static bool incremental_metadata_current(int meta_rc, const cbm_coverage_meta_t *meta,
                                         const char *mode_name) {
    return meta_rc == CBM_STORE_OK && meta->coverage_version == CBM_SEMANTIC_INDEX_VERSION &&
           meta->unresolved_calls_complete && meta->hash_records_complete && meta->index_mode &&
           strcmp(meta->index_mode, mode_name) == 0;
}

static bool incremental_retained_capture_complete(cbm_store_t *store, const char *project) {
    cbm_coverage_meta_t meta = {0};
    bool complete = cbm_store_coverage_meta_get(store, project, &meta) == CBM_STORE_OK &&
                    meta.coverage_version >= CBM_UNRESOLVED_CALL_COVERAGE_VERSION &&
                    meta.unresolved_calls_complete;
    cbm_store_coverage_meta_clear(&meta);
    return complete;
}

static bool incremental_coverage_rows_available(int count, const cbm_coverage_row_t *rows) {
    return count == 0 || rows != NULL;
}

static bool incremental_capture_complete(bool rows_available, bool run_complete,
                                         bool retained_complete) {
    return rows_available && run_complete && retained_complete;
}

typedef struct {
    const char *const *purge_paths;
    int purge_count;
    const cbm_lsp_surface_row_t *fresh_rows;
    int fresh_count;
    const cbm_pipeline_generation_t *generation;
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

static bool closure_publish_cancelled(cbm_pipeline_t *p) {
    return atomic_load(cbm_pipeline_cancelled_ptr(p)) != 0;
}

static int closure_install_stage(const closure_publish_t *run, char *stage,
                                 const cbm_file_hash_t *manifest, int count) {
    struct timespec t;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    cbm_pipeline_generation_t generation = *run->generation;
    generation.manifest = manifest;
    generation.manifest_count = count;
    int rc = cbm_pipeline_publish_staged(stage, &generation, false, true);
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

    char *stage;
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
    int (*publish)(closure_run_t *);
    void (*finish)(closure_run_t *, int);
} closure_execute_ops_t;

extern int mori_closure_execute(closure_run_t *run, const closure_execute_ops_t *ops);

static bool closure_execute_open_stage(closure_run_t *run) {
    struct timespec t;
    cbm_store_close(run->route_store);
    /* The repair re-extracts files: their Module QNs follow the stem
     * collisions of the whole discovered set, as in a full run. */
    cbm_stem_marks_init(&run->stem_marks, run->project, run->files, run->file_count);
    /* The env join's inputs in the files the repair leaves alone. */
    cbm_arena_init_lazy(&run->envjoin_base.arena, CBM_SZ_4K);
    cbm_arena_init_lazy(&run->decl_arena, CBM_SZ_4K);

    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    if (cbm_delta_stage_clone(run->db_path, &run->stage) != 0) {
        return false;
    }
    cbm_log_info("delta.clone", "elapsed_ms", itoa_buf((int)elapsed_ms(t)));
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    run->staging = cbm_store_open_path(run->stage);
    if (!run->staging) {
        return false;
    }
    cbm_log_info("delta.staging_open", "elapsed_ms", itoa_buf((int)elapsed_ms(t)));
    return true;
}

static bool closure_execute_snapshot_and_purge(closure_run_t *run) {
    struct timespec t;
    /* before the purge drops any of their edges */
    run->decl_count =
        cbm_delta_build_decl_files(run->staging, run->project, &run->decl_arena, &run->decl_files);
    run->decl_count = run->decl_count > 0 ? run->decl_count : 0;
    run->hub_count =
        cbm_delta_image_components(run->staging, run->project, &run->decl_arena, &run->hub_images);
    if (run->hub_count < 0) {
        return false;
    }

    /* Purge set = closure files + deleted files. */
    run->purge_count = run->changed_count + run->deleted_count;
    run->purge_paths =
        (const char **)calloc((size_t)(run->purge_count ? run->purge_count : 1), sizeof(char *));
    if (!run->purge_paths) {
        return false;
    }
    for (int i = 0; i < run->changed_count; i++) {
        run->purge_paths[i] = run->changed_files[i].rel_path;
    }
    for (int i = 0; i < run->deleted_count; i++) {
        run->purge_paths[run->changed_count + i] = run->deleted[i];
    }
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    if (cbm_delta_snapshot_inbound(run->staging, run->project, run->purge_paths, run->purge_count,
                                   &run->snapshot, &run->snapshot_count) != 0) {
        return false;
    }
    if (cbm_delta_purge(run->staging, run->project, run->purge_paths, run->purge_count) != 0) {
        return false;
    }
    cbm_log_info("delta.snapshot_purge", "captured", itoa_buf(run->snapshot_count), "purged_files",
                 itoa_buf(run->purge_count), "elapsed_ms", itoa_buf((int)elapsed_ms(t)));
    return true;
}

static bool closure_execute_rehydrate(closure_run_t *run) {
    struct timespec t;
    /* Small graph: proxies with real ids, then the name registry from them. */
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    run->gbuf = cbm_gbuf_new(run->project, cbm_pipeline_repo_path(run->pipeline));
    if (!run->gbuf) {
        return false;
    }
    run->max_db_id = cbm_delta_preseed(run->staging, run->project, run->gbuf);
    if (run->max_db_id < 0 ||
        cbm_delta_envjoin_base(run->staging, run->project, &run->envjoin_base) != 0) {
        return false;
    }
    run->registry = cbm_registry_new();
    if (!run->registry) {
        return false;
    }
    registry_seed_from_gbuf(run->registry, run->gbuf, run->project, run->files, run->file_count);
    cbm_log_info("delta.preseed_done", "registry", itoa_buf(cbm_registry_size(run->registry)),
                 "elapsed_ms", itoa_buf((int)elapsed_ms(t)));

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
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    {
        /* Eligible rows first (skip everything being re-parsed or deleted),
         * then fan the JSON decode out across workers. */
        const cbm_lsp_surface_row_t **elig = (const cbm_lsp_surface_row_t **)calloc(
            (size_t)(run->plan->stored_count ? run->plan->stored_count : 1), sizeof(*elig));
        if (!elig) {
            return false;
        }
        int elig_count = 0;
        for (int i = 0; i < run->plan->stored_count; i++) {
            const cbm_lsp_surface_row_t *row = &run->plan->stored_rows[i];
            if (!cbm_ht_get(run->stale_surface_set, row->rel_path)) {
                elig[elig_count++] = row;
            }
        }
        int workers = cbm_pipeline_worker_count(run->pipeline);
        if (workers < 1) {
            workers = 1;
        }
        if (workers > elig_count) {
            workers = elig_count ? elig_count : 1;
        }
        CBMLSPDef **row_defs =
            (CBMLSPDef **)calloc((size_t)(elig_count ? elig_count : 1), sizeof(*row_defs));
        int *row_counts = (int *)calloc((size_t)(elig_count ? elig_count : 1), sizeof(int));
        run->cr.rehydrate_arenas = (CBMArena *)calloc((size_t)workers, sizeof(CBMArena));
        cbm_thread_t *threads = (cbm_thread_t *)calloc((size_t)workers, sizeof(cbm_thread_t));
        rehydrate_worker_t *wargs = (rehydrate_worker_t *)calloc((size_t)workers, sizeof(*wargs));
        if (!row_defs || !row_counts || !run->cr.rehydrate_arenas || !threads || !wargs) {
            free(elig);
            free(row_defs);
            free(row_counts);
            free(threads);
            free(wargs);
            return false;
        }
        run->cr.rehydrate_arena_count = workers;
        for (int w = 0; w < workers; w++) {
            cbm_arena_init(&run->cr.rehydrate_arenas[w]);
        }
        int spawned = 0;
        for (int w = 0; w < workers; w++) {
            wargs[w] = (rehydrate_worker_t){.rows = elig,
                                            .row_count = elig_count,
                                            .worker_id = w,
                                            .worker_count = workers,
                                            .arena = &run->cr.rehydrate_arenas[w],
                                            .row_defs = row_defs,
                                            .row_counts = row_counts};
            if (cbm_thread_create(&threads[w], 0, rehydrate_worker, &wargs[w]) != 0) {
                break;
            }
            spawned++;
        }
        for (int w = spawned; w < workers; w++) {
            (void)rehydrate_worker(&wargs[w]);
        }
        for (int w = 0; w < spawned; w++) {
            cbm_thread_join(&threads[w]);
        }
        free(threads);
        free(wargs);
        bool decode_ok = true;
        int64_t total = 0;
        for (int i = 0; i < elig_count; i++) {
            if (row_counts[i] < 0) {
                cbm_log_error("delta.rehydrate_failed", "path", elig[i]->rel_path);
                decode_ok = false;
                break;
            }
            total += row_counts[i];
        }
        if (decode_ok && total > 0) {
            run->cr.base_defs =
                (CBMLSPDef *)cbm_arena_alloc(&run->cr.arena, (size_t)total * sizeof(CBMLSPDef));
            if (!run->cr.base_defs) {
                decode_ok = false;
            } else {
                for (int i = 0; i < elig_count; i++) {
                    if (row_counts[i] > 0) {
                        memcpy(run->cr.base_defs + run->cr.base_def_count, row_defs[i],
                               (size_t)row_counts[i] * sizeof(CBMLSPDef));
                        run->cr.base_def_count += row_counts[i];
                    }
                }
            }
        }
        free(elig);
        free(row_defs);
        free(row_counts);
        if (!decode_ok) {
            return false;
        }
    }
    cbm_log_info("delta.rehydrate", "defs", itoa_buf(run->cr.base_def_count), "elapsed_ms",
                 itoa_buf((int)elapsed_ms(t)));
    return true;
}

static int closure_execute_rebuild(closure_run_t *run) {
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
    cbm_pipeline_ctx_t ctx = {
        .project_name = run->project,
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
    for (int i = 0; i < run->changed_count; i++) {
        char *file_qn =
            cbm_pipeline_fqn_compute(run->project, run->changed_files[i].rel_path, "__file__");
        if (file_qn) {
            const char *rel = run->changed_files[i].rel_path;
            const char *slash = strrchr(rel, '/');
            const char *basename = slash ? slash + SKIP_ONE : rel;
            char props[CBM_SZ_256];
            const char *ext = strrchr(basename, '.');
            snprintf(props, sizeof(props), "{\"extension\":\"%s\"}", ext ? ext : "");
            cbm_gbuf_upsert_node(run->gbuf, "File", basename, file_qn, rel, 0, 0, props);
            free(file_qn);
        }
    }

    cbm_clock_gettime(CLOCK_MONOTONIC, &run->repair_start);
    int phase_rc =
        execute_incremental_files(&ctx, run->changed_files, run->changed_count, &run->cr);
    if (phase_rc == 0) {
        phase_rc = cbm_pipeline_pass_k8s(&ctx, run->changed_files, run->changed_count);
    }
    if (phase_rc == 0) {
        phase_rc = cbm_pipeline_check_cancel(&ctx);
    }
    if (phase_rc == 0) {
        phase_rc = execute_incremental_postpasses(&ctx, run->changed_files, run->changed_count,
                                                  run->project, false);
    }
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
    if (phase_rc != 0) {
        cbm_log_error("delta.err", "phase", "extract_resolve", "rc", itoa_buf(phase_rc));
    }
    return phase_rc;
}

static bool closure_execute_patch(closure_run_t *run) {
    struct timespec t;
    /* A repository split differently (pass_docker.c P4.2b) leaves the
     * references of files not repaired here on the old component Images:
     * only a full rebuild re-points them. */
    if (!incr_image_components_equal(run->gbuf, run->hub_images, run->hub_count,
                                     &run->decl_arena)) {
        cbm_log_info("delta.fallback", "reason", "image_components_changed");
        return false;
    }
    cbm_log_info("delta.repair", "files", itoa_buf(run->changed_count), "elapsed_ms",
                 itoa_buf((int)elapsed_ms(run->repair_start)));

    /* Doc-link rows: the previous rows of every file not re-extracted (or
     * deleted), then this repair's. */
    {
        bool doc_ran = false;
        cbm_pipeline_take_doc_link_rows(run->pipeline, &run->doc_fresh, &run->doc_fresh_count,
                                        &run->doc_failed, &doc_ran);
        run->doc_failed = run->doc_failed || !doc_ran;
        if (cbm_doclinks_merge_rows(run->plan->doc_rows, run->plan->doc_row_count,
                                    run->stale_surface_set, run->doc_fresh, run->doc_fresh_count,
                                    &run->doc_rows, &run->doc_row_count) != 0) {
            cbm_log_error("delta.err", "phase", "doc_link_rows");
            return false;
        }
    }

    /* An Image's build edges (Image -> Dockerfile, pass_docker.c) belong to
     * the skaffold / compose file declaring them, not to either end: the K8s
     * pass just recomputed them from every build file, so they replace the
     * staging set wholesale. So do the env join's edges (envjoin.rs),
     * recomputed from this repair's files and the stored rest. */
    if (cbm_delta_drop_edges_from_label(run->staging, run->project, CBM_BUILD_EDGE_TYPE,
                                        CBM_BUILD_EDGE_SOURCE) < 0 ||
        cbm_delta_drop_edges_from_label(run->staging, run->project, CBM_ENVJOIN_EDGE_TYPE,
                                        CBM_ENVJOIN_EDGE_SOURCE) < 0) {
        return false;
    }
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    if (cbm_delta_patch(run->staging, run->project, run->gbuf, run->max_db_id, run->snapshot,
                        run->snapshot_count) != 0) {
        return false;
    }
    cbm_log_info("delta.patch_done", "elapsed_ms", itoa_buf((int)elapsed_ms(t)));
    /* The proxy buffer holds no edges, so only the patched staging graph can
     * tell a Process node no SPAWNS reaches any more (its last spawner was
     * purged), an Image nothing builds on, builds or runs, or a file-less
     * Route no caller or handler is left on. */
    if (cbm_delta_drop_unreferenced(run->staging, run->project, "Process", SH_PROCESS_EDGES) < 0 ||
        cbm_delta_drop_unreferenced(run->staging, run->project, "Image", DK_IMAGE_EDGES) < 0 ||
        cbm_delta_drop_edgeless(run->staging, run->project, "Route") < 0) {
        return false;
    }

    /* Importance, in SQL, over the now-complete staging graph. This is the
     * FIRST point on this route where the whole project is queryable: the
     * patch has just inserted the repaired files' nodes AND re-linked the
     * snapshotted inbound edges, so in-degree is finally correct. Scoring
     * the proxy buffer would give heavily referenced symbols near-zero scores.
     * A failure here is a delta-route failure: `result` still holds
     * FORCE_FULL_REINDEX, so the run degrades to a correct full rebuild
     * rather than publishing wrong scores. */
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    if (cbm_pipeline_complexity_recompute_store(run->staging, run->project) != 0) {
        cbm_log_error("delta.err", "phase", "complexity_recompute");
        return false;
    }
    cbm_log_info("pass.timing", "pass", "delta_complexity_store", "elapsed_ms",
                 itoa_buf((int)elapsed_ms(t)));

    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    if (cbm_pipeline_importance_recompute_store(run->staging, run->project) != 0) {
        cbm_log_error("delta.err", "phase", "importance_recompute");
        return false;
    }
    cbm_log_info("pass.timing", "pass", "delta_importance_store", "elapsed_ms",
                 itoa_buf((int)elapsed_ms(t)));
    return true;
}

static int closure_execute_publish(closure_run_t *run) {
    int cov_n = 0;
    /* Coverage: previous failure rows for files not re-extracted + this
     * run's fresh entries — same merge the legacy tail performs. */
    cbm_file_error_t *run_errs = NULL;
    int run_err_count = 0;
    cbm_pipeline_get_file_errors(run->pipeline, &run_errs, &run_err_count);
    char **run_excluded = NULL;
    int run_excluded_count = 0;
    cbm_pipeline_get_excluded(run->pipeline, &run_excluded, &run_excluded_count);
    cbm_ignored_file_t *run_ignored = NULL;
    int run_ignored_count = 0;
    int run_ignored_total = 0;
    cbm_pipeline_get_ignored(run->pipeline, &run_ignored, &run_ignored_count, &run_ignored_total);
    cbm_coverage_row_t *run_unresolved = NULL;
    int run_unresolved_count = 0;
    bool unresolved_complete = false;
    cbm_pipeline_get_unresolved_calls(run->pipeline, &run_unresolved, &run_unresolved_count,
                                      &unresolved_complete);
    int cov_cap = run->old_cov_count + run_err_count + run_excluded_count + run_ignored_count +
                  run_unresolved_count;
    bool coverage_rows_available = cov_cap == 0;
    if (cov_cap > 0) {
        run->cov = (cbm_coverage_row_t *)malloc((size_t)cov_cap * sizeof(*run->cov));
        coverage_rows_available = run->cov != NULL;
    }
    if (run->cov) {
        for (int i = 0; i < run->old_cov_count; i++) {
            bool by_design =
                run->old_cov[i].kind && strncmp(run->old_cov[i].kind, "not_indexed", 11) == 0;
            if (!by_design && run->old_cov[i].rel_path &&
                !cbm_ht_get(run->stale_surface_set, run->old_cov[i].rel_path)) {
                run->cov[cov_n++] = run->old_cov[i];
            }
        }
        for (int i = 0; i < run_err_count; i++) {
            run->cov[cov_n].rel_path = run_errs[i].path;
            run->cov[cov_n].kind = run_errs[i].phase;
            run->cov[cov_n].detail = run_errs[i].reason;
            cov_n++;
        }
        for (int i = 0; i < run_unresolved_count; i++) {
            run->cov[cov_n++] = run_unresolved[i];
        }
        for (int i = 0; i < run_excluded_count; i++) {
            run->cov[cov_n].rel_path = run_excluded[i];
            run->cov[cov_n].kind = "not_indexed_dir";
            run->cov[cov_n].detail = "excluded subtree";
            cov_n++;
        }
        for (int i = 0; i < run_ignored_count; i++) {
            run->cov[cov_n].rel_path = run_ignored[i].rel_path;
            run->cov[cov_n].kind = "not_indexed_file";
            run->cov[cov_n].detail = run_ignored[i].reason;
            cov_n++;
        }
    }

    cbm_pipeline_generation_t generation = {
        .gbuf = NULL,
        .final_db_path = run->db_path,
        .project = run->project,
        .cancelled = cbm_pipeline_cancelled_ptr(run->pipeline),
        .coverage = run->cov,
        .coverage_count = cov_n,
        .coverage_meta =
            {
                .index_mode = incr_mode_name(cbm_pipeline_get_mode(run->pipeline)),
                .recording_status =
                    !coverage_rows_available
                        ? "unavailable"
                        : (run_ignored_total > run_ignored_count ? "truncated" : "complete"),
                .ignored_files_stored = run_ignored_count,
                .ignored_files_total = run_ignored_total,
                .coverage_version = CBM_SEMANTIC_INDEX_VERSION,
                .hash_records_complete = true,
                .unresolved_calls_complete =
                    incremental_capture_complete(coverage_rows_available, unresolved_complete,
                                                 run->retained_unresolved_complete),
                .indexed_checkout_sha = cbm_pipeline_indexed_checkout_sha(run->pipeline),
            },
        .surface_rows = NULL,
        .surface_row_count = 0,
        .surfaces_in_place = true,
        .doc_link_rows = run->doc_rows,
        .doc_link_row_count = run->doc_row_count,
        .doc_links_failed = run->doc_failed,
        /* The clone keeps the previous rows; with doc_candidates off they
         * are replaced by none, so turning it off leaves no stale rows. */
        .doc_candidates_in_place = cbm_pipeline_doc_candidates_enabled(run->pipeline),
    };
    const closure_publish_t publish = {
        .purge_paths = run->purge_paths,
        .purge_count = run->purge_count,
        .fresh_rows = run->cr.fresh_rows,
        .fresh_count = run->cr.fresh_count,
        .generation = &generation,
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
    if (run->staging) {
        cbm_store_close(run->staging);
    }
    if (run->stage) {
        cbm_pipeline_discard_stage(run->stage);
        free(run->stage);
    }
    if (result == CBM_PIPELINE_FORCE_FULL_REINDEX) {
        cbm_log_warn("delta.fallback", "reason", "delta_failed_full_rebuild");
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
        cbm_arena_destroy(&run->cr.arena);
    }
    free(run->cov);
    free(run->purge_paths);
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
        .publish = closure_execute_publish,
        .finish = closure_execute_finish,
    };
    return mori_closure_execute(&run, &ops);
}

/* ── Incremental pipeline entry point ────────────────────────────── */

/* The stored generation's doc-link layer is usable: its doc_link_unresolved
 * table exists and records no failure of the layer. */
static bool incr_doc_links_current(cbm_store_t *store, const char *project) {
    cbm_doc_link_reason_count_t *reasons = NULL;
    int reason_count = 0;
    cbm_doc_link_row_t *samples = NULL;
    int sample_count = 0;
    bool present = false;
    bool current = cbm_store_doc_links_summary(store, project, &reasons, &reason_count, &samples,
                                               &sample_count, 0, &present) == CBM_STORE_OK &&
                   present;
    for (int i = 0; current && i < reason_count; i++) {
        current = strcmp(reasons[i].reason, "error") != 0;
    }
    cbm_store_free_doc_link_reasons(reasons, reason_count);
    cbm_store_free_doc_links(samples, sample_count);
    return current;
}

/* The exact no-op test: the stored generation's metadata is current for this
 * mode, its doc-link layer is usable, and its recorded semantic manifest
 * equals the baseline byte for byte. Read-only. The two out flags report the
 * halves the staged route also needs for its own routing. */
static bool incr_generation_exact(cbm_pipeline_t *p, cbm_store_t *store, const char *project,
                                  const cbm_file_hash_t *stored, int stored_count,
                                  const cbm_file_hash_t *baseline_manifest, int baseline_count,
                                  bool *metadata_current_out, bool *doc_links_current_out) {
    cbm_coverage_meta_t meta = {0};
    int meta_rc = cbm_store_coverage_meta_get(store, project, &meta);
    const char *mode_name = incr_mode_name(cbm_pipeline_get_mode(p));
    bool metadata_current = incremental_metadata_current(meta_rc, &meta, mode_name);
    /* A generation whose doc-link layer is missing or failed is not
     * current even with identical inputs: index_status tells the user to
     * re-run, and the re-run has to rebuild. */
    bool doc_links_current = metadata_current && incr_doc_links_current(store, project);
    bool exact = false;
    if (doc_links_current) {
        exact = cbm_pipeline_semantic_manifests_equal(stored, stored_count, baseline_manifest,
                                                      baseline_count);
        cbm_log_info("incremental.manifest_compare", "implementation", "rust");
    }
    cbm_store_coverage_meta_clear(&meta);
    *metadata_current_out = metadata_current;
    *doc_links_current_out = doc_links_current;
    return exact;
}

bool cbm_pipeline_incremental_generation_exact(cbm_pipeline_t *p, cbm_store_t *store,
                                               const cbm_file_hash_t *baseline_manifest,
                                               int baseline_count) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    /* A forced legacy-partial run must reach the staged route that takes
     * the one-shot flag; answering here would consume the run without it. */
    if (atomic_load(&g_incr_test_force_legacy_partial)) {
        return false;
    }
#endif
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
    /* SwiftPM target paths are global resolution inputs. Compare them before
     * allowing a source-only closure repair. */
    proof->metadata_current =
        closure_metadata_current(proof->metadata_current, proof->stored, proof->stored_count,
                                 proof->baseline, proof->baseline_count);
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

int cbm_pipeline_run_incremental(cbm_pipeline_t *p, const char *db_path, cbm_file_info_t *files,
                                 int file_count, const cbm_file_hash_t *baseline_manifest,
                                 int baseline_count, bool force_full_on_mismatch) {
    struct timespec t0;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t0);
    closure_plan_t closure_plan = {0};
    bool closure_active = false;

    const char *project = cbm_pipeline_project_name(p);

    bool force_legacy_partial = false;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    force_legacy_partial = incr_test_take_force_legacy_partial();
    incr_test_set_last_route(CBM_INCREMENTAL_ROUTE_NONE);
#endif

    /* Exact semantic-manifest routing is read-only. Do not reopen a sealed
     * generation in WAL mode merely to prove that it is already current.
     * Only the legacy partial TEST route needs a writable connection, so the
     * writable branch exists only in test-API builds. */
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    cbm_store_t *store =
        force_legacy_partial ? cbm_store_open_path(db_path) : cbm_store_open_path_query(db_path);
#else
    cbm_store_t *store = cbm_store_open_path_query(db_path);
#endif
    if (!store) {
        cbm_log_error("incremental.err", "msg", "open_db_failed", "path", db_path);
        return CBM_NOT_FOUND;
    }

    /* Load stored file hashes */
    cbm_file_hash_t *stored = NULL;
    int stored_count = 0;
    if (cbm_store_get_file_hashes(store, project, &stored, &stored_count) != CBM_STORE_OK) {
        cbm_log_error("incremental.err", "msg", "manifest_read_failed", "project", project);
        cbm_store_close(store);
        return CBM_PIPELINE_ABORT_PRESERVE_DB;
    }

    /* The exact proof and closure planner share a borrowed, read-only
     * generation. Only the selected closure reaches the repair executor. */
    if (!force_legacy_partial) {
        staged_generation_proof_t proof = {
            .pipeline = p,
            .store = store,
            .project = project,
            .files = files,
            .file_count = file_count,
            .stored = stored,
            .stored_count = stored_count,
            .baseline = baseline_manifest,
            .baseline_count = baseline_count,
            .closure = &closure_plan,
        };
        cbm_index_route_t route = cbm_rust_index_staged_route(
            &proof, force_full_on_mismatch, staged_generation_current, staged_generation_plan);
        cbm_log_info("pipeline.index_route", "implementation", "rust", "generation", "staged",
                     "outcome", staged_route_name(route));

        if (route == CBM_INDEX_ROUTE_CLOSURE) {
            closure_active = true;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
            incr_test_set_last_route(CBM_INCREMENTAL_ROUTE_CLOSURE_REPAIR);
#endif
            cbm_log_info("incremental.route", "route", "closure_repair", "files",
                         itoa_buf(closure_plan.count));
        } else {
            cbm_store_free_file_hashes(stored, stored_count);
            cbm_store_close(store);
            if (route == CBM_INDEX_ROUTE_NOOP) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
                incr_test_set_last_route(CBM_INCREMENTAL_ROUTE_NOOP);
#endif
                cbm_log_info("incremental.noop", "reason", "semantic_manifest_equal");
                return 0;
            }
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
            incr_test_set_last_route(CBM_INCREMENTAL_ROUTE_FORCED_FULL);
#endif
            if (route == CBM_INDEX_ROUTE_FATAL) {
                return closure_plan.fatal_rc ? closure_plan.fatal_rc
                                             : CBM_PIPELINE_ABORT_PRESERVE_DB;
            }
            const char *reason = route == CBM_INDEX_ROUTE_FULL_MODE ? "mode_downgrade_changed"
                                 : proof.metadata_current && !proof.doc_links_current
                                     ? "doc_links_not_current"
                                     : "semantic_manifest_changed";
            cbm_log_info("incremental.force_full", "reason", reason);
            return CBM_PIPELINE_FORCE_FULL_REINDEX;
        }
    }

    /* Classify files. The closure route already knows its re-parse set (the
     * plan); the legacy test route keeps its historical mtime+size classify. */
    int n_changed = 0;
    int n_unchanged = 0;
    bool *is_changed = NULL;
    if (closure_active) {
        n_changed = closure_plan.count;
    } else {
        is_changed =
            classify_files(files, file_count, stored, stored_count, &n_changed, &n_unchanged);
    }

    /* Classify stored files absent from current discovery: truly-deleted
     * (purge) vs mode-skipped (preserve nodes AND hash rows). */
    char **deleted = NULL;
    cbm_file_hash_t *mode_skipped = NULL;
    int mode_skipped_count = 0;
    int deleted_count =
        find_deleted_files(cbm_pipeline_repo_path(p), files, file_count, stored, stored_count,
                           &deleted, &mode_skipped, &mode_skipped_count);

    cbm_log_info("incremental.classify", "changed", itoa_buf(n_changed), "unchanged",
                 itoa_buf(n_unchanged), "deleted", itoa_buf(deleted_count), "mode_skipped",
                 itoa_buf(mode_skipped_count));

    /* Fast path: nothing changed → skip. The on-disk DB is left untouched,
     * which means existing hash rows (including for any mode-skipped files
     * that were already preserved by an earlier run) remain intact. */
    if (!closure_active && n_changed == 0 && deleted_count == 0) {
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
        incr_test_set_last_route(CBM_INCREMENTAL_ROUTE_NOOP);
#endif
        cbm_log_info("incremental.noop", "reason", "no_changes");
        free(is_changed);
        free(deleted);
        free_mode_skipped(mode_skipped, mode_skipped_count);
        cbm_store_free_file_hashes(stored, stored_count);
        cbm_store_close(store);
        return 0;
    }

#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    if (!closure_active) {
        incr_test_set_last_route(CBM_INCREMENTAL_ROUTE_LEGACY_PARTIAL);
    }
#endif

    cbm_store_free_file_hashes(stored, stored_count);

    /* A subset repair cannot recover unresolved evidence omitted by an older
     * attempt. Normal routing rebuilds such baselines; the legacy test route
     * also preserves their incomplete signal when it retains unchanged files. */
    bool retained_unresolved_complete = incremental_retained_capture_complete(store, project);

    /* Coverage rows (#963): the dump below rebuilds the DB file, wiping the
     * separate index_coverage table — capture the previous rows now (store
     * still open) so entries for files NOT re-extracted this run survive. */
    cbm_coverage_row_t *old_cov = NULL;
    int old_cov_count = 0;
    if (cbm_store_coverage_get(store, project, &old_cov, &old_cov_count) != CBM_STORE_OK) {
        cbm_log_error("incremental.err", "msg", "coverage_read_failed", "project", project);
        cbm_store_free_coverage(old_cov, old_cov_count);
        free(is_changed);
        for (int i = 0; i < deleted_count; i++) {
            free(deleted[i]);
        }
        free(deleted);
        free_mode_skipped(mode_skipped, mode_skipped_count);
        cbm_store_close(store);
        closure_plan_free(&closure_plan);
        return CBM_PIPELINE_ABORT_PRESERVE_DB;
    }

    /* Build list of changed files */
    cbm_file_info_t *changed_files =
        (n_changed > 0) ? malloc((size_t)n_changed * sizeof(cbm_file_info_t)) : NULL;
    int ci = 0;
    if (closure_active) {
        for (int i = 0; i < closure_plan.count; i++) {
            changed_files[ci++] = closure_plan.files[i];
        }
    } else {
        for (int i = 0; i < file_count; i++) {
            if (is_changed[i]) {
                changed_files[ci++] = files[i];
            }
        }
    }
    free(is_changed);

    cbm_log_info("incremental.reparse", "files", itoa_buf(ci));

    if (closure_active) {
        /* The delta executor owns the route data and only writes to the clone
         * before the shared publisher installs it. */
        return run_closure_delta(p, db_path, project, baseline_manifest, baseline_count,
                                 &closure_plan, changed_files, ci, deleted, deleted_count,
                                 mode_skipped, mode_skipped_count, old_cov, old_cov_count,
                                 retained_unresolved_complete, store, files, file_count, t0);
    }

    struct timespec t;

    /* Step 1: Load existing graph into RAM */
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    cbm_gbuf_t *existing = cbm_gbuf_new(project, cbm_pipeline_repo_path(p));
    int load_rc = cbm_gbuf_load_from_db(existing, db_path, project);
    cbm_log_info("incremental.load_db", "rc", itoa_buf(load_rc), "nodes",
                 itoa_buf(cbm_gbuf_node_count(existing)), "edges",
                 itoa_buf(cbm_gbuf_edge_count(existing)), "elapsed_ms",
                 itoa_buf((int)elapsed_ms(t)));

    if (load_rc != 0) {
        cbm_log_error("incremental.err", "msg", "load_db_failed");
        cbm_gbuf_free(existing);
        free(changed_files);
        for (int i = 0; i < deleted_count; i++) {
            free(deleted[i]);
        }
        free(deleted);
        free_mode_skipped(mode_skipped, mode_skipped_count);
        cbm_store_free_coverage(old_cov, old_cov_count);
        cbm_store_close(store);
        closure_plan_free(&closure_plan);
        return CBM_NOT_FOUND;
    }

    /* ADRs live in the "<db>.adr.db" sidecar, which the delta clone/patch/rename
     * never touches, so there is nothing to capture or re-apply here. */
    legacy_doc_t legacy_doc;
    legacy_doc_load(&legacy_doc, store, project, changed_files, ci, deleted, deleted_count);
    cbm_store_close(store);

    /* An Image's build edges (Image -> Dockerfile, pass_docker.c) belong to
     * the skaffold / compose file declaring them, not to either end: the K8s
     * pass recomputes them all from every build file, so none is kept (nor
     * captured below). Neither is an env join edge (envjoin.rs): the
     * join recomputes them all over the whole loaded graph. */
    CBMArena decl_arena; /* the files that declared image builds before */
    cbm_arena_init_lazy(&decl_arena, CBM_SZ_4K);
    const char **decl_files = NULL;
    int decl_count = incr_build_decl_files(existing, &decl_arena, &decl_files);
    (void)cbm_gbuf_delete_edges_from_label(existing, CBM_BUILD_EDGE_TYPE, CBM_BUILD_EDGE_SOURCE);
    (void)cbm_gbuf_delete_edges_from_label(existing, CBM_ENVJOIN_EDGE_TYPE,
                                           CBM_ENVJOIN_EDGE_SOURCE);

    /* Snapshot inbound cross-file edges into changed files BEFORE purging, so
     * the cascade delete doesn't permanently drop edges whose source lives in
     * an unchanged (never-re-parsed) file. Re-linked after re-resolution. */
    cbm_edge_capture_t edge_cap = {0};
    edge_cap.gbuf = existing;
    {
        CBMHashTable *changed_paths = cbm_ht_create(ci > 0 ? (size_t)ci * PAIR_LEN : CBM_SZ_64);
        for (int i = 0; i < ci; i++) {
            cbm_ht_set(changed_paths, changed_files[i].rel_path, &changed_files[i]);
        }
        edge_cap.changed_paths = changed_paths;
        cbm_clock_gettime(CLOCK_MONOTONIC, &t);
        cbm_gbuf_foreach_edge(existing, incr_capture_inbound_edge, &edge_cap);
        edge_cap.changed_paths = NULL;
        cbm_ht_free(changed_paths); /* keys borrowed from changed_files; not freed here */
    }
    cbm_log_info("incremental.edge_snapshot", "captured", itoa_buf(edge_cap.count), "elapsed_ms",
                 itoa_buf((int)elapsed_ms(t)));

    /* Step 2: Purge stale nodes */
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    int purge_total = ci + deleted_count;
    cbm_log_info("incremental.purge.start", "changed", itoa_buf(ci), "deleted",
                 itoa_buf(deleted_count));
    for (int i = 0; i < ci; i++) {
        cbm_gbuf_delete_by_file(existing, changed_files[i].rel_path);
        incr_purge_progress(i + SKIP_ONE, purge_total, t);
    }
    for (int i = 0; i < deleted_count; i++) {
        cbm_gbuf_delete_by_file(existing, deleted[i]);
        free(deleted[i]);
        incr_purge_progress(ci + i + SKIP_ONE, purge_total, t);
    }
    free(deleted);
    cbm_log_info("incremental.purge", "elapsed_ms", itoa_buf((int)elapsed_ms(t)));

    /* Step 3-5: Registry + extract + resolve */
    cbm_registry_t *registry = cbm_registry_new();
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    registry_seed_from_gbuf(registry, existing, project, files, file_count);
    cbm_log_info("incremental.registry_seed", "symbols", itoa_buf(cbm_registry_size(registry)),
                 "elapsed_ms", itoa_buf((int)elapsed_ms(t)));

    /* Discovery exclusions (gitignore + skip dirs) captured by the run that
     * routed here. Borrowed from the pipeline so the auxiliary repo walks
     * (pkgmap via merge_pkg_entries, path aliases) skip excluded subtrees on
     * incremental runs too — same borrow as the full path (#792/#804). */
    char **excluded_dirs = NULL;
    int excluded_count = 0;
    cbm_pipeline_get_excluded(p, &excluded_dirs, &excluded_count);

    cbm_path_alias_collection_t *path_aliases =
        cbm_load_path_aliases_excluded(cbm_pipeline_repo_path(p), excluded_dirs, excluded_count);

    cbm_pipeline_ctx_t ctx = {
        .project_name = project,
        .repo_path = cbm_pipeline_repo_path(p),
        .gbuf = existing,
        .registry = registry,
        .cancelled = cbm_pipeline_cancelled_ptr(p),
        .test_declarations = cbm_pipeline_test_declarations(p),
#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
        .test_fault_mask = cbm_pipeline_test_fault_mask(p),
#endif
        .pipeline = p, /* so passes can record per-file skips (Track B) */
        .mode = cbm_pipeline_get_mode(p),
        .path_aliases = path_aliases,
        .excluded_dirs = excluded_dirs,
        .excluded_count = excluded_count,
        .doc_link_base = legacy_doc.scopes,
        .doc_link_base_count = legacy_doc.scope_count,
    };

    for (int i = 0; i < ci; i++) {
        char *file_qn = cbm_pipeline_fqn_compute(project, changed_files[i].rel_path, "__file__");
        if (file_qn) {
            /* #994: the name must be the BASENAME with extension props,
             * mirroring the full build's File node (pipeline.c) — upserts
             * match by QN, so any other name here renames the node in place
             * and the incremental graph diverges from a full build. */
            const char *rel = changed_files[i].rel_path;
            const char *slash = strrchr(rel, '/');
            const char *basename = slash ? slash + SKIP_ONE : rel;
            char props[CBM_SZ_256];
            const char *ext = strrchr(basename, '.');
            snprintf(props, sizeof(props), "{\"extension\":\"%s\"}", ext ? ext : "");
            cbm_gbuf_upsert_node(existing, "File", basename, file_qn, rel, 0, 0, props);
            free(file_qn);
        }
    }

    ctx.build_decl_files = decl_files;
    ctx.build_decl_count = decl_count;
    int phase_rc = execute_incremental_files(&ctx, changed_files, ci, NULL);
    if (phase_rc == 0) {
        phase_rc = cbm_pipeline_pass_k8s(&ctx, changed_files, ci);
    }
    if (phase_rc == 0) {
        phase_rc = cbm_pipeline_check_cancel(&ctx);
    }
    if (phase_rc == 0) {
        /* A Process node exists only as a SPAWNS target (pass_spawns.c,
         * pass_shell.c), an Image only through its DEPENDS_ON / USAGE edges
         * (pass_docker.c); neither carries a file: when the last file naming
         * one is gone, nothing else removes it -- a full index never makes
         * it. Nor a file-less Route (a call site's, pass_calls.c,
         * pass_shell.c) without its last caller and handler. This buffer
         * holds the whole graph. */
        (void)cbm_gbuf_delete_unreferenced(existing, "Process", SH_PROCESS_EDGES);
        (void)cbm_gbuf_delete_unreferenced(existing, "Image", DK_IMAGE_EDGES);
        (void)cbm_gbuf_delete_edgeless(existing, "Route");
        phase_rc = execute_incremental_postpasses(&ctx, changed_files, ci, project, true);
    }

    /* Free ObjectScript tables built by pass_calls during execute_incremental_files. */
    if (ctx.return_type_table) {
        for (int i = 0; i < ctx.return_type_table->count; i++) {
            free((void *)ctx.return_type_table->entries[i].return_type);
        }
        free((void *)ctx.return_type_table);
        ctx.return_type_table = NULL;
    }
    if (ctx.macro_table) {
        free((void *)ctx.macro_table);
        ctx.macro_table = NULL;
    }

    /* Parallel extraction builds the process-global package map. Match the
     * full pipeline's ownership boundary on both success and failure. */
    cbm_pkgmap_free(cbm_pipeline_get_pkgmap());
    cbm_pipeline_set_pkgmap(NULL);
    cbm_pipeline_namespace_map_free(cbm_pipeline_get_nsmap());
    cbm_pipeline_set_nsmap(NULL);

    if (phase_rc != 0) {
        cbm_log_error("incremental.err", "phase", "extract_resolve", "rc", itoa_buf(phase_rc));
        free(changed_files);
        cbm_registry_free(registry);
        cbm_path_alias_collection_free(path_aliases);
        incr_free_edge_capture(&edge_cap);
        cbm_store_free_coverage(old_cov, old_cov_count);
        free_mode_skipped(mode_skipped, mode_skipped_count);
        cbm_gbuf_free(existing);
        cbm_arena_destroy(&decl_arena);
        legacy_doc_free(&legacy_doc);
        return CBM_PIPELINE_ABORT_PRESERVE_DB;
    }

    /* Doc-link rows: previous rows of the files not re-extracted, then this
     * run's. A failed carry-forward read is a failed doc-link layer. */
    cbm_doc_link_row_t *doc_rows = NULL;
    int doc_row_count = 0;
    bool doc_failed = false;
    {
        cbm_doc_link_row_t *fresh = NULL;
        int fresh_count = 0;
        bool ran = false;
        cbm_pipeline_take_doc_link_rows(p, &fresh, &fresh_count, &doc_failed, &ran);
        doc_failed = doc_failed || !ran || !legacy_doc.ok;
        if (cbm_doclinks_merge_rows(legacy_doc.old_rows, legacy_doc.old_count, legacy_doc.replaced,
                                    fresh, fresh_count, &doc_rows, &doc_row_count) != 0) {
            doc_failed = true;
        }
        cbm_doclinks_free_rows(fresh, fresh_count);
    }
    legacy_doc_free(&legacy_doc);

    /* Coverage rows (#963): merge = previous FAILURE rows for files NOT
     * re-extracted this run + this run's fresh entries (changed files replace
     * their old rows — a file that parses cleanly now simply contributes
     * nothing, so its stale flag dies here). By-design not_indexed_* rows are
     * NOT carried over: discovery runs completely on every route, so this
     * run's excluded dirs + ignored files are the fresh, authoritative set.
     * Rows for deleted files are pruned against file_hashes inside the
     * replace. Borrowed strings: old_cov and the pipeline own them past the
     * dump_and_persist call below. */
    cbm_file_error_t *run_errs = NULL;
    int run_err_count = 0;
    cbm_pipeline_get_file_errors(p, &run_errs, &run_err_count);
    char **run_excluded = NULL;
    int run_excluded_count = 0;
    cbm_pipeline_get_excluded(p, &run_excluded, &run_excluded_count);
    cbm_ignored_file_t *run_ignored = NULL;
    int run_ignored_count = 0;
    int run_ignored_total = 0;
    cbm_pipeline_get_ignored(p, &run_ignored, &run_ignored_count, &run_ignored_total);
    cbm_coverage_row_t *cov = NULL;
    int cov_n = 0;
    cbm_coverage_row_t *run_unresolved = NULL;
    int run_unresolved_count = 0;
    bool unresolved_complete = false;
    cbm_pipeline_get_unresolved_calls(p, &run_unresolved, &run_unresolved_count,
                                      &unresolved_complete);
    int cov_cap = old_cov_count + run_err_count + run_excluded_count + run_ignored_count +
                  run_unresolved_count;
    if (cov_cap > 0) {
        cov = (cbm_coverage_row_t *)malloc((size_t)cov_cap * sizeof(*cov));
    }
    bool coverage_rows_available = incremental_coverage_rows_available(cov_cap, cov);
    if (cov) {
        CBMHashTable *changed_set = cbm_ht_create(ci > 0 ? (size_t)ci * PAIR_LEN : CBM_SZ_64);
        for (int i = 0; i < ci; i++) {
            cbm_ht_set(changed_set, changed_files[i].rel_path, &changed_files[i]);
        }
        for (int i = 0; i < old_cov_count; i++) {
            bool by_design = old_cov[i].kind && strncmp(old_cov[i].kind, "not_indexed", 11) == 0;
            if (!by_design && old_cov[i].rel_path &&
                !cbm_ht_get(changed_set, old_cov[i].rel_path)) {
                cov[cov_n++] = old_cov[i];
            }
        }
        cbm_ht_free(changed_set);
        for (int i = 0; i < run_err_count; i++) {
            cov[cov_n].rel_path = run_errs[i].path;
            cov[cov_n].kind = run_errs[i].phase;
            cov[cov_n].detail = run_errs[i].reason;
            cov_n++;
        }
        for (int i = 0; i < run_unresolved_count; i++) {
            cov[cov_n++] = run_unresolved[i];
        }
        for (int i = 0; i < run_excluded_count; i++) {
            cov[cov_n].rel_path = run_excluded[i];
            cov[cov_n].kind = "not_indexed_dir";
            cov[cov_n].detail = "excluded subtree";
            cov_n++;
        }
        for (int i = 0; i < run_ignored_count; i++) {
            cov[cov_n].rel_path = run_ignored[i].rel_path;
            cov[cov_n].kind = "not_indexed_file";
            cov[cov_n].detail = run_ignored[i].reason;
            cov_n++;
        }
    }

    free(changed_files);
    cbm_registry_free(registry);
    cbm_path_alias_collection_free(path_aliases);

    /* Re-link inbound cross-file edges that the purge orphaned. Runs after
     * re-resolution AND post-passes so the freshly re-created target nodes
     * exist and nothing downstream clobbers the restored edges; insert_edge
     * dedups, so any edge the resolver already recreated is a no-op. */
    cbm_clock_gettime(CLOCK_MONOTONIC, &t);
    int relinked = incr_restore_inbound_edges(existing, &edge_cap);
    cbm_log_info("incremental.edge_relink", "relinked", itoa_buf(relinked), "captured",
                 itoa_buf(edge_cap.count), "elapsed_ms", itoa_buf((int)elapsed_ms(t)));
    incr_free_edge_capture(&edge_cap);

    cbm_file_hash_t *manifest = NULL;
    int manifest_count = 0;
#if defined(CBM_INCREMENTAL_TEST_API) && CBM_INCREMENTAL_TEST_API
    cbm_pipeline_persist_test_run_before_final_manifest();
#endif
    int manifest_rc =
        cbm_pipeline_build_fresh_semantic_manifest(p, project, &manifest, &manifest_count);
    if (manifest_rc != 0 || !cbm_pipeline_semantic_manifests_equal(
                                baseline_manifest, baseline_count, manifest, manifest_count)) {
        cbm_log_warn("incremental.abort", "reason", "semantic_inputs_changed");
        cbm_pipeline_free_semantic_manifest(manifest, manifest_count);
        free(cov);
        cbm_store_free_coverage(old_cov, old_cov_count);
        free_mode_skipped(mode_skipped, mode_skipped_count);
        cbm_gbuf_free(existing);
        cbm_arena_destroy(&decl_arena);
        cbm_doclinks_free_rows(doc_rows, doc_row_count);
        return manifest_rc == CBM_DISCOVER_LIMIT_EXCEEDED ? CBM_PIPELINE_RESOURCE_LIMIT
                                                          : CBM_PIPELINE_ABORT_PRESERVE_DB;
    }

    /* Step 7: atomically publish the complete staged generation. */
    /* Record committed counts before dump_and_persist (whose dump frees the
     * gbuf node index, zeroing the count) so the #334 plausibility gate also
     * covers incremental reindexes, not just full ones. */
    cbm_pipeline_set_committed_counts(p, cbm_gbuf_node_count(existing),
                                      cbm_gbuf_edge_count(existing));
    int index_mode = cbm_pipeline_get_mode(p);
    cbm_coverage_meta_t coverage_meta = {
        .index_mode = incr_mode_name(index_mode),
        .recording_status =
            !coverage_rows_available
                ? "unavailable"
                : (run_ignored_total > run_ignored_count ? "truncated" : "complete"),
        .ignored_files_stored = run_ignored_count,
        .ignored_files_total = run_ignored_total,
        .coverage_version = CBM_SEMANTIC_INDEX_VERSION,
        .hash_records_complete = true,
        .unresolved_calls_complete = incremental_capture_complete(
            coverage_rows_available, unresolved_complete, retained_unresolved_complete),
        .indexed_checkout_sha = cbm_pipeline_indexed_checkout_sha(p),
    };
    /* Publish surfaces: the surviving previous rows plus this run's fresh
     * ones (closure route). The legacy test route publishes none — its
     * re-parsed files have no codec output, and publishing a stale row
     * would satisfy a future closure plan with yesterday's surface; an
     * empty table just routes the next incremental to a full rebuild. */
    legacy_doc_rows_t doc_out = {.rows = doc_rows, .count = doc_row_count, .failed = doc_failed};
    /* Doc candidates: the post-passes ran the semantic pass over the whole
     * rehydrated project, so this run's rows are complete. */
    int doc_cand_n = 0;
    const cbm_doc_candidate_t *doc_cands = cbm_pipeline_doc_candidates(p, &doc_cand_n);
    /* ADRs are not captured/re-applied here (sidecar store), so no adr argument. */
    int persist_rc = dump_and_persist(existing, db_path, project, cbm_pipeline_cancelled_ptr(p),
                                      manifest, manifest_count, cov, cov_n, &coverage_meta, NULL, 0,
                                      doc_out, doc_cands, doc_cand_n);
    cbm_doclinks_free_rows(doc_rows, doc_row_count);
    cbm_pipeline_free_semantic_manifest(manifest, manifest_count);
    free(cov);
    cbm_store_free_coverage(old_cov, old_cov_count);
    free_mode_skipped(mode_skipped, mode_skipped_count);
    cbm_gbuf_free(existing);
    cbm_arena_destroy(&decl_arena);

    cbm_log_info("incremental.done", "elapsed_ms", itoa_buf((int)elapsed_ms(t0)));
    return persist_rc;
}
