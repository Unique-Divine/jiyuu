/*
 * test_daemon_application.c — RED contract for daemon-owned frontend state.
 */
#include "mcp_test_api.h"
#include <yyjson/yyjson.h>
#include "test_framework.h"
#include "test_helpers.h"

#include "cli/cli.h"
#include "daemon/application.h"
#include "daemon/ipc.h"
#include "daemon/project_lock.h"
#include "foundation/compat.h"
#include "foundation/compat_fs.h"
#include "foundation/compat_thread.h"
#include "foundation/log.h"
#include "foundation/platform.h"
#include "foundation/sha256.h"
#include "foundation/subprocess.h"
#include "foundation/workspace.h"
#include "pipeline/pass_cross_repo.h"
#include "pipeline/pipeline.h"
#include "store/graph_mem.h"
#include "store/store.h"
#include "ui/config.h"
#include "watcher/watcher.h"

#include <sqlite3/sqlite3.h>
#include <stdint.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* daemon/host/mod.rs declares the same layouts in Rust. */
_Static_assert(sizeof(cbm_daemon_runtime_service_config_t) == 136, "service config layout");
_Static_assert(sizeof(cbm_daemon_application_config_t) == 64, "application config layout");
_Static_assert(sizeof(cbm_daemon_named_watch_t) == 24, "named watch layout");

/* Observation-wait budget. This is a HANG DETECTOR, not a latency
 * assertion: every waiter returns the moment its condition holds, so green
 * runs never pay it. It must absorb ThreadSanitizer's 5-20x slowdown on a
 * loaded 3-core CI runner — at 2000 ms the cancel-delivery wait lost the
 * tail of that distribution once in seven otherwise-green TSan rounds. */
enum { APP_TEST_TIMEOUT_MS = 10000, APP_TEST_PATH_CAP = 1024 };

static cbm_daemon_runtime_application_session_t *app_test_open(
    const cbm_daemon_runtime_application_callbacks_t *callbacks, cbm_daemon_client_id_t client_id) {
    return callbacks->session_open(callbacks->context, client_id, 1234);
}

static atomic_uint_fast64_t g_app_test_request_token = ATOMIC_VAR_INIT(1);

static cbm_daemon_runtime_application_status_t app_test_request_tagged(
    const cbm_daemon_runtime_application_callbacks_t *callbacks,
    cbm_daemon_runtime_application_session_t *session,
    cbm_daemon_runtime_application_token_t request_token, const uint8_t *request,
    uint32_t request_length, uint8_t **response_out, uint32_t *response_length_out) {
    return callbacks->request(callbacks->context, session, request_token, request, request_length,
                              response_out, response_length_out);
}

static cbm_daemon_runtime_application_status_t app_test_request(
    const cbm_daemon_runtime_application_callbacks_t *callbacks,
    cbm_daemon_runtime_application_session_t *session, const uint8_t *request,
    uint32_t request_length, uint8_t **response_out, uint32_t *response_length_out) {
    cbm_daemon_runtime_application_token_t request_token =
        atomic_fetch_add_explicit(&g_app_test_request_token, 1, memory_order_relaxed);
    return app_test_request_tagged(callbacks, session, request_token, request, request_length,
                                   response_out, response_length_out);
}

