/*
 * test_mcp.c — Tests for the MCP server module.
 *
 * Covers: MCP protocol, tool dispatch, tool handlers.
 */
#include "mcp_test_api.h"
#include "../src/foundation/compat.h"
#include <sqlite3.h>
#include "../src/foundation/compat_fs.h" /* cbm_unlink / cbm_rmdir */
#include "../src/foundation/constants.h"
#include "../src/foundation/log.h"
#include "../src/foundation/platform.h" /* cbm_file_size */
#include "../src/foundation/mem.h"      /* cbm_mem_set_budget_for_tests — over-budget seam */
#include "../src/foundation/sha256.h"
#include "../src/foundation/str_util.h"
#include "../src/foundation/subprocess.h"
#include "../src/foundation/workspace.h"
#include "test_framework.h"
#include "test_helpers.h"
#include "foundation/mem_core.h"
#include <cli/cli.h>
#include <git/git_context.h>
#include <pipeline/pipeline.h>
#include <store/store.h>
#include <watcher/watcher.h>
#include <yyjson/yyjson.h>

/* Layouts borrowed by Rust handlers. */
#include <cypher/cypher.h>
#include <pipeline/pass_cross_repo.h>
#if UINTPTR_MAX == UINT64_MAX
_Static_assert(sizeof(cbm_mcp_snippet_candidate_t) == 48 &&
                   _Alignof(cbm_mcp_snippet_candidate_t) == 8 &&
                   offsetof(cbm_mcp_snippet_candidate_t, node) == 0 &&
                   offsetof(cbm_mcp_snippet_candidate_t, probability) == 8 &&
                   offsetof(cbm_mcp_snippet_candidate_t, kind) == 16 &&
                   offsetof(cbm_mcp_snippet_candidate_t, position) == 24 &&
                   offsetof(cbm_mcp_snippet_candidate_t, shared_terms) == 32 &&
                   offsetof(cbm_mcp_snippet_candidate_t, name_tokens) == 36 &&
                   offsetof(cbm_mcp_snippet_candidate_t, has_shared_terms) == 40 &&
                   offsetof(cbm_mcp_snippet_candidate_t, has_name_tokens) == 41,
               "Rust file-outline candidate layout");
_Static_assert(sizeof(cbm_cypher_result_t) == 48 && offsetof(cbm_cypher_result_t, truncated) == 28 &&
                   offsetof(cbm_cypher_result_t, error) == 32 && sizeof(cbm_cypher_budget_t) == 24 &&
                   sizeof(cbm_mcp_cypher_cell_t) == 16 && sizeof(cbm_mcp_cypher_sink_t) == 32 &&
                   sizeof(cbm_mcp_graph_schema_options_t) == 12,
               "Rust query_graph layout");
#endif
#if UINTPTR_MAX == UINT64_MAX
_Static_assert(sizeof(cbm_path_info_t) == 24, "cbm_path_info_t layout");
_Static_assert(sizeof(cbm_git_context_t) == 80, "cbm_git_context_t layout");
_Static_assert(sizeof(cbm_worktree_status_t) == 48, "cbm_worktree_status_t layout");
_Static_assert(sizeof(cbm_mcp_watch_status_t) == 48, "cbm_mcp_watch_status_t layout");
_Static_assert(sizeof(cbm_adr_heading_t) == 40, "cbm_adr_heading_t layout");

_Static_assert(sizeof(cbm_index_resource_policy_t) == 64, "cbm_index_resource_policy_t layout");
_Static_assert(sizeof(cbm_index_worker_result_t) == 4288 &&
                   offsetof(cbm_index_worker_result_t, resource_violation) == 4248 &&
                   offsetof(cbm_index_worker_result_t, response) == 4280,
               "cbm_index_worker_result_t layout");
_Static_assert(sizeof(cbm_cross_repo_result_t) == 64 &&
                   offsetof(cbm_cross_repo_result_t, skipped_projects) == 48,
               "cbm_cross_repo_result_t layout");
_Static_assert(sizeof(cbm_cross_repo_skip_t) == 16, "cbm_cross_repo_skip_t layout");
_Static_assert(sizeof(cbm_ignored_file_t) == 16, "cbm_ignored_file_t layout");
_Static_assert(sizeof(cbm_file_error_t) == 24, "cbm_file_error_t layout");
#endif
#include <ctype.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h> /* chmod / stat for read-only query reproductions */
#ifdef _WIN32
#include <direct.h>
#define cbm_chdir _chdir
#define cbm_getcwd _getcwd
#else
#ifdef __APPLE__
#include <libproc.h>
#endif
#include <spawn.h>
#include <signal.h>
#include <sys/wait.h>
#include <unistd.h>
#define cbm_chdir chdir
#define cbm_getcwd getcwd
extern char **environ;
#endif

static bool response_contains_json_fragment(const char *response, const char *fragment) {
    if (!response || !fragment) {
        return false;
    }
    if (strstr(response, fragment)) {
        return true;
    }

    char escaped[512];
    size_t out = 0;
    for (size_t i = 0; fragment[i] && out + 2 < sizeof(escaped); i++) {
        if (fragment[i] == '"') {
            escaped[out++] = '\\';
        }
        escaped[out++] = fragment[i];
    }
    escaped[out] = '\0';
    return strstr(response, escaped) != NULL;
}

static void restore_cache_dir(const char *saved_copy) {
    if (saved_copy) {
        cbm_setenv("CBM_CACHE_DIR", saved_copy, 1);
    } else {
        cbm_unsetenv("CBM_CACHE_DIR");
    }
}

static void cleanup_project_db(const char *cache, const char *project) {
    if (!cache || !project) {
        return;
    }

    char path[CBM_SZ_4K];
    snprintf(path, sizeof(path), "%s/%s.db", cache, project);
    cbm_unlink(path);
    snprintf(path, sizeof(path), "%s/%s.db-wal", cache, project);
    cbm_unlink(path);
    snprintf(path, sizeof(path), "%s/%s.db-shm", cache, project);
    cbm_unlink(path);
}



typedef struct {
    const char *name;
    char *value;
    bool present;
} mcp_test_env_backup_t;

static void mcp_test_restore_env(mcp_test_env_backup_t *backups, size_t count) {
    for (size_t index = 0; index < count; index++) {
        if (backups[index].present) {
            (void)cbm_setenv(backups[index].name, backups[index].value, 1);
        } else {
            (void)cbm_unsetenv(backups[index].name);
        }
        free(backups[index].value);
    }
}








/* ══════════════════════════════════════════════════════════════════
 *  TOOL HANDLERS (via server_handle)
 * ══════════════════════════════════════════════════════════════════ */


static char *extract_text_content(const char *mcp_result);




/* ══════════════════════════════════════════════════════════════════
 *  PIPELINE-DEPENDENT TOOL HANDLERS
 * ══════════════════════════════════════════════════════════════════ */


/* Extract the inner "text" value from an MCP tool result JSON.
 * The MCP envelope is: {"content":[{"type":"text","text":"<inner json>"}]}
 * This returns the unescaped inner JSON. Caller must free. */
static char *extract_text_content(const char *mcp_result) {
    if (!mcp_result)
        return NULL;
    yyjson_doc *doc = yyjson_read(mcp_result, strlen(mcp_result), 0);
    if (!doc)
        return strdup(mcp_result); /* fallback */
    yyjson_val *root = yyjson_doc_get_root(doc);
    yyjson_val *content = yyjson_obj_get(root, "content");
    if (!content) {
        /* Handle JSON-RPC wrapper: {"jsonrpc":...,"result":{"content":[...]}} */
        yyjson_val *rpc_result = yyjson_obj_get(root, "result");
        if (rpc_result) {
            content = yyjson_obj_get(rpc_result, "content");
        }
    }
    if (!content || !yyjson_is_arr(content)) {
        yyjson_doc_free(doc);
        return strdup(mcp_result);
    }
    yyjson_val *item = yyjson_arr_get(content, 0);
    if (!item) {
        yyjson_doc_free(doc);
        return strdup(mcp_result);
    }
    yyjson_val *text = yyjson_obj_get(item, "text");
    const char *str = yyjson_get_str(text);
    char *result = str ? strdup(str) : strdup(mcp_result);
    yyjson_doc_free(doc);
    return result;
}

/* ══════════════════════════════════════════════════════════════════
 *  #845 — supervisor gate must not wrap embedders of cbm_mcp_handle_tool
 * ══════════════════════════════════════════════════════════════════ */

#ifndef _WIN32
typedef struct {
    int calls;
} index_worker_resource_clock_t;

static uint64_t index_worker_resource_clock(void *context) {
    index_worker_resource_clock_t *clock = context;
    clock->calls++;
    return clock->calls == 1 ? 100 : 1101;
}

enum {
    IDXRESOURCE_OK = 0,
    IDXRESOURCE_SETUP = 71,
    IDXRESOURCE_NO_RESPONSE = 72,
    IDXRESOURCE_BAD_CONTRACT = 73,
    IDXRESOURCE_RETRIED = 74,
};

