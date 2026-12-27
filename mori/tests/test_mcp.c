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









/* ══════════════════════════════════════════════════════════════════
 *  TOOL HANDLERS (via server_handle)
 * ══════════════════════════════════════════════════════════════════ */






/* ══════════════════════════════════════════════════════════════════
 *  PIPELINE-DEPENDENT TOOL HANDLERS
 * ══════════════════════════════════════════════════════════════════ */



/* ══════════════════════════════════════════════════════════════════
 *  #845 — supervisor gate must not wrap embedders of cbm_mcp_handle_tool
 * ══════════════════════════════════════════════════════════════════ */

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

}