static bool app_test_context_request_options(const char *root, const char *allowed,
                                             cbm_mcp_tool_profile_t tool_profile,
                                             const char *hook_event, const char *hook_dialect,
                                             uint8_t **request_out, uint32_t *length_out) {
    size_t root_length = strlen(root);
    size_t allowed_length = allowed ? strlen(allowed) : 0;
    size_t event_length = hook_event ? strlen(hook_event) : 0;
    size_t dialect_length = hook_dialect ? strlen(hook_dialect) : 0;
    size_t total = 19U + root_length + allowed_length + event_length + dialect_length;
    if (root_length == 0 || root_length > UINT32_MAX || allowed_length > UINT32_MAX ||
        event_length > UINT32_MAX || dialect_length > UINT32_MAX || total > UINT32_MAX) {
        return false;
    }
    uint8_t *request = calloc(1, total);
    if (!request) {
        return false;
    }
    request[0] = CBM_DAEMON_APPLICATION_REQUEST_SET_CONTEXT;
    request[1] = (uint8_t)(root_length >> 24);
    request[2] = (uint8_t)(root_length >> 16);
    request[3] = (uint8_t)(root_length >> 8);
    request[4] = (uint8_t)root_length;
    request[5] = allowed ? 1U : 0U;
    request[6] = (uint8_t)(allowed_length >> 24);
    request[7] = (uint8_t)(allowed_length >> 16);
    request[8] = (uint8_t)(allowed_length >> 8);
    request[9] = (uint8_t)allowed_length;
    request[10] = (uint8_t)tool_profile;
    request[11] = (uint8_t)(event_length >> 24);
    request[12] = (uint8_t)(event_length >> 16);
    request[13] = (uint8_t)(event_length >> 8);
    request[14] = (uint8_t)event_length;
    request[15] = (uint8_t)(dialect_length >> 24);
    request[16] = (uint8_t)(dialect_length >> 16);
    request[17] = (uint8_t)(dialect_length >> 8);
    request[18] = (uint8_t)dialect_length;
    memcpy(request + 19, root, root_length);
    if (allowed_length > 0) {
        memcpy(request + 19 + root_length, allowed, allowed_length);
    }
    if (event_length > 0) {
        memcpy(request + 19 + root_length + allowed_length, hook_event, event_length);
    }
    if (dialect_length > 0) {
        memcpy(request + 19 + root_length + allowed_length + event_length, hook_dialect,
               dialect_length);
    }
    *request_out = request;
    *length_out = (uint32_t)total;
    return true;
}

static bool app_test_context_request(const char *root, const char *allowed, uint8_t **request_out,
                                     uint32_t *length_out) {
    return app_test_context_request_options(root, allowed, CBM_MCP_TOOL_PROFILE_ALL, NULL, NULL,
                                            request_out, length_out);
}

static bool app_test_text_request(cbm_daemon_application_request_kind_t kind, const char *text,
                                  uint8_t **request_out, uint32_t *length_out) {
    size_t text_length = strlen(text);
    if (text_length == 0 || text_length >= UINT32_MAX) {
        return false;
    }
    uint8_t *request = malloc(text_length + 1U);
    if (!request) {
        return false;
    }
    request[0] = (uint8_t)kind;
    memcpy(request + 1, text, text_length);
    *request_out = request;
    *length_out = (uint32_t)text_length + 1U;
    return true;
}

static bool app_test_tool_request(const char *tool, const char *args, uint8_t **request_out,
                                  uint32_t *length_out) {
    size_t tool_length = strlen(tool);
    size_t args_length = strlen(args);
    size_t total = 5U + tool_length + args_length;
    if (tool_length == 0 || args_length == 0 || total > UINT32_MAX) {
        return false;
    }
    uint8_t *request = malloc(total);
    if (!request) {
        return false;
    }
    request[0] = CBM_DAEMON_APPLICATION_REQUEST_TOOL;
    request[1] = (uint8_t)(tool_length >> 24);
    request[2] = (uint8_t)(tool_length >> 16);
    request[3] = (uint8_t)(tool_length >> 8);
    request[4] = (uint8_t)tool_length;
    memcpy(request + 5, tool, tool_length);
    memcpy(request + 5 + tool_length, args, args_length);
    *request_out = request;
    *length_out = (uint32_t)total;
    return true;
}

static atomic_int app_test_index_runs;
static atomic_int app_test_index_result;

static int app_test_index_noop(const char *project_name, const char *root_path, void *context) {
    (void)project_name;
    (void)root_path;
    (void)context;
    atomic_fetch_add(&app_test_index_runs, 1);
    return atomic_load(&app_test_index_result);
}

static bool app_test_create_empty_file(const char *path) {
    FILE *file = path ? cbm_fopen(path, "wb") : NULL;
    return file && fclose(file) == 0;
}

enum { APP_FAKE_MAX_ATTEMPTS = 16 };
enum { APP_FAKE_ARGS_CAP = 2048 };