static int index_worker_resource_response_check(const char *repo, const char *cache) {
    (void)cbm_setenv("CBM_CACHE_DIR", cache, 1);
    cbm_unsetenv("CBM_INDEX_SUPERVISOR");
    cbm_index_supervisor_mark_host();
    cbm_config_t *config = cbm_config_open(cache);
    cbm_mcp_server_t *server = cbm_mcp_server_new(NULL);
    if (!config || !server ||
        cbm_config_set(config, CBM_INDEX_CONFIG_MAX_DURATION_SECONDS, "1") != 0) {
        cbm_mcp_server_free(server);
        cbm_config_close(config);
        return IDXRESOURCE_SETUP;
    }
    cbm_mcp_server_set_config(server, config);
    index_worker_resource_clock_t clock = {0};
    cbm_index_supervisor_set_resource_hooks_for_testing(index_worker_resource_clock, NULL, &clock);
    int before = cbm_index_supervisor_spawn_count();
    char args[CBM_SZ_2K];
    (void)snprintf(args, sizeof(args),
                   "{\"repo_path\":\"%s\",\"mode\":\"fast\","
                   "\"_cbm_index_policy\":{\"index_max_files\":\"off\","
                   "\"index_max_source_mb\":\"off\",\"index_max_rss_mb\":\"off\","
                   "\"index_max_duration_seconds\":\"off\"}}",
                   repo);
    char *response = cbm_mcp_handle_tool(server, "index_repository", args);
    int after = cbm_index_supervisor_spawn_count();
    cbm_index_supervisor_reset_resource_hooks_for_testing();
    int result = IDXRESOURCE_OK;
    if (!response) {
        result = IDXRESOURCE_NO_RESPONSE;
    } else if (!strstr(response, "resource_limit_exceeded") ||
               !strstr(response, "\\\"stage\\\":\\\"worker\\\"") ||
               !strstr(response, "\\\"resource\\\":\\\"duration_ms\\\"") ||
               !strstr(response, "\\\"observed\\\":1001") ||
               !strstr(response, "\\\"limit\\\":1000") ||
               !strstr(response, "\\\"unit\\\":\\\"milliseconds\\\"")) {
        result = IDXRESOURCE_BAD_CONTRACT;
    } else if (after - before != 1) {
        result = IDXRESOURCE_RETRIED;
    }
    free(response);
    cbm_mcp_server_free(server);
    cbm_config_close(config);
    return result;
}
#endif

TEST(index_worker_resource_limit_is_trusted_structured_and_not_retried) {
#ifdef _WIN32
    SKIP_PLATFORM("fork-isolated MCP host harness; supervisor state machine is cross-platform");
#else
    char *repo = th_mktempdir("cbm_worker_resource_repo");
    char *cache = th_mktempdir("cbm_worker_resource_cache");
    ASSERT_NOT_NULL(repo);
    ASSERT_NOT_NULL(cache);
    ASSERT_EQ(th_write_file(TH_PATH(repo, "main.c"), "int main(void) { return 0; }\n"), 0);
    fflush(NULL);
    pid_t pid = fork();
    if (pid == 0) {
        alarm(60);
        _exit(index_worker_resource_response_check(repo, cache));
    }
    int status = 0;
    bool waited = waitpid(pid, &status, 0) == pid;
    int exit_code = waited && WIFEXITED(status) ? WEXITSTATUS(status) : -1;
    int signal_code = waited && WIFSIGNALED(status) ? WTERMSIG(status) : 0;
    th_cleanup(repo);
    th_cleanup(cache);
    if (exit_code != IDXRESOURCE_OK) {
        printf("    worker resource child exit=%d signal=%d\n", exit_code, signal_code);
    }
    ASSERT_TRUE(waited);
    ASSERT_EQ(signal_code, 0);
    ASSERT_EQ(exit_code, IDXRESOURCE_OK);
    PASS();
#endif
}

#ifndef _WIN32
#include <fcntl.h>

/* A worker limit must never be reported after the same attempt published.
 * The real worker replaces the serving database and only then exports the
 * persistence artifact. A FIFO planted at the artifact's temp path holds it
 * inside that export, after the rename, for as long as nobody reads the FIFO,
 * and the duration clock crosses its limit only once the serving database has
 * been replaced. The limit is therefore observed in the post-publication
 * window by construction, never by timing:
 *   - uncoordinated, the supervisor stops the worker there and answers
 *     resource_limit_exceeded with serving_index_preserved=true although the
 *     previous generation is already gone;
 *   - with the publication fence the worker claimed publication before the
 *     rename, so the supervisor leaves the limit unenforced and logs that.
 *     Only that log line releases the FIFO; the worker then finishes and
 *     reports the published index. The artifact path is a directory, so the
 *     export itself fails afterwards, which the #1665 response names. */
typedef struct {
    char live_db[CBM_SZ_1K];
    ino_t previous_inode;
    int over_limit_calls;
} index_publication_race_clock_t;

static char g_publication_race_fifo[CBM_SZ_1K];
static bool g_publication_race_released;

static uint64_t index_publication_race_clock(void *context) {
    index_publication_race_clock_t *clock = context;
    struct stat status;
    if (stat(clock->live_db, &status) != 0 || status.st_ino == clock->previous_inode) {
        return 100;
    }
    clock->over_limit_calls++;
    return 1101;
}

static void index_publication_race_sink(const char *line) {
    if (g_publication_race_released || !line ||
        !strstr(line, "index.supervisor.resource_limit_after_publication")) {
        return;
    }
    g_publication_race_released = true;
    /* Blocks only until the held worker opens its end, then reads to EOF. */
    int fifo = open(g_publication_race_fifo, O_RDONLY);
    if (fifo >= 0) {
        char buffer[CBM_SZ_4K];
        ssize_t got = 0;
        do {
            got = read(fifo, buffer, sizeof(buffer));
        } while (got > 0);
        (void)close(fifo);
    }
}

enum {
    IDXPUB_OK = 0,
    IDXPUB_SETUP = 81,
    IDXPUB_FIRST_INDEX = 82,
    IDXPUB_HOLD_SETUP = 83,
    IDXPUB_NO_RESPONSE = 84,
    IDXPUB_NOT_REPLACED = 85,
    IDXPUB_NOT_CROSSED = 86,
    IDXPUB_LIMIT_AFTER_PUBLICATION = 87,
    IDXPUB_NOT_RELEASED = 88,
    IDXPUB_NOT_REPORTED_PUBLISHED = 89,
};

static int index_publication_race_first_generation(cbm_mcp_server_t *server, const char *repo,
                                                   const char *cache,
                                                   index_publication_race_clock_t *clock) {
    char args[CBM_SZ_2K];
    (void)snprintf(args, sizeof(args), "{\"repo_path\":\"%s\",\"mode\":\"fast\"}", repo);
    char *response = cbm_mcp_handle_tool(server, "index_repository", args);
    char *text = extract_text_content(response);
    yyjson_doc *doc = text ? yyjson_read(text, strlen(text), 0) : NULL;
    yyjson_val *root = doc ? yyjson_doc_get_root(doc) : NULL;
    const char *status = yyjson_get_str(yyjson_obj_get(root, "status"));
    const char *project = yyjson_get_str(yyjson_obj_get(root, "project"));
    struct stat live;
    bool indexed = status && strcmp(status, "indexed") == 0 && project &&
                   snprintf(clock->live_db, sizeof(clock->live_db), "%s/%s.db", cache, project) <
                       (int)sizeof(clock->live_db) &&
                   stat(clock->live_db, &live) == 0;
    if (indexed) {
        clock->previous_inode = live.st_ino;
    }
    yyjson_doc_free(doc);
    free(text);
    free(response);
    return indexed ? IDXPUB_OK : IDXPUB_FIRST_INDEX;
}

static int index_publication_race_check(const char *repo, const char *cache) {
    (void)cbm_setenv("CBM_CACHE_DIR", cache, 1);
    cbm_unsetenv("CBM_INDEX_SUPERVISOR");
    cbm_index_supervisor_mark_host();
    cbm_config_t *config = cbm_config_open(cache);
    cbm_mcp_server_t *server = cbm_mcp_server_new(NULL);
    if (!config || !server) {
        cbm_mcp_server_free(server);
        cbm_config_close(config);
        return IDXPUB_SETUP;
    }
    cbm_mcp_server_set_config(server, config);
    index_publication_race_clock_t clock = {0};
    int result = index_publication_race_first_generation(server, repo, cache, &clock);

    /* A second generation to publish, the hold, and a 1 s duration limit. */
    char art_dir[CBM_SZ_1K];
    char art_path[CBM_SZ_1K];
    (void)snprintf(art_dir, sizeof(art_dir), "%s/.codebase-memory", repo);
    (void)snprintf(art_path, sizeof(art_path), "%s/graph.db.zst", art_dir);
    (void)snprintf(g_publication_race_fifo, sizeof(g_publication_race_fifo), "%s.tmp", art_path);
    if (result == IDXPUB_OK &&
        (th_write_file(TH_PATH(repo, "extra.c"), "int extra(void) { return 1; }\n") != 0 ||
         mkdir(art_dir, 0700) != 0 || mkdir(art_path, 0700) != 0 ||
         mkfifo(g_publication_race_fifo, 0600) != 0 ||
         cbm_config_set(config, CBM_INDEX_CONFIG_MAX_DURATION_SECONDS, "1") != 0)) {
        result = IDXPUB_HOLD_SETUP;
    }
    char *response = NULL;
    if (result == IDXPUB_OK) {
        char args[CBM_SZ_2K];
        (void)snprintf(args, sizeof(args),
                       "{\"repo_path\":\"%s\",\"mode\":\"fast\",\"persistence\":true}", repo);
        cbm_log_set_level(CBM_LOG_WARN);
        cbm_log_set_sink_ex(index_publication_race_sink, CBM_LOG_SINK_TEE);
        cbm_index_supervisor_set_resource_hooks_for_testing(index_publication_race_clock, NULL,
                                                            &clock);
        response = cbm_mcp_handle_tool(server, "index_repository", args);
        cbm_index_supervisor_reset_resource_hooks_for_testing();
        cbm_log_set_sink(NULL);
    }
    struct stat live;
    bool replaced = stat(clock.live_db, &live) == 0 && live.st_ino != clock.previous_inode;
    if (result != IDXPUB_OK) {
        /* setup failure already recorded */
    } else if (!response) {
        result = IDXPUB_NO_RESPONSE;
    } else if (!replaced) {
        result = IDXPUB_NOT_REPLACED;
    } else if (clock.over_limit_calls == 0) {
        result = IDXPUB_NOT_CROSSED;
    } else if (strstr(response, "resource_limit_exceeded")) {
        result = IDXPUB_LIMIT_AFTER_PUBLICATION;
    } else if (!g_publication_race_released) {
        result = IDXPUB_NOT_RELEASED;
    } else if (!strstr(response, "Index database was published")) {
        result = IDXPUB_NOT_REPORTED_PUBLISHED;
    }
    if (result != IDXPUB_OK && response) {
        printf("    second response: %.600s\n", response);
        fflush(stdout);
    }
    free(response);
    cbm_mcp_server_free(server);
    cbm_config_close(config);
    return result;
}
#endif

