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






/* ══════════════════════════════════════════════════════════════════
 *  PIPELINE-DEPENDENT TOOL HANDLERS
 * ══════════════════════════════════════════════════════════════════ */



/* ══════════════════════════════════════════════════════════════════
 *  #845 — supervisor gate must not wrap embedders of cbm_mcp_handle_tool
 * ══════════════════════════════════════════════════════════════════ */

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