typedef struct {
    atomic_int starts;
    atomic_int cancels;
    atomic_int destroys;
    atomic_bool allow_completion;
    atomic_bool scripted;
    atomic_int hold_destroy_attempt;
    atomic_bool release_destroy;
    cbm_proc_outcome_t outcomes[APP_FAKE_MAX_ATTEMPTS];
    const char *responses[APP_FAKE_MAX_ATTEMPTS];
    char args_json[APP_FAKE_MAX_ATTEMPTS][APP_FAKE_ARGS_CAP];
    bool background_requests[APP_FAKE_MAX_ATTEMPTS];
} app_fake_worker_context_t;

typedef struct {
    app_fake_worker_context_t *context;
    int attempt;
    atomic_bool cancelled;
    cbm_index_worker_result_t result;
} app_fake_worker_t;

static void app_fake_worker_context_init(app_fake_worker_context_t *context) {
    memset(context, 0, sizeof(*context));
    atomic_init(&context->starts, 0);
    atomic_init(&context->cancels, 0);
    atomic_init(&context->destroys, 0);
    atomic_init(&context->allow_completion, false);
    atomic_init(&context->scripted, false);
    atomic_init(&context->hold_destroy_attempt, -1);
    atomic_init(&context->release_destroy, false);
}

static int app_fake_worker_start(void *opaque, const char *args_json, size_t memory_budget_bytes,
                                 const char *marker_file, const char *quarantine_file,
                                 uint64_t duration_origin_ms,
                                 cbm_daemon_application_worker_t *worker_out) {
    (void)duration_origin_ms;
    app_fake_worker_context_t *context = opaque;
    app_fake_worker_t *worker = calloc(1, sizeof(*worker));
    if (!worker) {
        return -1;
    }
    worker->context = context;
    worker->attempt = atomic_fetch_add(&context->starts, 1);
    atomic_init(&worker->cancelled, false);
    worker->result.exit_code = -1;
    if (worker->attempt < APP_FAKE_MAX_ATTEMPTS) {
        (void)snprintf(context->args_json[worker->attempt], APP_FAKE_ARGS_CAP, "%s",
                       args_json ? args_json : "");
        context->background_requests[worker->attempt] =
            cbm_mcp_get_bool_arg(args_json, "_cbm_background");
    }
    *worker_out = worker;
    return 0;
}

static cbm_index_worker_poll_t app_fake_worker_poll(void *opaque,
                                                    cbm_daemon_application_worker_t handle,
                                                    const cbm_index_worker_result_t **result_out) {
    (void)opaque;
    app_fake_worker_t *worker = handle;
    *result_out = NULL;
    if (atomic_load(&worker->cancelled)) {
        worker->result.outcome = CBM_PROC_KILLED;
        worker->result.cancellation_requested = true;
        worker->result.tree_quiesced = true;
        *result_out = &worker->result;
        return CBM_INDEX_WORKER_POLL_TERMINAL;
    }
    if (atomic_load(&worker->context->scripted)) {
        cbm_proc_outcome_t outcome = worker->attempt < APP_FAKE_MAX_ATTEMPTS
                                         ? worker->context->outcomes[worker->attempt]
                                         : CBM_PROC_SPAWN_FAILED;
        worker->result.outcome = outcome;
        worker->result.exit_code = outcome == CBM_PROC_CLEAN ? 0 : -1;
        worker->result.tree_quiesced = true;
        const char *response =
            worker->attempt < APP_FAKE_MAX_ATTEMPTS && worker->context->responses[worker->attempt]
                ? worker->context->responses[worker->attempt]
                : "{\"content\":[{\"type\":\"text\",\"text\":\"{"
                  "\\\"status\\\":\\\"indexed\\\"}\"}]}";
        worker->result.response =
            outcome == CBM_PROC_CLEAN ? cbm_strdup(response) : NULL;
        *result_out = &worker->result;
        return CBM_INDEX_WORKER_POLL_TERMINAL;
    }
    if (atomic_load(&worker->context->allow_completion)) {
        worker->result.outcome = CBM_PROC_CLEAN;
        worker->result.exit_code = 0;
        worker->result.tree_quiesced = true;
        worker->result.response = cbm_strdup(
            "{\"content\":[{\"type\":\"text\",\"text\":\"{\\\"status\\\":\\\"indexed\\\"}\"}]}");
        *result_out = &worker->result;
        return CBM_INDEX_WORKER_POLL_TERMINAL;
    }
    return CBM_INDEX_WORKER_POLL_RUNNING;
}