TEST(index_worker_limit_never_reported_after_its_own_publication) {
#ifdef _WIN32
    SKIP_PLATFORM("fork + FIFO hold harness; the fence state machine is cross-platform and "
                  "covered by the index_supervisor suite");
#else
    /* th_mktempdir returns one static buffer: keep each path in its own copy. */
    const char *made = th_mktempdir("cbm_publication_race_repo");
    char *repo = made ? strdup(made) : NULL;
    made = th_mktempdir("cbm_publication_race_cache");
    char *cache = made ? strdup(made) : NULL;
    ASSERT_NOT_NULL(repo);
    ASSERT_NOT_NULL(cache);
    ASSERT_EQ(th_write_file(TH_PATH(repo, "main.c"), "int main(void) { return 0; }\n"), 0);
    fflush(NULL);
    pid_t pid = fork();
    if (pid == 0) {
        /* Hang guard only: two supervised runs that each start an ASan worker. */
        alarm(180);
        _exit(index_publication_race_check(repo, cache));
    }
    int status = 0;
    bool waited = waitpid(pid, &status, 0) == pid;
    int exit_code = waited && WIFEXITED(status) ? WEXITSTATUS(status) : -1;
    int signal_code = waited && WIFSIGNALED(status) ? WTERMSIG(status) : 0;
    th_cleanup(repo);
    th_cleanup(cache);
    free(repo);
    free(cache);
    if (exit_code != IDXPUB_OK) {
        printf("    publication race child exit=%d signal=%d\n", exit_code, signal_code);
    }
    ASSERT_TRUE(waited);
    ASSERT_EQ(signal_code, 0);
    ASSERT_EQ(exit_code, IDXPUB_OK);
    PASS();
#endif
}

/* ══════════════════════════════════════════════════════════════════
 *  Parallel-only crash recovery (ms-typescript cascade fix)
 * ══════════════════════════════════════════════════════════════════ */

/* The old recovery loop re-ran the worker SINGLE-THREADED to keep one exact
 * crash marker. At scale that fell into the sequential crawl, was killed as
 * a hang mid-pass, and the stale marker quarantined FOUR innocent
 * ms-typescript fixtures, one 15-minute retry at a time. The reworked loop
 * re-runs PARALLEL with a marker journal; a file is quarantined only when
 * it is in-flight across two consecutive failed runs.
 *
 * This guard proves the CONTRACT: with an injected crasher among good
 * files, the supervised index must (a) never spawn a single-threaded worker
 * (cbm_index_supervisor_spawn_st_count stays 0 — RED on the old loop),
 * (b) quarantine exactly the crasher, (c) leave the innocents indexed and
 * NOT quarantined. */
enum {
    IDXPAR_OK = 0,
    IDXPAR_ST_SPAWN = 61,      /* single-threaded recovery spawn happened (RED) */
    IDXPAR_NULL_RESP = 62,     /* supervised entry degraded to NULL */
    IDXPAR_NOT_INDEXED = 63,   /* response lacks status indexed */
    IDXPAR_NO_QUARANTINE = 64, /* crasher missing from skipped[] */
    IDXPAR_INNOCENT_HIT = 65,  /* a good file was quarantined/skipped */
    IDXPAR_GOOD_MISSING = 66,  /* good file's Function absent from the store */
    IDXPAR_NOT_ERROR = 67,     /* systemic failure did not report status error */
    IDXPAR_OUTCOME_WRONG = 68, /* systemic failure outcome is not exit_nonzero */
};

#ifndef _WIN32
static int idxpar_recovery_check(const char *repo_dir) {
    cbm_index_supervisor_mark_host();
    cbm_unsetenv("CBM_INDEX_SUPERVISOR");
    /* Rounds needed: fail+record, fail+quarantine, clean. Generous cap. */
    cbm_setenv("CBM_INDEX_MAX_RESTARTS", "5", 1);
    cbm_setenv("CBM_INDEX_WORKER_TIMEOUT_S", "30", 1);
    cbm_setenv("CBM_TEST_CRASH_ON", "idxpar_crasher", 1);

    int st_before = cbm_index_supervisor_spawn_st_count();
    char *resp = cbm_mcp_index_run_supervised_path(repo_dir);
    int st_after = cbm_index_supervisor_spawn_st_count();
    cbm_unsetenv("CBM_TEST_CRASH_ON");

    if (st_after != st_before) {
        free(resp);
        return IDXPAR_ST_SPAWN; /* discriminating assertion: RED on the old loop */
    }
    if (!resp) {
        return IDXPAR_NULL_RESP;
    }
    bool indexed = response_contains_json_fragment(resp, "\"status\":\"indexed\"");
    bool crasher_skipped = strstr(resp, "idxpar_crasher.py") != NULL;
    bool innocent_hit =
        strstr(resp, "idxpar_good_a.py") != NULL || strstr(resp, "idxpar_good_b.py") != NULL;
    free(resp);
    if (!indexed) {
        return IDXPAR_NOT_INDEXED;
    }
    if (!crasher_skipped) {
        return IDXPAR_NO_QUARANTINE;
    }
    if (innocent_hit) {
        return IDXPAR_INNOCENT_HIT;
    }

    /* Store proof: an innocent's Function node exists. */
    char *project = cbm_project_name_from_path(repo_dir);
    cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
    int code = IDXPAR_OK;
    if (srv && project) {
        char q[512];
        snprintf(q, sizeof(q),
                 "{\"project\":\"%s\",\"name_pattern\":\"idxpar_good_fn\",\"label\":\"Function\"}",
                 project);
        char *sr = cbm_mcp_handle_tool(srv, "search_graph", q);
        if (!sr || !strstr(sr, "idxpar_good_fn")) {
            code = IDXPAR_GOOD_MISSING;
        }
        free(sr);
    }
    if (srv) {
        cbm_mcp_server_free(srv);
    }
    free(project);
    return code;
}

static int idxpar_exit_nonzero_recovery_check(const char *repo_dir) {
    cbm_index_supervisor_mark_host();
    cbm_unsetenv("CBM_INDEX_SUPERVISOR");
    cbm_setenv("CBM_INDEX_MAX_RESTARTS", "5", 1);
    cbm_setenv("CBM_INDEX_WORKER_TIMEOUT_S", "30", 1);
    cbm_setenv("CBM_TEST_EXIT_ON", "idxpar_exit_nonzero", 1);

    int st_before = cbm_index_supervisor_spawn_st_count();
    char *resp = cbm_mcp_index_run_supervised_path(repo_dir);
    int st_after = cbm_index_supervisor_spawn_st_count();
    cbm_unsetenv("CBM_TEST_EXIT_ON");

    if (st_after != st_before) {
        free(resp);
        return IDXPAR_ST_SPAWN;
    }
    if (!resp) {
        return IDXPAR_NULL_RESP;
    }
    bool indexed = response_contains_json_fragment(resp, "\"status\":\"indexed\"");
    bool offender_skipped = strstr(resp, "idxpar_exit_nonzero.py") != NULL;
    bool innocent_hit =
        strstr(resp, "idxpar_good_a.py") != NULL || strstr(resp, "idxpar_good_b.py") != NULL;
    bool phase_error = strstr(resp, "\"phase\":\"error\"") != NULL ||
                       strstr(resp, "quarantined after error") != NULL;
    free(resp);
    if (!indexed) {
        return IDXPAR_NOT_INDEXED;
    }
    if (!offender_skipped || !phase_error) {
        return IDXPAR_NO_QUARANTINE;
    }
    if (innocent_hit) {
        return IDXPAR_INNOCENT_HIT;
    }

    char *project = cbm_project_name_from_path(repo_dir);
    cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
    int code = IDXPAR_OK;
    if (srv && project) {
        char q[512];
        snprintf(q, sizeof(q),
                 "{\"project\":\"%s\",\"name_pattern\":\"idxpar_good_fn\",\"label\":\"Function\"}",
                 project);
        char *sr = cbm_mcp_handle_tool(srv, "search_graph", q);
        if (!sr || !strstr(sr, "idxpar_good_fn")) {
            code = IDXPAR_GOOD_MISSING;
        }
        free(sr);
    }
    if (srv) {
        cbm_mcp_server_free(srv);
    }
    free(project);
    return code;
}