static bool app_fake_worker_cancel(void *opaque, cbm_daemon_application_worker_t handle) {
    app_fake_worker_context_t *context = opaque;
    app_fake_worker_t *worker = handle;
    bool first = !atomic_exchange(&worker->cancelled, true);
    if (first) {
        atomic_fetch_add(&context->cancels, 1);
    }
    return true;
}

static const char *app_fake_worker_log_path(void *opaque, cbm_daemon_application_worker_t handle) {
    (void)opaque;
    (void)handle;
    return "/tmp/cbm-fake-worker.log";
}

static void app_fake_worker_destroy(void *opaque, cbm_daemon_application_worker_t handle) {
    app_fake_worker_context_t *context = opaque;
    app_fake_worker_t *worker = handle;
    atomic_fetch_add(&context->destroys, 1);
    while (worker->attempt == atomic_load(&context->hold_destroy_attempt) &&
           !atomic_load(&context->release_destroy)) {
        cbm_usleep(1000);
    }
    cbm_index_worker_result_free(&worker->result);
    free(handle);
}

typedef struct {
    cbm_daemon_runtime_application_callbacks_t callbacks;
    cbm_daemon_runtime_application_session_t *session;
    cbm_daemon_runtime_application_token_t request_token;
    const uint8_t *request;
    uint32_t request_length;
    cbm_daemon_runtime_application_status_t status;
    uint8_t *response;
    uint32_t response_length;
    atomic_bool done;
} app_request_thread_t;

static void *app_request_thread(void *opaque) {
    app_request_thread_t *request = opaque;
    request->status =
        request->request_token == CBM_DAEMON_RUNTIME_APPLICATION_TOKEN_INVALID
            ? app_test_request(&request->callbacks, request->session, request->request,
                               request->request_length, &request->response,
                               &request->response_length)
            : app_test_request_tagged(&request->callbacks, request->session, request->request_token,
                                      request->request, request->request_length, &request->response,
                                      &request->response_length);
    atomic_store(&request->done, true);
    return NULL;
}

static bool app_wait_for_atomic_int(atomic_int *value, int expected) {
    uint64_t deadline = cbm_now_ms() + APP_TEST_TIMEOUT_MS;
    while (cbm_now_ms() < deadline) {
        if (atomic_load(value) == expected) {
            return true;
        }
        cbm_usleep(1000);
    }
    return false;
}

static bool app_wait_for_atomic_bool(atomic_bool *value, bool expected) {
    uint64_t deadline = cbm_now_ms() + APP_TEST_TIMEOUT_MS;
    while (cbm_now_ms() < deadline) {
        if (atomic_load(value) == expected) {
            return true;
        }
        cbm_usleep(1000);
    }
    return false;
}

typedef struct {
    bool had_cache;
    char *saved_cache;
    char root[APP_TEST_PATH_CAP];
    char cache[APP_TEST_PATH_CAP];
    char db_path[APP_TEST_PATH_CAP];
    char *project;
    app_fake_worker_context_t fake;
    cbm_store_t *store;
    cbm_watcher_t *watcher;
    cbm_config_t *config;
    cbm_daemon_application_t *application;
    cbm_daemon_runtime_application_callbacks_t callbacks;
    cbm_daemon_runtime_application_session_t *session;
} app_watch_race_fixture_t;

static bool app_watch_race_fixture_init_with_auto_watch(app_watch_race_fixture_t *fixture,
                                                        cbm_daemon_client_id_t client_id,
                                                        bool auto_watch) {
    memset(fixture, 0, sizeof(*fixture));
    app_fake_worker_context_init(&fixture->fake);
    const char *old_cache = getenv("CBM_CACHE_DIR");
    fixture->had_cache = old_cache != NULL;
    fixture->saved_cache = old_cache ? cbm_strdup(old_cache) : NULL;
    bool saved_cache_ok = !fixture->had_cache || fixture->saved_cache;
    (void)snprintf(fixture->root, sizeof(fixture->root), "%s/cbm-app-watch-race-root-XXXXXX",
                   cbm_tmpdir());
    (void)snprintf(fixture->cache, sizeof(fixture->cache), "%s/cbm-app-watch-race-cache-XXXXXX",
                   cbm_tmpdir());
    bool dirs_ok = cbm_mkdtemp(fixture->root) != NULL && cbm_mkdtemp(fixture->cache) != NULL;
    bool env_ok = saved_cache_ok && cbm_setenv("CBM_CACHE_DIR", fixture->cache, 1) == 0;
    fixture->project = dirs_ok ? cbm_project_name_from_path(fixture->root) : NULL;
    if (fixture->project) {
        (void)snprintf(fixture->db_path, sizeof(fixture->db_path), "%s/%s.db", fixture->cache,
                       fixture->project);
    }
    bool db_ok = fixture->project && app_test_create_empty_file(fixture->db_path);
    fixture->config = cbm_config_open(fixture->cache);
    bool config_ok = fixture->config && cbm_config_set(fixture->config, CBM_CONFIG_AUTO_WATCH,
                                                       auto_watch ? "true" : "false") == 0;
    cbm_daemon_application_worker_ops_t worker_ops = {
        .context = &fixture->fake,
        .start = app_fake_worker_start,
        .poll = app_fake_worker_poll,
        .cancel = app_fake_worker_cancel,
        .log_path = app_fake_worker_log_path,
        .destroy = app_fake_worker_destroy,
    };
    fixture->store = cbm_store_open_memory();
    fixture->watcher = cbm_watcher_new(fixture->store, app_test_index_noop, NULL);
    cbm_daemon_application_config_t config = {
        .watcher = fixture->watcher,
        .config = fixture->config,
        .worker_ops = &worker_ops,
    };
    fixture->application = cbm_daemon_application_new(&config);
    fixture->callbacks = cbm_daemon_application_runtime_callbacks(fixture->application);
    if (fixture->application) {
        fixture->session = app_test_open(&fixture->callbacks, client_id);
    }

    uint8_t *context = NULL;
    uint32_t context_length = 0;
    uint8_t *ping = NULL;
    uint32_t ping_length = 0;
    uint8_t *response = NULL;
    uint32_t response_length = 0;
    bool encoded =
        env_ok && dirs_ok && db_ok && config_ok && fixture->store && fixture->watcher &&
        fixture->application && fixture->session &&
        app_test_context_request(fixture->root, fixture->root, &context, &context_length) &&
        app_test_text_request(CBM_DAEMON_APPLICATION_REQUEST_MCP,
                              "{\"jsonrpc\":\"2.0\",\"id\":19,\"method\":\"ping\"}", &ping,
                              &ping_length);
    bool initialized = encoded && app_test_request(&fixture->callbacks, fixture->session, context,
                                                   context_length, &response, &response_length) ==
                                      CBM_DAEMON_RUNTIME_APPLICATION_OK;
    free(response);
    response = NULL;
    response_length = 0;
    initialized = initialized && app_test_request(&fixture->callbacks, fixture->session, ping,
                                                  ping_length, &response, &response_length) ==
                                     CBM_DAEMON_RUNTIME_APPLICATION_OK;
    free(response);
    free(context);
    free(ping);
    return initialized && cbm_watcher_watch_count(fixture->watcher) == (auto_watch ? 1 : 0);
}

static bool app_watch_race_fixture_init(app_watch_race_fixture_t *fixture,
                                        cbm_daemon_client_id_t client_id) {
    return app_watch_race_fixture_init_with_auto_watch(fixture, client_id, true);
}