static int idxpar_systemic_exit_nonzero_give_up_check(const char *repo_dir) {
    cbm_index_supervisor_mark_host();
    cbm_unsetenv("CBM_INDEX_SUPERVISOR");
    cbm_setenv("CBM_INDEX_MAX_RESTARTS", "5", 1);
    cbm_setenv("CBM_INDEX_WORKER_TIMEOUT_S", "30", 1);
    cbm_setenv("CBM_TEST_EXIT_ON", "idxpar_", 1);

    char *resp = cbm_mcp_index_run_supervised_path(repo_dir);
    cbm_unsetenv("CBM_TEST_EXIT_ON");

    if (!resp) {
        return IDXPAR_NULL_RESP;
    }
    bool is_error = response_contains_json_fragment(resp, "\"status\":\"error\"");
    bool is_exit_nonzero = response_contains_json_fragment(resp, "\"outcome\":\"exit_nonzero\"");
    bool innocent_hit =
        strstr(resp, "idxpar_good_a.py") != NULL || strstr(resp, "idxpar_good_b.py") != NULL;
    free(resp);

    if (!is_error) {
        return IDXPAR_NOT_ERROR;
    }
    if (!is_exit_nonzero) {
        return IDXPAR_OUTCOME_WRONG;
    }
    if (innocent_hit) {
        return IDXPAR_INNOCENT_HIT;
    }
    return IDXPAR_OK;
}
#endif /* !_WIN32 */

/* #773: SIGABRT (invalid free in ts_stack_delete via
 * cbm_destroy_thread_parser) on the SECOND index_repository in one server
 * process, once both repos take the PARALLEL path (~30+ files). The
 * supervisor masks this on the default MCP path (fresh worker process per
 * index); the in-process pipeline — CBM_INDEX_SUPERVISOR=0, and every
 * embedded/test consumer — dies. Forked child so the abort cannot kill the
 * runner; ASan legs print the exact bad free. */
enum {
    IDX773_OK = 0,
    IDX773_FIRST_FAILED = 71,  /* first index didn't return indexed */
    IDX773_SECOND_FAILED = 72, /* second index didn't return indexed */
};

#ifndef _WIN32
static void idx773_write_py_repo(const char *dir, int files, int variant) {
    for (int i = 0; i < files; i++) {
        char path[CBM_SZ_512];
        snprintf(path, sizeof(path), "%s/mod_%d_%03d.py", dir, variant, i);
        FILE *f = fopen(path, "w");
        if (!f) {
            continue;
        }
        fprintf(f,
                "class Handler%d:\n"
                "    def run(self, x):\n"
                "        return self.helper(x) + %d\n"
                "    def helper(self, x):\n"
                "        for i in range(10):\n"
                "            x += i\n"
                "        return x\n"
                "\n"
                "def main_%d(x):\n"
                "    return Handler%d().run(x)\n",
                i, i, i, i);
        fclose(f);
    }
}

static int idx773_double_index_check(const char *dir_a, const char *dir_b) {
    cbm_setenv("CBM_INDEX_SUPERVISOR", "0", 1);
    cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
    if (!srv) {
        return IDX773_FIRST_FAILED;
    }
    char args[CBM_SZ_512];
    snprintf(args, sizeof(args), "{\"repo_path\":\"%s\",\"mode\":\"full\"}", dir_a);
    char *r1 = cbm_mcp_handle_tool(srv, "index_repository", args);
    bool ok1 = r1 && strstr(r1, "indexed") != NULL;
    free(r1);
    if (!ok1) {
        cbm_mcp_server_free(srv);
        return IDX773_FIRST_FAILED;
    }
    snprintf(args, sizeof(args), "{\"repo_path\":\"%s\",\"mode\":\"full\"}", dir_b);
    char *r2 = cbm_mcp_handle_tool(srv, "index_repository", args); /* SIGABRT here (RED) */
    bool ok2 = r2 && strstr(r2, "indexed") != NULL;
    free(r2);
    cbm_mcp_server_free(srv);
    return ok2 ? IDX773_OK : IDX773_SECOND_FAILED;
}
#endif /* !_WIN32 */

/* #898: the SEQUENTIAL pipeline emitted malformed JSON for brokered
 * ASYNC_CALLS edges ("broker":"bullmq} — missing closing quote) and stored
 * the RAW broker/method string as the synthesized Route node's properties
 * (literally `bullmq` instead of {"broker":"bullmq"}). json_extract over
 * those rows errors, generated-column indexes fail, and PRAGMA quick_check
 * aborts with "malformed JSON" — which since the artifact deep-integrity
 * check also means such caches are refused at import. The parallel path
 * was correct; both pipelines must emit identical, valid JSON. */
TEST(sequential_service_edge_props_are_valid_json_issue898) {
    char tmp[CBM_SZ_256];
    snprintf(tmp, sizeof(tmp), "/tmp/cbm_seq898_XXXXXX");
    if (!cbm_mkdtemp(tmp)) {
        FAIL("mkdtemp failed");
    }
    char cache[CBM_SZ_256];
    snprintf(cache, sizeof(cache), "/tmp/cbm_seq898_cache_XXXXXX");
    if (!cbm_mkdtemp(cache)) {
        cbm_rmdir(tmp);
        FAIL("cache mkdtemp failed");
    }
    const char *saved_cache = getenv("CBM_CACHE_DIR");
    char *saved_cache_copy = saved_cache ? cbm_strdup(saved_cache) : NULL;
    cbm_setenv("CBM_CACHE_DIR", cache, 1);

    char src_path[CBM_SZ_512];
    snprintf(src_path, sizeof(src_path), "%s/queue.py", tmp);
    FILE *f = fopen(src_path, "w");
    ASSERT_NOT_NULL(f);
    /* celery.Celery("tasks") resolves through the import map to a QN the
     * service-pattern table classifies as ASYNC with broker "celery". */
    fputs("import celery\n"
          "\n"
          "def enqueue():\n"
          "    celery.Celery(\"tasks\")\n",
          f);
    fclose(f);

    cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
    ASSERT_NOT_NULL(srv);
    char args[CBM_SZ_512];
    snprintf(args, sizeof(args), "{\"repo_path\":\"%s\"}", tmp);
    char *resp = cbm_mcp_handle_tool(srv, "index_repository", args);
    ASSERT_NOT_NULL(resp);
    ASSERT_NOT_NULL(strstr(resp, "indexed"));
    free(resp);

    /* File-backed MCP stores are deliberately request-scoped so a sibling
     * process can atomically replace the DB generation (and so Windows does
     * not retain a replacement-blocking handle). Inspect the published DB
     * through an independent query handle instead of relying on srv->store. */
    char *project = cbm_project_name_from_path(tmp);
    ASSERT_NOT_NULL(project);
    char db_path[CBM_SZ_512];
    snprintf(db_path, sizeof(db_path), "%s/%s.db", cache, project);
    cbm_store_t *store = cbm_store_open_path_query(db_path);
    ASSERT_NOT_NULL(store);
    struct sqlite3 *db = cbm_store_get_db(store);
    ASSERT_NOT_NULL(db);

    /* Non-vacuous: the fixture must actually produce a brokered edge. */
    sqlite3_stmt *stmt = NULL;
    ASSERT_EQ(sqlite3_prepare_v2(db, "SELECT count(*) FROM edges WHERE type='ASYNC_CALLS';", -1,
                                 &stmt, NULL),
              SQLITE_OK);
    ASSERT_EQ(sqlite3_step(stmt), SQLITE_ROW);
    int async_edges = sqlite3_column_int(stmt, 0);
    sqlite3_finalize(stmt);
    ASSERT_TRUE(async_edges >= 1);

    /* THE BUG: malformed properties on edges (broker quote) and Route nodes
     * (raw string). Every properties blob must be valid JSON. */
    ASSERT_EQ(sqlite3_prepare_v2(db,
                                 "SELECT count(*) FROM edges WHERE properties IS NOT NULL "
                                 "AND properties != '' AND json_valid(properties)=0;",
                                 -1, &stmt, NULL),
              SQLITE_OK);
    ASSERT_EQ(sqlite3_step(stmt), SQLITE_ROW);
    int bad_edges = sqlite3_column_int(stmt, 0);
    sqlite3_finalize(stmt);
    ASSERT_EQ(bad_edges, 0);

    ASSERT_EQ(sqlite3_prepare_v2(db,
                                 "SELECT count(*) FROM nodes WHERE properties IS NOT NULL "
                                 "AND properties != '' AND json_valid(properties)=0;",
                                 -1, &stmt, NULL),
              SQLITE_OK);
    ASSERT_EQ(sqlite3_step(stmt), SQLITE_ROW);
    int bad_nodes = sqlite3_column_int(stmt, 0);
    sqlite3_finalize(stmt);
    ASSERT_EQ(bad_nodes, 0);

    /* Pipeline parity: the broker must be extractable exactly like the
     * parallel path emits it. */
    ASSERT_EQ(sqlite3_prepare_v2(db,
                                 "SELECT count(*) FROM edges WHERE type='ASYNC_CALLS' AND "
                                 "json_extract(properties,'$.broker')='celery';",
                                 -1, &stmt, NULL),
              SQLITE_OK);
    ASSERT_EQ(sqlite3_step(stmt), SQLITE_ROW);
    int brokered = sqlite3_column_int(stmt, 0);
    sqlite3_finalize(stmt);
    ASSERT_TRUE(brokered >= 1);

    cbm_store_close(store);
    cbm_mcp_server_free(srv);
    cleanup_project_db(cache, project);
    restore_cache_dir(saved_cache_copy);
    free(saved_cache_copy);
    free(project);
    th_rmtree(cache);
    cbm_unlink(src_path);
    cbm_rmdir(tmp);
    PASS();
}