static bool app_watch_race_fixture_finish(app_watch_race_fixture_t *fixture) {
    if (fixture->session) {
        fixture->callbacks.session_close(fixture->callbacks.context, fixture->session);
        fixture->session = NULL;
    }
    bool stopped = !fixture->application ||
                   cbm_daemon_application_shutdown(fixture->application, APP_TEST_TIMEOUT_MS);
    if (stopped) {
        cbm_daemon_application_free(fixture->application);
        fixture->application = NULL;
        cbm_watcher_stop(fixture->watcher);
        cbm_watcher_free(fixture->watcher);
        fixture->watcher = NULL;
        cbm_store_close(fixture->store);
        fixture->store = NULL;
    }
    if (stopped && fixture->config) {
        cbm_config_close(fixture->config);
        fixture->config = NULL;
    }
    free(fixture->project);
    fixture->project = NULL;
    (void)th_rmtree(fixture->root);
    (void)th_rmtree(fixture->cache);
    bool restored = fixture->saved_cache
                        ? cbm_setenv("CBM_CACHE_DIR", fixture->saved_cache, 1) == 0
                        : (!fixture->had_cache && cbm_unsetenv("CBM_CACHE_DIR") == 0);
    free(fixture->saved_cache);
    fixture->saved_cache = NULL;
    return stopped && restored;
}

static atomic_bool app_reverse_startup_done;
static atomic_bool app_reverse_publish_reached;
static atomic_bool app_reverse_publish_proceed;
static atomic_bool app_reverse_snapshot_deferred;

static void app_reverse_probe_sink(const char *line) {
    if (strstr(line, "cross_repo.recovery_scan_complete")) {
        atomic_store(&app_reverse_startup_done, true);
    } else if (strstr(line, "daemon.index.result")) {
        atomic_store(&app_reverse_publish_reached, true);
        while (!atomic_load(&app_reverse_publish_proceed)) {
            cbm_usleep(1000);
        }
    } else if (strstr(line, "cross_repo.repair_deferred") && strstr(line, "reason=own_snapshot")) {
        atomic_store(&app_reverse_snapshot_deferred, true);
    }
}

static bool app_wait_for_reverse_clear(cbm_store_t *store, const char *project) {
    uint64_t deadline = cbm_now_ms() + APP_TEST_TIMEOUT_MS;
    while (cbm_now_ms() < deadline) {
        cbm_store_read_scope_t *scope = NULL;
        bool pending = true;
        bool read = cbm_cross_repo_open_graph_snapshot(store, &scope) && scope &&
                    cbm_cross_repo_read_reverse_pending(store, project, &pending);
        bool closed = cbm_store_read_scope_close(scope) == CBM_STORE_OK;
        if (read && closed && !pending) {
            return true;
        }
        cbm_usleep(1000);
    }
    return false;
}