TEST(index_second_inprocess_run_survives_issue773) {
#ifdef _WIN32
    SKIP_PLATFORM("fork-isolated crash guard (POSIX-only)");
#else
    char dir_a[CBM_SZ_256];
    char dir_b[CBM_SZ_256];
    char cache[CBM_SZ_256];
    snprintf(dir_a, sizeof(dir_a), "/tmp/cbm-idx773a-XXXXXX");
    snprintf(dir_b, sizeof(dir_b), "/tmp/cbm-idx773b-XXXXXX");
    snprintf(cache, sizeof(cache), "/tmp/cbm-idx773c-XXXXXX");
    if (!cbm_mkdtemp(dir_a) || !cbm_mkdtemp(dir_b) || !cbm_mkdtemp(cache)) {
        FAIL("mkdtemp failed");
    }
    const char *saved_cache = getenv("CBM_CACHE_DIR");
    char *saved_cache_copy = saved_cache ? cbm_strdup(saved_cache) : NULL;
    cbm_setenv("CBM_CACHE_DIR", cache, 1);

    /* Trigger shape: run 1 small enough for the SEQUENTIAL path (parses on
     * the calling thread, mimalloc epoch), run 2 large enough for the
     * PARALLEL path (switches the global ts allocator to the slab). */
    idx773_write_py_repo(dir_a, 5, 0);
    idx773_write_py_repo(dir_b, 60, 1);

    int code = -1;
    bool signalled = false;
    int sig = 0;
    fflush(NULL);
    pid_t pid = fork();
    if (pid == 0) {
        alarm(180); /* generous: two full parallel indexes */
        _exit(idx773_double_index_check(dir_a, dir_b));
    }
    ASSERT_TRUE(pid > 0);
    int status = 0;
    (void)waitpid(pid, &status, 0);
    if (WIFEXITED(status)) {
        code = WEXITSTATUS(status);
    } else if (WIFSIGNALED(status)) {
        signalled = true;
        sig = WTERMSIG(status);
    }

    restore_cache_dir(saved_cache_copy);
    free(saved_cache_copy);

    if (signalled) {
        printf("    child killed by signal %d (SIGABRT = the #773 invalid free)\n", sig);
    } else if (code != IDX773_OK) {
        printf("    child exit code %d (71=first index failed, 72=second failed)\n", code);
    }
    ASSERT_FALSE(signalled);
    ASSERT_EQ(code, IDX773_OK);
    PASS();
#endif
}

TEST(index_recovery_parallel_quarantines_crasher) {
#ifdef _WIN32
    SKIP_PLATFORM("parallel-recovery guard needs fork isolation (POSIX-only)");
#else
    char tmp_dir[CBM_SZ_256];
    snprintf(tmp_dir, sizeof(tmp_dir), "/tmp/cbm-idxpar-XXXXXX");
    if (!cbm_mkdtemp(tmp_dir)) {
        FAIL("mkdtemp failed");
    }
    char cache[CBM_SZ_256];
    snprintf(cache, sizeof(cache), "/tmp/cbm-idxpar-cache-XXXXXX");
    if (!cbm_mkdtemp(cache)) {
        FAIL("mkdtemp cache failed");
    }
    const char *saved_cache = getenv("CBM_CACHE_DIR");
    char *saved_cache_copy = saved_cache ? cbm_strdup(saved_cache) : NULL;
    cbm_setenv("CBM_CACHE_DIR", cache, 1);

    char p1[CBM_SZ_512];
    char p2[CBM_SZ_512];
    char pc[CBM_SZ_512];
    snprintf(p1, sizeof(p1), "%s/idxpar_good_a.py", tmp_dir);
    snprintf(p2, sizeof(p2), "%s/idxpar_good_b.py", tmp_dir);
    snprintf(pc, sizeof(pc), "%s/idxpar_crasher.py", tmp_dir);
    FILE *f = fopen(p1, "w");
    ASSERT_NOT_NULL(f);
    fputs("def idxpar_good_fn():\n    return 'ok'\n", f);
    fclose(f);
    f = fopen(p2, "w");
    ASSERT_NOT_NULL(f);
    fputs("def idxpar_good_fn_b():\n    return 'ok'\n", f);
    fclose(f);
    f = fopen(pc, "w");
    ASSERT_NOT_NULL(f);
    fputs("def idxpar_crash_fn():\n    return 'boom'\n", f);
    fclose(f);

    int code = -1;
    bool signalled = false;
    int sig = 0;
    fflush(NULL);
    pid_t pid = fork();
    if (pid == 0) {
        alarm(120); /* generous: three supervised rounds + clean run */
        _exit(idxpar_recovery_check(tmp_dir));
    }
    ASSERT_TRUE(pid > 0);
    int status = 0;
    (void)waitpid(pid, &status, 0);
    if (WIFEXITED(status)) {
        code = WEXITSTATUS(status);
    } else if (WIFSIGNALED(status)) {
        signalled = true;
        sig = WTERMSIG(status);
    }

    char *project = cbm_project_name_from_path(tmp_dir);
    cleanup_project_db(cache, project);
    free(project);
    restore_cache_dir(saved_cache_copy);
    free(saved_cache_copy);
    remove(p1);
    remove(p2);
    remove(pc);
    cbm_rmdir(cache);
    cbm_rmdir(tmp_dir);

    if (signalled) {
        printf("    child killed by signal %d (alarm => recovery loop hang)\n", sig);
    } else if (code != IDXPAR_OK) {
        printf("    child exit code %d (61=ST spawn/RED, 62=null resp, 63=not indexed, "
               "64=no quarantine, 65=innocent hit, 66=good missing)\n",
               code);
    }
    ASSERT_FALSE(signalled);
    ASSERT_EQ(code, IDXPAR_OK);
    PASS();
#endif
}

TEST(index_recovery_quarantines_exit_nonzero) {
#ifdef _WIN32
    SKIP_PLATFORM("parallel-recovery guard needs fork isolation (POSIX-only)");
#else
    char tmp_dir[CBM_SZ_256];
    snprintf(tmp_dir, sizeof(tmp_dir), "/tmp/cbm-idxpar-exit-XXXXXX");
    if (!cbm_mkdtemp(tmp_dir)) {
        FAIL("mkdtemp failed");
    }
    char cache[CBM_SZ_256];
    snprintf(cache, sizeof(cache), "/tmp/cbm-idxpar-exit-cache-XXXXXX");
    if (!cbm_mkdtemp(cache)) {
        FAIL("mkdtemp cache failed");
    }
    const char *saved_cache = getenv("CBM_CACHE_DIR");
    char *saved_cache_copy = saved_cache ? cbm_strdup(saved_cache) : NULL;
    cbm_setenv("CBM_CACHE_DIR", cache, 1);

    char p1[CBM_SZ_512];
    char p2[CBM_SZ_512];
    char pc[CBM_SZ_512];
    snprintf(p1, sizeof(p1), "%s/idxpar_good_a.py", tmp_dir);
    snprintf(p2, sizeof(p2), "%s/idxpar_good_b.py", tmp_dir);
    snprintf(pc, sizeof(pc), "%s/idxpar_exit_nonzero.py", tmp_dir);
    FILE *f = fopen(p1, "w");
    ASSERT_NOT_NULL(f);
    fputs("def idxpar_good_fn():\n    return 'ok'\n", f);
    fclose(f);
    f = fopen(p2, "w");
    ASSERT_NOT_NULL(f);
    fputs("def idxpar_good_fn_b():\n    return 'ok'\n", f);
    fclose(f);
    f = fopen(pc, "w");
    ASSERT_NOT_NULL(f);
    fputs("def idxpar_bad_fn():\n    return 'exit'\n", f);
    fclose(f);

    int code = -1;
    bool signalled = false;
    int sig = 0;
    fflush(NULL);
    pid_t pid = fork();
    if (pid == 0) {
        alarm(120);
        _exit(idxpar_exit_nonzero_recovery_check(tmp_dir));
    }
    ASSERT_TRUE(pid > 0);
    int status = 0;
    (void)waitpid(pid, &status, 0);
    if (WIFEXITED(status)) {
        code = WEXITSTATUS(status);
    } else if (WIFSIGNALED(status)) {
        signalled = true;
        sig = WTERMSIG(status);
    }

    char *project = cbm_project_name_from_path(tmp_dir);
    cleanup_project_db(cache, project);
    free(project);
    restore_cache_dir(saved_cache_copy);
    free(saved_cache_copy);
    remove(p1);
    remove(p2);
    remove(pc);
    cbm_rmdir(cache);
    cbm_rmdir(tmp_dir);

    if (signalled) {
        printf("    child killed by signal %d\n", sig);
    } else if (code != IDXPAR_OK) {
        printf("    child exit code %d\n", code);
    }
    ASSERT_FALSE(signalled);
    ASSERT_EQ(code, IDXPAR_OK);
    PASS();
#endif
}

TEST(index_recovery_systemic_exit_nonzero_gives_up) {
#ifdef _WIN32
    SKIP_PLATFORM("parallel-recovery guard needs fork isolation (POSIX-only)");
#else
    char tmp_dir[CBM_SZ_256];
    snprintf(tmp_dir, sizeof(tmp_dir), "/tmp/cbm-idxpar-sys-XXXXXX");
    if (!cbm_mkdtemp(tmp_dir)) {
        FAIL("mkdtemp failed");
    }
    char cache[CBM_SZ_256];
    snprintf(cache, sizeof(cache), "/tmp/cbm-idxpar-sys-cache-XXXXXX");
    if (!cbm_mkdtemp(cache)) {
        FAIL("mkdtemp cache failed");
    }
    const char *saved_cache = getenv("CBM_CACHE_DIR");
    char *saved_cache_copy = saved_cache ? cbm_strdup(saved_cache) : NULL;
    cbm_setenv("CBM_CACHE_DIR", cache, 1);

    char p1[CBM_SZ_512];
    char p2[CBM_SZ_512];
    snprintf(p1, sizeof(p1), "%s/idxpar_good_a.py", tmp_dir);
    snprintf(p2, sizeof(p2), "%s/idxpar_good_b.py", tmp_dir);
    FILE *f = fopen(p1, "w");
    ASSERT_NOT_NULL(f);
    fputs("def idxpar_good_fn():\n    return 'ok'\n", f);
    fclose(f);
    f = fopen(p2, "w");
    ASSERT_NOT_NULL(f);
    fputs("def idxpar_good_fn_b():\n    return 'ok'\n", f);
    fclose(f);

    int code = -1;
    bool signalled = false;
    int sig = 0;
    fflush(NULL);
    pid_t pid = fork();
    if (pid == 0) {
        alarm(120);
        _exit(idxpar_systemic_exit_nonzero_give_up_check(tmp_dir));
    }
    ASSERT_TRUE(pid > 0);
    int status = 0;
    (void)waitpid(pid, &status, 0);
    if (WIFEXITED(status)) {
        code = WEXITSTATUS(status);
    } else if (WIFSIGNALED(status)) {
        signalled = true;
        sig = WTERMSIG(status);
    }

    char *project = cbm_project_name_from_path(tmp_dir);
    cleanup_project_db(cache, project);
    free(project);
    restore_cache_dir(saved_cache_copy);
    free(saved_cache_copy);
    remove(p1);
    remove(p2);
    cbm_rmdir(cache);
    cbm_rmdir(tmp_dir);

    if (signalled) {
        printf("    child killed by signal %d\n", sig);
    } else if (code != IDXPAR_OK) {
        printf("    child exit code %d\n", code);
    }
    ASSERT_FALSE(signalled);
    ASSERT_EQ(code, IDXPAR_OK);
    PASS();
#endif
}

/* ═══════════════════════════════════════════════════════════════
 *  ignore_worktrees — explicit index_repository on a linked worktree
 * ═══════════════════════════════════════════════════════════════ */

/* An EXPLICIT index_repository call is refused only when ignore_worktrees is on
 * AND repo_path is a linked worktree AND no per-call override was passed. The
 * refusal must never fire for the MAIN checkout — that would break ordinary
 * indexing for anyone enabling the key — and index_worktree=true must escape it.
 *
 * Default-off is the regression class the project guards hardest: with the key
 * unset, a linked worktree still indexes exactly as today.
 *
 * Probe returns a bit set, or a negative fixture-setup code. */
enum {
    IGNORE_WT_REFUSED_WORKTREE = 1, /* expected when the key is on */
    IGNORE_WT_REFUSED_MAIN = 2,     /* BUG if set */
    IGNORE_WT_REFUSED_OVERRIDE = 4, /* BUG if set */
};

#ifndef _WIN32
typedef struct {
    char cache[256];
    char main_repo[512];
    char wt_repo[512];
} ignore_wt_fixture_t;

static void ignore_wt_fixture_cleanup(ignore_wt_fixture_t *fx) {
    if (!fx) {
        return;
    }
    if (fx->main_repo[0]) {
        char prune[1024];
        snprintf(prune, sizeof(prune), "git -C \"%s\" worktree prune >/dev/null 2>&1", fx->main_repo);
        (void)system(prune);
    }
    if (fx->cache[0]) {
        th_rmtree(fx->cache);
    }
}

/* 0 = ready. -1 tmpdir, -2 mkdir, -3 git worktree fixture unavailable. */
static int ignore_wt_fixture_setup(ignore_wt_fixture_t *fx) {
    memset(fx, 0, sizeof(*fx));
    char *raw = th_mktempdir("cbm_ignorewt");
    if (!raw) {
        return -1;
    }
    snprintf(fx->cache, sizeof(fx->cache), "%s", raw);
    snprintf(fx->main_repo, sizeof(fx->main_repo), "%s/main", fx->cache);
    snprintf(fx->wt_repo, sizeof(fx->wt_repo), "%s/wt", fx->cache);
    if (th_mkdir_p(fx->main_repo) != 0) {
        ignore_wt_fixture_cleanup(fx);
        return -2;
    }

    char cmd[2048];
    snprintf(cmd, sizeof(cmd),
             "git -C \"%s\" init -q >/dev/null 2>&1 && "
             "git -C \"%s\" config user.email t@example.com && "
             "git -C \"%s\" config user.name T && touch \"%s/.keep\" && "
             "git -C \"%s\" add .keep && git -C \"%s\" commit -q -m init && "
             "git -C \"%s\" worktree add -q \"%s\" -b wtb",
             fx->main_repo, fx->main_repo, fx->main_repo, fx->main_repo, fx->main_repo,
             fx->main_repo, fx->main_repo, fx->wt_repo);
    if (system(cmd) != 0) {
        ignore_wt_fixture_cleanup(fx);
        return -3;
    }
    return 0;
}

static bool ignore_wt_refused(cbm_mcp_server_t *srv, const char *repo_path, bool override) {
    char args[2048];
    snprintf(args, sizeof(args), "{\"repo_path\":\"%s\"%s}", repo_path,
             override ? ",\"index_worktree\":true" : "");
    char *result = cbm_mcp_handle_tool(srv, "index_repository", args);
    bool refused = result && strstr(result, "ignore_worktrees is enabled") != NULL;
    free(result);
    return refused;
}

static int ignore_worktrees_index_probe(const char *ignore_value) {
    ignore_wt_fixture_t fx;
    int setup = ignore_wt_fixture_setup(&fx);
    if (setup < 0) {
        return setup;
    }

    const char *saved = getenv("CBM_CACHE_DIR");
    char *saved_copy = saved ? strdup(saved) : NULL;
    cbm_setenv("CBM_CACHE_DIR", fx.cache, 1);

    int bits = -4;
    cbm_config_t *cfg = cbm_config_open(fx.cache);
    if (cfg) {
        if (ignore_value) {
            cbm_config_set(cfg, CBM_CONFIG_IGNORE_WORKTREES, ignore_value);
        }
        cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
        if (srv) {
            cbm_mcp_server_set_config(srv, cfg);
            bits = 0;
            if (ignore_wt_refused(srv, fx.wt_repo, false)) {
                bits |= IGNORE_WT_REFUSED_WORKTREE;
            }
            if (ignore_wt_refused(srv, fx.main_repo, false)) {
                bits |= IGNORE_WT_REFUSED_MAIN;
            }
            if (ignore_wt_refused(srv, fx.wt_repo, true)) {
                bits |= IGNORE_WT_REFUSED_OVERRIDE;
            }
            cbm_mcp_server_free(srv);
        }
        cbm_config_close(cfg);
    }

    restore_cache_dir(saved_copy);
    free(saved_copy);
    ignore_wt_fixture_cleanup(&fx);
    return bits;
}

#endif /* !_WIN32 */

TEST(mcp_ignore_worktrees_gates_explicit_index_repository) {
#ifdef _WIN32
    SKIP_PLATFORM("git worktree fixture not implemented for Windows");
#else
    int bits = ignore_worktrees_index_probe("true");
    if (bits == -1) {
        FAIL("th_mktempdir returned NULL");
    }
    if (bits == -2) {
        FAIL("failed to create ignore_worktrees fixture directory");
    }
    if (bits < 0) {
        SKIP_PLATFORM("git worktree add unavailable (git 2.5+ required)");
    }
    /* RED before the gate existed: nothing is ever refused. */
    ASSERT((bits & IGNORE_WT_REFUSED_WORKTREE) != 0);
    ASSERT((bits & IGNORE_WT_REFUSED_MAIN) == 0);
    ASSERT((bits & IGNORE_WT_REFUSED_OVERRIDE) == 0);
    PASS();
#endif /* _WIN32 */
}

/* Default-off pin: key unset, linked worktree still indexes. The gate is
 * opt-in; an unset key must be bit-for-bit today's behaviour. */
TEST(mcp_ignore_worktrees_default_off_still_indexes_worktree) {
#ifdef _WIN32
    SKIP_PLATFORM("git worktree fixture not implemented for Windows");
#else
    int bits = ignore_worktrees_index_probe(NULL);
    if (bits == -1) {
        FAIL("th_mktempdir returned NULL");
    }
    if (bits == -2) {
        FAIL("failed to create ignore_worktrees fixture directory");
    }
    if (bits < 0) {
        SKIP_PLATFORM("git worktree add unavailable (git 2.5+ required)");
    }
    ASSERT((bits & IGNORE_WT_REFUSED_WORKTREE) == 0);
    ASSERT((bits & IGNORE_WT_REFUSED_MAIN) == 0);
    ASSERT((bits & IGNORE_WT_REFUSED_OVERRIDE) == 0);
    PASS();
#endif /* _WIN32 */
}

/* A servable project row is a committed index. user_version stays 0, so a
 * later run cannot take the incremental no-op and skip recording workers. */