static bool app_own_reverse_probe_case(bool new_generation) {
    const char *old_setting = getenv("MORI_PROVIDER_REPAIR");
    char *saved_setting = old_setting ? cbm_strdup(old_setting) : NULL;
    if ((old_setting && !saved_setting) || cbm_setenv("MORI_PROVIDER_REPAIR", "1", 1) != 0) {
        free(saved_setting);
        return false;
    }
    app_watch_race_fixture_t fixture;
    bool ready = app_watch_race_fixture_init_with_auto_watch(&fixture, 4201, false);
    bool restored = saved_setting ? cbm_setenv("MORI_PROVIDER_REPAIR", saved_setting, 1) == 0
                                  : cbm_unsetenv("MORI_PROVIDER_REPAIR") == 0;
    free(saved_setting);
    cbm_store_t *store = ready ? cbm_store_open_path(fixture.db_path) : NULL;
    bool seeded =
        store && cbm_store_upsert_project(store, fixture.project, fixture.root) == CBM_STORE_OK;
    cbm_store_close(store);

    CBMLogLevel old_level = cbm_log_get_level();
    CBMLogFormat old_format = cbm_log_get_format();
    cbm_log_set_level(CBM_LOG_INFO);
    cbm_log_set_format(CBM_LOG_FORMAT_TEXT);
    atomic_store(&app_reverse_startup_done, false);
    atomic_store(&app_reverse_publish_reached, false);
    atomic_store(&app_reverse_publish_proceed, false);
    atomic_store(&app_reverse_snapshot_deferred, false);
    cbm_log_set_sink_ex(app_reverse_probe_sink, CBM_LOG_SINK_REPLACE);
    if (seeded) {
        cbm_daemon_application_set_permanent(fixture.application, true);
    }
    bool startup = seeded && app_wait_for_atomic_bool(&app_reverse_startup_done, true);

    char args[APP_TEST_PATH_CAP * 2];
    (void)snprintf(args, sizeof(args), "{\"repo_path\":\"%s\",\"name\":\"%s\"}", fixture.root,
                   fixture.project ? fixture.project : "");
    uint8_t *tool = NULL;
    uint32_t length = 0;
    bool encoded = startup && app_test_tool_request("index_repository", args, &tool, &length);
    atomic_store(&fixture.fake.hold_destroy_attempt, 0);
    atomic_store(&fixture.fake.allow_completion, true);
    app_request_thread_t request = {
        .callbacks = fixture.callbacks,
        .session = fixture.session,
        .request = tool,
        .request_length = length,
    };
    atomic_init(&request.done, false);
    cbm_thread_t thread;
    bool started = encoded && cbm_thread_create(&thread, 0, app_request_thread, &request) == 0;
    bool held = started && app_wait_for_atomic_int(&fixture.fake.destroys, 1);
    store = held ? cbm_store_open_path(fixture.db_path) : NULL;
    char key[APP_TEST_PATH_CAP];
    (void)snprintf(key, sizeof(key), "cross_repo_peers:%s", fixture.project ? fixture.project : "");
    bool staged = store && cbm_store_meta_put(store, key, "{}") == CBM_STORE_OK;
    (void)snprintf(key, sizeof(key), "cross_repo_reverse_pending:%s",
                   fixture.project ? fixture.project : "");
    staged = staged && cbm_store_meta_put(store, key, "1") == CBM_STORE_OK &&
             (!new_generation || cbm_store_generation_advance(store) == CBM_STORE_OK);
    cbm_store_close(store);
    /* Open the observer before releasing the worker. Reopening on every poll
     * takes the first-access mutex that recovery must acquire without waiting.
     * Each poll still gets a fresh read scope on the same database. */
    cbm_store_t *observer = staged ? cbm_store_open_path_query(fixture.db_path) : NULL;
    atomic_store(&fixture.fake.release_destroy, true);
    bool publishing = started && app_wait_for_atomic_bool(&app_reverse_publish_reached, true);
    bool deferred = false;
    bool replied = false;
    if (staged && publishing) {
        /* The pre-publication generation read has finished. The daemon's
         * next own-marker open will contend on this existing SQLite seam. */
        sqlite3_mutex *first_access = sqlite3_mutex_alloc(SQLITE_MUTEX_STATIC_APP1);
        sqlite3_mutex_enter(first_access);
        atomic_store(&app_reverse_publish_proceed, true);
        deferred = app_wait_for_atomic_bool(&app_reverse_snapshot_deferred, true);
        replied = app_wait_for_atomic_bool(&request.done, true);
        sqlite3_mutex_leave(first_access);
    }
    atomic_store(&app_reverse_publish_proceed, true);
    if (started) {
        (void)cbm_thread_join(&thread);
    }
    bool indexed = replied && request.status == CBM_DAEMON_RUNTIME_APPLICATION_OK &&
                   request.response && strstr((char *)request.response, "indexed");
    bool repaired = deferred && observer && app_wait_for_reverse_clear(observer, fixture.project);
    cbm_store_close(observer);
    free(tool);
    free(request.response);
    bool clean = app_watch_race_fixture_finish(&fixture);
    cbm_log_set_sink(NULL);
    cbm_log_set_format(old_format);
    cbm_log_set_level(old_level);
    return restored && clean && indexed && repaired;
}

TEST(daemon_application_retries_own_reverse_snapshot_after_publication) {
    ASSERT_TRUE(app_own_reverse_probe_case(true));
    PASS();
}

TEST(daemon_application_retries_own_reverse_snapshot_after_noop) {
    ASSERT_TRUE(app_own_reverse_probe_case(false));
    PASS();
}