static bool mcp_publish_committed_index(const char *root) {
    char *project = root ? cbm_project_name_from_path(root) : NULL;
    cbm_store_t *store = project ? cbm_store_open(project) : NULL;
    bool published = store && cbm_store_upsert_project(store, project, root) == CBM_STORE_OK;
    cbm_store_close(store);
    free(project);
    return published;
}

static int mcp_assert_inprocess_worker_policy(bool committed) {
    char cache[256];
    char repo[512];
    (void)snprintf(cache, sizeof(cache), "%s/cbm-worker-policy-%d-XXXXXX", cbm_tmpdir(),
                   committed ? 1 : 0);
    bool cache_ready = cbm_mkdtemp(cache) != NULL;
    (void)snprintf(repo, sizeof(repo), "%s/repo", cache);
    char source[640];
    (void)snprintf(source, sizeof(source), "%s/main.py", repo);
    bool repo_ready = cache_ready && th_mkdir_p(repo) == 0 &&
                      th_write_file(source, "def background_index():\n    return True\n") == 0;

    mcp_test_env_backup_t environment[] = {
        {.name = "CBM_CACHE_DIR"},
        {.name = "CBM_WORKERS"},
        {.name = "CBM_INDEX_SINGLE_THREAD"},
    };
    bool environment_saved = true;
    for (size_t i = 0; i < sizeof(environment) / sizeof(environment[0]); i++) {
        const char *value = getenv(environment[i].name);
        environment[i].present = value != NULL;
        environment[i].value = value ? strdup(value) : NULL;
        environment_saved = environment_saved && (!value || environment[i].value);
    }
    bool environment_ready = environment_saved && cbm_setenv("CBM_CACHE_DIR", cache, 1) == 0 &&
                             cbm_unsetenv("CBM_WORKERS") == 0 &&
                             cbm_unsetenv("CBM_INDEX_SINGLE_THREAD") == 0;

    bool seeded = !committed;
    cbm_mcp_server_t *server = NULL;
    char *response = NULL;
    if (committed && repo_ready && environment_ready) {
        seeded = mcp_publish_committed_index(repo);
    }
    cbm_pipeline_worker_count_test_reset();
    server = repo_ready && environment_ready && seeded ? cbm_mcp_server_new(NULL) : NULL;
    if (server) {
        char repo_json[512];
        char args[CBM_SZ_1K];
        (void)snprintf(repo_json, sizeof(repo_json), "%s", repo);
        cbm_normalize_path_sep(repo_json);
        (void)snprintf(args, sizeof(args), "{\"_cbm_background\":true,\"repo_path\":\"%s\"}",
                       repo_json);
        response = cbm_mcp_handle_tool(server, "index_repository", args);
        cbm_mcp_server_free(server);
    }
    int selected_workers = cbm_pipeline_worker_count_test_last();
    bool server_ready = server != NULL;
    bool response_ready = response != NULL;

    free(response);
    /* Capture while CBM_WORKERS is still unset. Restoring first makes the
     * expected count follow the lane override instead of this policy. */
    int expected = committed ? cbm_pipeline_background_worker_width(cbm_default_worker_count(true),
                                                                    cbm_default_worker_count(false))
                             : cbm_default_worker_count(true);
    mcp_test_restore_env(environment, sizeof(environment) / sizeof(environment[0]));
    bool cleaned = !cache_ready || th_rmtree(cache) == 0;

    ASSERT_TRUE(cache_ready);
    ASSERT_TRUE(repo_ready);
    ASSERT_TRUE(environment_saved);
    ASSERT_TRUE(environment_ready);
    ASSERT_TRUE(seeded);
    ASSERT_TRUE(server_ready);
    ASSERT_TRUE(response_ready);
    ASSERT_EQ(selected_workers, expected);
    ASSERT_TRUE(cleaned);
    PASS();
}

TEST(mcp_background_flag_fresh_project_uses_full_width) {
    return mcp_assert_inprocess_worker_policy(false);
}

TEST(mcp_background_flag_existing_index_keeps_headroom) {
    return mcp_assert_inprocess_worker_policy(true);
}

/* The containment guard both MCP file-read sinks route through
 * (resolve_snippet_source for get_code_snippet, attach_result_source for
 * search_code). A result path that resolves outside the indexed project root
 * — via a `..` segment or a followed symlink/junction — must be rejected so
 * its contents never reach a tool response. */
extern bool cbm_path_within_root(const char *root_path, const char *abs_path);

TEST(mcp_path_within_root_rejects_escape) {
#ifdef _WIN32
    char root[512];
    char outside[512];
    snprintf(root, sizeof(root), "%s/cbm_pwr_root_XXXXXX", cbm_tmpdir());
    snprintf(outside, sizeof(outside), "%s/cbm_pwr_outside_XXXXXX", cbm_tmpdir());
    ASSERT_NOT_NULL(cbm_mkdtemp(root));
    ASSERT_NOT_NULL(cbm_mkdtemp(outside));

    char inside[700];
    char target[700];
    char junction[700];
    char linked_target[900];
    snprintf(inside, sizeof(inside), "%s/inside.c", root);
    snprintf(target, sizeof(target), "%s/outside.c", outside);
    snprintf(junction, sizeof(junction), "%s/escape", root);
    snprintf(linked_target, sizeof(linked_target), "%s/outside.c", junction);
    FILE *fp = cbm_fopen(inside, "w");
    ASSERT_NOT_NULL(fp);
    fputs("int inside;\n", fp);
    fclose(fp);
    fp = cbm_fopen(target, "w");
    ASSERT_NOT_NULL(fp);
    fputs("int outside;\n", fp);
    fclose(fp);

    /* cbm_tmpdir() can expose the MSYS spelling C:/msys64/...; cmd's mklink
     * builtin treats the slash before "msys64" as another option delimiter.
     * Native backslashes are required only at this cmd.exe fixture boundary. */
    char junction_native[sizeof(junction)];
    char outside_native[sizeof(outside)];
    snprintf(junction_native, sizeof(junction_native), "%s", junction);
    snprintf(outside_native, sizeof(outside_native), "%s", outside);
    for (char *cursor = junction_native; *cursor; cursor++) {
        if (*cursor == '/') {
            *cursor = '\\';
        }
    }
    for (char *cursor = outside_native; *cursor; cursor++) {
        if (*cursor == '/') {
            *cursor = '\\';
        }
    }
    const char *junction_argv[] = {"cmd.exe",       "/d",           "/c", "mklink", "/J",
                                   junction_native, outside_native, NULL};
    bool linked = cbm_exec_no_shell(junction_argv) == 0;

    ASSERT_TRUE(linked);
    ASSERT_TRUE(cbm_path_within_root(root, inside));
    ASSERT_FALSE(cbm_path_within_root(root, target));
    ASSERT_FALSE(cbm_path_within_root(root, linked_target));

    char case_alias[sizeof(root)];
    snprintf(case_alias, sizeof(case_alias), "%s", root);
    char *leaf = strrchr(case_alias, '/');
    char *backslash_leaf = strrchr(case_alias, '\\');
    if (!leaf || (backslash_leaf && backslash_leaf > leaf)) {
        leaf = backslash_leaf;
    }
    leaf = leaf ? leaf + 1 : case_alias;
    if (*leaf >= 'a' && *leaf <= 'z') {
        *leaf = (char)(*leaf - 'a' + 'A');
    } else if (*leaf >= 'A' && *leaf <= 'Z') {
        *leaf = (char)(*leaf - 'A' + 'a');
    }
    ASSERT_TRUE(cbm_path_within_root(case_alias, inside));

    char drive_root[] = {root[0], ':', '\\', '\0'};
    ASSERT_TRUE(((root[0] >= 'A' && root[0] <= 'Z') || (root[0] >= 'a' && root[0] <= 'z')) &&
                root[1] == ':');
    ASSERT_TRUE(cbm_path_within_root(drive_root, inside));

    cbm_rmdir(junction);
    cbm_unlink(inside);
    cbm_unlink(target);
    cbm_rmdir(root);
    cbm_rmdir(outside);
    PASS();
#else
    char root[512];
    snprintf(root, sizeof(root), "%s/cbm_pwr_XXXXXX", cbm_tmpdir());
    if (!cbm_mkdtemp(root)) {
        FAIL("cbm_mkdtemp failed");
    }
    char inside[700];
    snprintf(inside, sizeof(inside), "%s/inside.c", root);
    FILE *fp = fopen(inside, "w");
    ASSERT_NOT_NULL(fp);
    fputs("int x;\n", fp);
    fclose(fp);

    /* The abs_path a sink builds for an in-root result stays contained; a `..`
     * escape to an existing outside file (/etc/hosts) resolves out and must be
     * rejected. */
    char escape[900];
    snprintf(escape, sizeof(escape), "%s/../../../../etc/hosts", root);
    ASSERT_TRUE(cbm_path_within_root(root, inside));
    ASSERT_FALSE(cbm_path_within_root(root, escape));
    ASSERT_FALSE(cbm_path_within_root(root, "/etc/hosts"));
    ASSERT_TRUE(cbm_path_within_root("/", "/etc/hosts"));

    remove(inside);
    cbm_rmdir(root);
    PASS();
#endif
}

/* With no boundary configured at all, index_repository must still refuse roots
 * that are too broad or too sensitive to index as a unit. This is the part that
 * holds out of the box: the paths the advisories actually demonstrate are refused
 * without anyone setting an environment variable first. */