/* Run index_repository in the session. The fake worker leaves `digest` as the
 * saved hash of one file. */
static bool app_index_with_digest(app_watch_race_fixture_t *fixture, const char *digest) {
    cbm_store_t *store = cbm_store_open_path(fixture->db_path);
    bool ok =
        store && cbm_store_upsert_project(store, fixture->project, fixture->root) == CBM_STORE_OK &&
        cbm_store_upsert_file_hash(store, fixture->project, "a.py", digest, 1, 1) == CBM_STORE_OK;
    cbm_store_close(store);
    char args[APP_TEST_PATH_CAP * 2];
    (void)snprintf(args, sizeof(args), "{\"repo_path\":\"%s\"}", fixture->root);
    uint8_t *tool = NULL;
    uint32_t tool_length = 0;
    uint8_t *response = NULL;
    uint32_t response_length = 0;
    ok = ok && app_test_tool_request("index_repository", args, &tool, &tool_length) &&
         app_test_request(&fixture->callbacks, fixture->session, tool, tool_length, &response,
                          &response_length) == CBM_DAEMON_RUNTIME_APPLICATION_OK &&
         response && strstr((char *)response, "indexed");
    free(tool);
    free(response);
    return ok;
}

/* Poll until the watch has nothing left to do. Returns the index runs. */
static int app_watch_index_runs(app_watch_race_fixture_t *fixture) {
    atomic_store(&app_test_index_runs, 0);
    for (int i = 0; i < 4; i++) {
        cbm_watcher_touch(fixture->watcher, fixture->project);
        (void)cbm_watcher_poll_once(fixture->watcher);
    }
    return atomic_load(&app_test_index_runs);
}

/* The watch of a project starts after its first index and takes the checkout as
 * indexed, so it has to be told about a commit that landed during that run. */
TEST(daemon_application_follows_up_on_an_index_whose_inputs_moved) {
    static const char read_digest[] =
        "1111111111111111111111111111111111111111111111111111111111111111";
    app_watch_race_fixture_t fixture;
    bool ready = app_watch_race_fixture_init(&fixture, 4301);
    atomic_store(&fixture.fake.allow_completion, true);
    char git_init[APP_TEST_PATH_CAP + 32];
    snprintf(git_init, sizeof(git_init), "git -C \"%s\" init -q", fixture.root);
    ready = ready && system(git_init) == 0;

    bool indexed = ready && app_index_with_digest(&fixture, read_digest);
    int after_quiet_run = app_watch_index_runs(&fixture);
    indexed = indexed && app_index_with_digest(&fixture, CBM_FILE_HASH_MOVED);
    int after_moved_run = app_watch_index_runs(&fixture);

    /* A good manual run also ends the count of failed automatic ones. */
    indexed = indexed && th_write_file(TH_PATH(fixture.root, "late.py"), "x = 1\n") == 0;
    atomic_store(&app_test_index_result, -1);
    (void)app_watch_index_runs(&fixture);
    atomic_store(&app_test_index_result, 0);
    int failures = cbm_watcher_index_failure_count(fixture.watcher, fixture.project);
    indexed = indexed && app_index_with_digest(&fixture, read_digest);
    int failures_after = cbm_watcher_index_failure_count(fixture.watcher, fixture.project);
    (void)cbm_unlink(TH_PATH(fixture.root, "late.py"));
    th_rmtree(TH_PATH(fixture.root, ".git"));
    bool clean = app_watch_race_fixture_finish(&fixture);

    ASSERT_TRUE(ready);
    ASSERT_TRUE(indexed);
    ASSERT_EQ(after_quiet_run, 0);
    ASSERT_EQ(after_moved_run, 1);
    ASSERT_TRUE(failures > 0);
    ASSERT_EQ(failures_after, 0);
    ASSERT_TRUE(clean);
    PASS();
}

SUITE(daemon_application) {
    RUN_TEST(daemon_application_retries_own_reverse_snapshot_after_publication);
    RUN_TEST(daemon_application_retries_own_reverse_snapshot_after_noop);
    RUN_TEST(daemon_application_follows_up_on_an_index_whose_inputs_moved);
}