TEST(index_repository_refuses_overbroad_roots_by_default) {
    const char *saved = getenv("CBM_ALLOWED_ROOT");
    char *saved_copy = saved ? strdup(saved) : NULL;
    cbm_unsetenv("CBM_ALLOWED_ROOT");

    cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
    ASSERT_NOT_NULL(srv);

    /* A top-level system tree: refused on breadth, with no configuration. */
    char *resp = cbm_mcp_handle_tool(srv, "index_repository", "{\"repo_path\":\"/etc\"}");
    ASSERT_NOT_NULL(resp);
    ASSERT_TRUE(strstr(resp, "too broad") != NULL);
    free(resp);

    /* The filesystem root is refused outright and is never overridable. */
    resp = cbm_mcp_handle_tool(srv, "index_repository", "{\"repo_path\":\"/\"}");
    ASSERT_NOT_NULL(resp);
    ASSERT_TRUE(strstr(resp, "cannot be indexed") != NULL);
    free(resp);

    cbm_mcp_server_free(srv);
    if (saved_copy) {
        cbm_setenv("CBM_ALLOWED_ROOT", saved_copy, 1);
        free(saved_copy);
    }
    PASS();
}

/* Opt-in workspace boundary: when CBM_ALLOWED_ROOT is set, index_repository
 * must refuse a repo_path that resolves outside it. Unset (the default) imposes
 * no restriction. */
TEST(index_repository_honors_allowed_root) {
    char allowed[512];
    snprintf(allowed, sizeof(allowed), "%s/cbm_allowed_XXXXXX", cbm_tmpdir());
    if (!cbm_mkdtemp(allowed)) {
        FAIL("cbm_mkdtemp failed");
    }
    cbm_setenv("CBM_ALLOWED_ROOT", allowed, 1);

    cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
    char args[1024];
    snprintf(args, sizeof(args),
             "{\"jsonrpc\":\"2.0\",\"id\":88,\"method\":\"tools/call\","
             "\"params\":{\"name\":\"index_repository\","
             "\"arguments\":{\"repo_path\":\"%s/../..\"}}}",
             allowed); /* resolves to a parent, outside the allowed root */
    char *resp = cbm_mcp_server_handle(srv, args);
    ASSERT_NOT_NULL(resp);
    ASSERT_NOT_NULL(strstr(resp, "outside the allowed root"));
    free(resp);

    cbm_unsetenv("CBM_ALLOWED_ROOT");
    cbm_mcp_server_free(srv);
    cbm_rmdir(allowed);
    PASS();
}

TEST(index_repository_relative_path_uses_explicit_session_root) {
    char session_root[512];
    char cache[512];
    snprintf(session_root, sizeof(session_root), "%s/cbm_daemon_session_XXXXXX", cbm_tmpdir());
    snprintf(cache, sizeof(cache), "%s/cbm_daemon_cache_XXXXXX", cbm_tmpdir());
    if (!cbm_mkdtemp(session_root) || !cbm_mkdtemp(cache)) {
        th_rmtree(session_root);
        th_rmtree(cache);
        FAIL("cbm_mkdtemp failed");
    }

    char repo[1024];
    char source[1200];
    snprintf(repo, sizeof(repo), "%s/repo", session_root);
    snprintf(source, sizeof(source), "%s/main.py", repo);
    ASSERT_EQ(th_write_file(source, "def main():\n    return 1\n"), 0);

    const char *saved_cache = getenv("CBM_CACHE_DIR");
    char *saved_cache_copy = saved_cache ? strdup(saved_cache) : NULL;
    const char *saved_supervisor = getenv("CBM_INDEX_SUPERVISOR");
    char *saved_supervisor_copy = saved_supervisor ? strdup(saved_supervisor) : NULL;
    cbm_setenv("CBM_CACHE_DIR", cache, 1);
    cbm_setenv("CBM_INDEX_SUPERVISOR", "0", 1);

    cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
    bool context_set = srv && cbm_mcp_server_set_session_context(srv, session_root, session_root);
    const char request[] = "{\"jsonrpc\":\"2.0\",\"id\":89,\"method\":\"tools/call\","
                           "\"params\":{\"name\":\"index_repository\","
                           "\"arguments\":{\"repo_path\":\"repo\",\"mode\":\"fast\"}}}";
    char *response = context_set ? cbm_mcp_server_handle(srv, request) : NULL;
    bool accepted = response && strstr(response, "outside the allowed root") == NULL &&
                    strstr(response, "\"isError\":true") == NULL;

    char *project = cbm_project_name_from_path(repo);
    char db_path[CBM_SZ_4K];
    snprintf(db_path, sizeof(db_path), "%s/%s.db", cache, project ? project : "missing");
    bool indexed_session_repo = project && cbm_file_size(db_path) >= 0;

    free(response);
    cbm_mcp_server_free(srv);
    cleanup_project_db(cache, project);
    free(project);
    restore_cache_dir(saved_cache_copy);
    free(saved_cache_copy);
    if (saved_supervisor_copy) {
        cbm_setenv("CBM_INDEX_SUPERVISOR", saved_supervisor_copy, 1);
    } else {
        cbm_unsetenv("CBM_INDEX_SUPERVISOR");
    }
    free(saved_supervisor_copy);
    th_rmtree(session_root);
    th_rmtree(cache);

    ASSERT_TRUE(context_set);
    ASSERT_TRUE(accepted);
    ASSERT_TRUE(indexed_session_repo);
    PASS();
}

/* ══════════════════════════════════════════════════════════════════
 *  SUITE
 * ══════════════════════════════════════════════════════════════════ */

/* #2144: async/status need the daemon's job registry. An in-process server
 * (index worker, embedder) has no process that outlives the call, so it must
 * refuse both modes instead of silently running a blocking index. */
TEST(index_repository_async_and_status_refused_without_daemon_issue2144) {
    cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
    ASSERT_NOT_NULL(srv);
    char *async_reply = cbm_mcp_handle_tool(srv, "index_repository",
                                            "{\"repo_path\":\"/nonexistent-2144\","
                                            "\"async\":true}");
    char *status_reply = cbm_mcp_handle_tool(srv, "index_repository",
                                             "{\"repo_path\":\"/nonexistent-2144\","
                                             "\"status\":true}");
    cbm_mcp_server_free(srv);
    ASSERT_NOT_NULL(async_reply);
    ASSERT_NOT_NULL(strstr(async_reply, "\"isError\":true"));
    ASSERT_NOT_NULL(strstr(async_reply, "daemon"));
    ASSERT_NOT_NULL(status_reply);
    ASSERT_NOT_NULL(strstr(status_reply, "\"isError\":true"));
    ASSERT_NOT_NULL(strstr(status_reply, "daemon"));
    free(async_reply);
    free(status_reply);
    PASS();
}

/* #2144: the tool schema advertises both flags and the description explains
 * the deadline problem and the polling pattern. */
TEST(index_repository_schema_documents_async_polling_issue2144) {
    cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
    ASSERT_NOT_NULL(srv);
    char *resp =
        cbm_mcp_server_handle(srv, "{\"jsonrpc\":\"2.0\",\"id\":2144,\"method\":\"tools/list\"}");
    cbm_mcp_server_free(srv);
    ASSERT_NOT_NULL(resp);
    ASSERT_NOT_NULL(strstr(resp, "\"async\":{\"type\":\"boolean\""));
    ASSERT_NOT_NULL(strstr(resp, "\"status\":{\"type\":\"boolean\""));
    ASSERT_NOT_NULL(strstr(resp, "per-call deadline"));
    ASSERT_NOT_NULL(strstr(resp, "poll with status:true"));
    free(resp);
    PASS();
}


SUITE(mcp) {
    RUN_TEST(index_repository_async_and_status_refused_without_daemon_issue2144);
    RUN_TEST(index_repository_schema_documents_async_polling_issue2144);
    /* #518/#519 — BM25 prose search */
    RUN_TEST(mcp_path_within_root_rejects_escape);
    RUN_TEST(index_repository_refuses_overbroad_roots_by_default);
    RUN_TEST(index_repository_honors_allowed_root);

    /* MCP protocol helpers */

    /* Tool handlers */

    /* Tool handlers with validation */

    /* Pipeline-dependent tool handlers */
    RUN_TEST(index_repository_relative_path_uses_explicit_session_root);
    RUN_TEST(index_worker_resource_limit_is_trusted_structured_and_not_retried);
    RUN_TEST(index_worker_limit_never_reported_after_its_own_publication);
    RUN_TEST(sequential_service_edge_props_are_valid_json_issue898);
    RUN_TEST(index_second_inprocess_run_survives_issue773);
    RUN_TEST(index_recovery_parallel_quarantines_crasher);
    RUN_TEST(index_recovery_quarantines_exit_nonzero);
    RUN_TEST(index_recovery_systemic_exit_nonzero_gives_up);
    th_git_config_scope_t git_config = {0};
    if (!th_git_config_isolate(&git_config)) {
        fprintf(stderr, "FAIL: could not isolate fixture Git configuration\n");
        tf_fail_count++;
        return;
    }
    th_git_config_restore(&git_config);

    /* Query store generation freshness */
    /* Query store read-only (data integrity) */

    /* Idle store eviction */


    /* Snippet resolution (port of snippet_test.go) */

    /* ignore_worktrees gate */
    RUN_TEST(mcp_ignore_worktrees_gates_explicit_index_repository);
    RUN_TEST(mcp_ignore_worktrees_default_off_still_indexes_worktree);
    RUN_TEST(mcp_background_flag_fresh_project_uses_full_width);
    RUN_TEST(mcp_background_flag_existing_index_keeps_headroom);

}
