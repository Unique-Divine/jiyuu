/*
 * mcp.c — MCP server: JSON-RPC 2.0 over stdio with graph tools.
 *
 * Uses yyjson for fast JSON parsing/building.
 */

// operations

#include "mcp/mcp_private.h"
#include "mcp/trace_abi.h"

/* ── Constants ────────────────────────────────────────────────── */

/* Directory permissions: rwxr-xr-x */
#define ADR_DIR_PERMS 0755

/* ── Helpers ────────────────────────────────────────────────────── */

char *cbm_mcp_heap_strdup(const char *s) {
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

char *cbm_mcp_canonicalize_repo_path_if_exists(char *repo_path) {
    if (!repo_path) {
        return NULL;
    }
    bool root_syntax = true;
    for (const char *p = repo_path; *p; p++) {
        if (*p != '/' && *p != '\\' && *p != ':') {
            root_syntax = false;
            break;
        }
    }
    if (root_syntax) {
        return repo_path;
    }

    char real[CBM_SZ_4K];
    /* Wide-path canonicalization: the old _access/_fullpath pair decoded the
     * UTF-8 repo_path through the ANSI codepage and corrupted CJK paths on
     * CJK-locale systems (#973). */
    if (cbm_canonical_path(repo_path, real, sizeof(real))) {
        cbm_normalize_path_sep(real);
        char *canonical = cbm_mcp_heap_strdup(real);
        if (canonical) {
            free(repo_path);
            return canonical;
        }
    }

    return repo_path;
}

bool cbm_mcp_repo_path_is_absolute(const char *path) {
    if (!path || path[0] == '\0') {
        return false;
    }
#ifdef _WIN32
    /* Path separators are normalized before this helper is called. A drive-
     * relative path such as "C:repo" is deliberately not considered absolute. */
    return (path[0] == '/' && path[1] == '/') ||
           (isalpha((unsigned char)path[0]) && path[1] == ':' && path[2] == '/');
#else
    return path[0] == '/';
#endif
}

static bool has_non_ascii_byte(const char *s) {
    for (; *s; s++) {
        if ((unsigned char)*s >= 0x80) {
            return true;
        }
    }
    return false;
}

/* #1827: a bare non-ASCII selector, typically the real folder name of a repo
 * under a CJK path, is encoded exactly like the path segment it came from
 * (non-ASCII bytes -> hex, #571), so the exact/tail lookup matches the stored
 * identity. Stored names never change; ASCII selectors keep their existing
 * validation; a selector that collapses to the "root" fallback is left alone
 * so it never selects the root project. */
static bool bare_project_encoding_usable(const char *encoded) {
    return strcmp(encoded, "root") != 0 && cbm_validate_project_name(encoded);
}

static char *resolve_path_owner(const char *path, char *derived); /* #1690, defined below */

char *cbm_mcp_normalize_project_arg(char *project) {
    if (!project) {
        return project;
    }
    char *normalized = NULL;
    bool bare = !strchr(project, '/') && !strchr(project, '\\');
    if (bare) {
        if (has_non_ascii_byte(project)) {
            normalized = cbm_project_name_sanitize(project);
        }
    } else {
        project = cbm_mcp_canonicalize_repo_path_if_exists(project);
        normalized = cbm_project_name_from_path(project);
        if (normalized) {
            normalized = resolve_path_owner(project, normalized);
        }
    }
    /* Keep exactly one of the two strings and release the other. */
    bool use_normalized = normalized && (!bare || bare_project_encoding_usable(normalized));
    free(use_normalized ? project : normalized);
    return use_normalized ? normalized : project;
}

/* #1025: agents naturally pass the repo FOLDER name ("codebase-memory-mcp"),
 * but indexed project names derive from the full path
 * (E:\project\graph\x -> "E-project-graph-x"), so the exact lookup fails
 * while list_projects clearly shows the project. When no <project>.db exists,
 * scan cache-dir FILENAMES for a segment-aligned tail match ("-<project>.db"):
 * exactly one match adopts the full name; zero or several keep the original so
 * the existing not-found error (which lists all candidates) fires. Filename-
 * level only — internal-name drift stays #704's fallback in cbm_mcp_resolve_store. */
char *cbm_mcp_resolve_project_tail(char *project) {
    if (!project || !cbm_validate_project_name(project)) {
        return project;
    }
    char dir[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir, sizeof(dir));
    char exact[CBM_SZ_2K];
    snprintf(exact, sizeof(exact), "%s/%s.db", dir, project);
    if (cbm_file_exists(exact)) {
        return project; /* exact name — untouched fast path */
    }
    size_t plen = strlen(project);
    char match[CBM_SZ_1K] = "";
    int matches = 0;
    cbm_dir_t *d = cbm_opendir(dir);
    if (!d) {
        return project;
    }
    cbm_dirent_t *entry;
    while ((entry = cbm_readdir(d)) != NULL) {
        const char *n = entry->name;
        size_t len = strlen(n);
        if (!cbm_is_project_index_db(n)) {
            continue;
        }
        size_t stem_len = len - MCP_DB_EXT; /* strip ".db" */
        if (stem_len <= plen + 1 || stem_len >= sizeof(match)) {
            continue;
        }
        if (n[stem_len - plen - 1] != '-' || strncmp(n + stem_len - plen, project, plen) != 0) {
            continue;
        }
        matches++;
        if (matches > 1) {
            break; /* ambiguous — keep the original name */
        }
        memcpy(match, n, stem_len);
        match[stem_len] = '\0';
    }
    cbm_closedir(d);
    if (matches == 1) {
        cbm_log_info("mcp.project_tail_resolved", "passed", project, "resolved", match);
        free(project);
        return cbm_mcp_heap_strdup(match);
    }
    return project;
}

/* Resolve the project argument, accepting the canonical "project" key plus the
 * aliases a caller naturally reaches for (#640): list_projects surfaces the
 * field as "name" and the not-found hint says "pass the project name", so
 * "project_name" is the usual guess; "project_id" / "projectName" are accepted
 * too. NOT bare "name" — index_repository uses "name" for an explicit
 * project-name override. Caller must free() the result. */
char *cbm_mcp_get_project_arg(const char *args_json) {
    char *p = cbm_mcp_get_string_arg(args_json, "project");
    if (!p) {
        p = cbm_mcp_get_string_arg(args_json, "project_name");
    }
    if (!p) {
        p = cbm_mcp_get_string_arg(args_json, "project_id");
    }
    if (!p) {
        p = cbm_mcp_get_string_arg(args_json, "projectName");
    }
    return cbm_mcp_resolve_project_tail(cbm_mcp_normalize_project_arg(p));
}

static cbm_mcp_read_override_fn read_override;
static cbm_mcp_read_override_free_fn read_override_free;

void cbm_mcp_set_read_override(cbm_mcp_read_override_fn handle,
                               cbm_mcp_read_override_free_fn release) {
    read_override = release ? handle : NULL;
    read_override_free = release;
}

char *cbm_mcp_try_read_override(const char *tool, const char *args, const void *options,
                                cbm_store_t *store, const char *project) {
    if (!read_override) {
        return NULL;
    }
    char *payload = read_override(tool, options, store, project);
    if (!payload) {
        return NULL;
    }
    char *result = cbm_mcp_result_from_json(args, payload);
    read_override_free(payload);
    return result;
}

cbm_mcp_server_t *cbm_mcp_server_new(const char *store_path) {
    cbm_mcp_server_t *srv = calloc(CBM_ALLOC_ONE, sizeof(*srv));
    if (!srv) {
        return NULL;
    }
    cbm_mutex_init(&srv->request_scope_mutex);
    atomic_init(&srv->pipeline_cancel_requested, 0);

    /* If a store_path is given, open that project directly.
     * Otherwise, create an in-memory store for test/embedded use. */
    if (store_path) {
        srv->store = cbm_store_open(store_path);
        srv->current_project = cbm_mcp_heap_strdup(store_path);
    } else {
        srv->store = cbm_store_open_memory();
    }
    srv->owns_store = true;
    srv->tool_profile = CBM_MCP_TOOL_PROFILE_ALL;
    srv->architecture_jobs = cbm_architecture_jobs_new();

    return srv;
}

void cbm_mcp_server_set_tool_profile(cbm_mcp_server_t *srv, cbm_mcp_tool_profile_t profile) {
    if (srv) {
        srv->tool_profile = profile;
    }
}

cbm_store_t *cbm_mcp_server_store(cbm_mcp_server_t *srv) {
    return srv ? srv->store : NULL;
}

void cbm_mcp_server_set_project(cbm_mcp_server_t *srv, const char *project) {
    if (!srv) {
        return;
    }
    free(srv->current_project);
    srv->current_project = project ? cbm_mcp_heap_strdup(project) : NULL;
}

void cbm_mcp_server_set_watcher(cbm_mcp_server_t *srv, struct cbm_watcher *w) {
    if (srv) {
        srv->watcher = w;
    }
}

void cbm_mcp_server_set_watch_status_provider(cbm_mcp_server_t *srv, cbm_mcp_watch_status_fn fn,
                                              void *context) {
    if (srv) {
        srv->watch_status_fn = fn;
        srv->watch_status_context = context;
    }
}

void cbm_mcp_server_set_config(cbm_mcp_server_t *srv, struct cbm_config *cfg) {
    if (srv) {
        srv->config = cfg;
    }
}

bool cbm_mcp_server_set_session_context(cbm_mcp_server_t *srv, const char *session_root,
                                        const char *allowed_root) {
    if (!srv || !session_root || session_root[0] == '\0' ||
        strlen(session_root) >= sizeof(srv->session_root)) {
        return false;
    }

    char *project = cbm_project_name_from_path(session_root);
    if (!project || project[0] == '\0' || strlen(project) >= sizeof(srv->session_project)) {
        free(project);
        return false;
    }

    char *allowed_copy = allowed_root ? cbm_mcp_heap_strdup(allowed_root) : NULL;
    if (allowed_root && !allowed_copy) {
        free(project);
        return false;
    }

    snprintf(srv->session_root, sizeof(srv->session_root), "%s", session_root);
    snprintf(srv->session_project, sizeof(srv->session_project), "%s", project);
    free(project);

    free(srv->allowed_root);
    srv->allowed_root = allowed_copy;
    srv->allowed_root_policy_set = true;
    srv->session_detected = true;
    return true;
}

const char *cbm_mcp_server_session_root(const cbm_mcp_server_t *srv) {
    return srv ? srv->session_root : NULL;
}

const char *cbm_mcp_server_session_project(const cbm_mcp_server_t *srv) {
    return srv ? srv->session_project : NULL;
}

const char *cbm_mcp_server_allowed_root(const cbm_mcp_server_t *srv) {
    return srv ? srv->allowed_root : NULL;
}

void cbm_mcp_server_set_index_executor(cbm_mcp_server_t *srv, cbm_mcp_index_executor_fn executor,
                                       void *context) {
    if (srv) {
        srv->index_executor = executor;
        srv->index_executor_context = context;
    }
}

void cbm_mcp_server_set_index_status_provider(cbm_mcp_server_t *srv,
                                              cbm_mcp_index_status_fn provider, void *context) {
    if (srv) {
        srv->index_status_provider = provider;
        srv->index_status_context = context;
    }
}

void cbm_mcp_server_set_index_named_owner(cbm_mcp_server_t *srv,
                                          cbm_mcp_index_named_owner_fn resolve, void *context) {
    if (srv) {
        srv->index_named_owner = resolve;
        srv->index_named_owner_context = context;
    }
}

void cbm_mcp_server_set_project_mutation_guard(cbm_mcp_server_t *srv,
                                               cbm_mcp_project_mutation_begin_fn begin,
                                               cbm_mcp_project_mutation_end_fn end, void *context) {
    if (!srv) {
        return;
    }
    /* A half-configured guard could acquire without releasing (or mutate
     * without acquiring), so accept only complete callback pairs. */
    if ((begin == NULL) != (end == NULL)) {
        return;
    }
    srv->mutation_begin = begin;
    srv->mutation_try_begin = NULL;
    srv->mutation_end = end;
    srv->mutation_context = begin ? context : NULL;
}

void cbm_mcp_server_set_project_mutation_try_guard(
    cbm_mcp_server_t *srv, cbm_mcp_project_mutation_try_begin_fn try_begin) {
    if (srv && srv->mutation_begin) {
        srv->mutation_try_begin = try_begin;
    }
}

bool cbm_mcp_project_mutation_begin(cbm_mcp_server_t *srv, const char *project) {
    return !srv->mutation_begin || srv->mutation_begin(srv->mutation_context, project);
}

bool cbm_mcp_project_mutation_try_begin(cbm_mcp_server_t *srv, const char *project) {
    return !srv->mutation_begin ||
           (srv->mutation_try_begin && srv->mutation_try_begin(srv->mutation_context, project));
}

void cbm_mcp_project_mutation_end(cbm_mcp_server_t *srv, const char *project) {
    if (srv->mutation_end) {
        srv->mutation_end(srv->mutation_context, project);
    }
}

void cbm_mcp_server_free(cbm_mcp_server_t *srv) {
    if (!srv) {
        return;
    }
    cbm_architecture_jobs_free(srv->architecture_jobs);
    if (srv->owns_store && srv->store) {
        cbm_store_close(srv->store);
    }
    free(srv->current_project);
    free(srv->allowed_root);
    free(srv->active_request_id_str);
    cbm_mutex_destroy(&srv->request_scope_mutex);
    free(srv);
}

/* ── Idle store eviction ──────────────────────────────────────── */

void cbm_mcp_server_evict_idle(cbm_mcp_server_t *srv, int timeout_s) {
    if (!srv || !srv->store) {
        return;
    }
    /* Protect initial in-memory stores that were never accessed via a named project.
     * store_last_used stays 0 until cbm_mcp_resolve_store is called with a non-NULL project. */
    if (srv->store_last_used == 0) {
        return;
    }

    time_t now = time(NULL);
    if ((now - srv->store_last_used) < timeout_s) {
        return;
    }

    if (srv->owns_store) {
        cbm_store_close(srv->store);
    }
    srv->store = NULL;
    free(srv->current_project);
    srv->current_project = NULL;
    srv->store_last_used = 0;
}

bool cbm_mcp_server_has_cached_store(cbm_mcp_server_t *srv) {
    return (srv && srv->store != NULL) != 0;
}

bool cbm_mcp_server_release_pristine_memory_store(cbm_mcp_server_t *srv) {
    const char *db_path = srv && srv->store ? cbm_store_db_path(srv->store) : NULL;
    if (!srv || !srv->owns_store || !srv->store || srv->current_project ||
        srv->store_last_used != 0 || db_path != NULL) {
        return false;
    }
    cbm_store_close(srv->store);
    srv->store = NULL;
    return true;
}

bool cbm_mcp_server_cancel_active(cbm_mcp_server_t *srv) {
    if (!srv) {
        return false;
    }
    cbm_mutex_lock(&srv->request_scope_mutex);
    bool active = srv->request_scope_depth != 0;
    if (active) {
        atomic_store_explicit(&srv->pipeline_cancel_requested, 1, memory_order_release);
    }
    cbm_mutex_unlock(&srv->request_scope_mutex);
    return active;
}

bool cbm_mcp_server_request_scope_begin(cbm_mcp_server_t *srv) {
    if (!srv) {
        return false;
    }
    cbm_mutex_lock(&srv->request_scope_mutex);
    bool available = srv->request_scope_depth < UINT_MAX;
    if (available) {
        if (srv->request_scope_depth == 0) {
            atomic_store_explicit(&srv->pipeline_cancel_requested, 0, memory_order_release);
        }
        srv->request_scope_depth++;
    }
    cbm_mutex_unlock(&srv->request_scope_mutex);
    return available;
}

void cbm_mcp_server_request_scope_end(cbm_mcp_server_t *srv) {
    if (!srv) {
        return;
    }
    cbm_mutex_lock(&srv->request_scope_mutex);
    if (srv->request_scope_depth > 0) {
        srv->request_scope_depth--;
        if (srv->request_scope_depth == 0) {
            atomic_store_explicit(&srv->pipeline_cancel_requested, 0, memory_order_release);
        }
    }
    cbm_mutex_unlock(&srv->request_scope_mutex);
}

bool cbm_mcp_request_cancelled(const cbm_mcp_server_t *srv) {
    return srv && atomic_load_explicit(&srv->pipeline_cancel_requested, memory_order_acquire) != 0;
}

void cbm_mcp_server_set_quarantine_test_hook(cbm_mcp_server_t *srv,
                                             cbm_mcp_quarantine_test_hook_fn hook, void *context) {
    if (!srv) {
        return;
    }
    srv->quarantine_test_hook = hook;
    srv->quarantine_test_context = context;
}

void cbm_mcp_server_set_command_test_hook(cbm_mcp_server_t *srv, cbm_mcp_command_test_hook_fn hook,
                                          void *context) {
    if (!srv) {
        return;
    }
    srv->command_test_hook = hook;
    srv->command_test_context = context;
}

bool cbm_mcp_command_allowed(cbm_mcp_server_t *srv, const char *command) {
    return !srv->command_test_hook || srv->command_test_hook(srv->command_test_context, command);
}

void cbm_mcp_server_set_search_output_limit_for_test(cbm_mcp_server_t *srv, size_t limit) {
    if (srv) {
        srv->search_output_limit_override = limit;
    }
}

void cbm_mcp_server_set_search_scan_command_for_test(cbm_mcp_server_t *srv, const char *command) {
    if (srv) {
        srv->search_scan_command_override = command;
    }
}

void cbm_mcp_server_set_search_scan_timeout_for_test(cbm_mcp_server_t *srv, uint64_t timeout_ms,
                                                     bool override_set) {
    if (srv) {
        srv->search_scan_timeout_override_ms = timeout_ms;
        srv->search_scan_timeout_override_set = override_set;
    }
}

void cbm_mcp_server_set_search_scratch_dir_for_test(cbm_mcp_server_t *srv, const char *dir) {
    if (srv) {
        srv->search_scratch_dir_override = dir;
    }
}

void cbm_mcp_read_search_overrides(const cbm_mcp_server_t *srv, cbm_mcp_search_overrides_t *out) {
    *out = (cbm_mcp_search_overrides_t){
        .output_limit = srv->search_output_limit_override,
        .timeout_ms = srv->search_scan_timeout_override_ms,
        .scan_command = srv->search_scan_command_override,
        .scratch_parent =
            srv->search_scratch_dir_override ? srv->search_scratch_dir_override : cbm_tmpdir(),
        .timeout_set = srv->search_scan_timeout_override_set,
    };
}
#ifdef CBM_ENABLE_TEST_SEAMS
void cbm_mcp_server_set_snapshot_read_test_hook(cbm_mcp_server_t *srv,
                                                cbm_mcp_snapshot_read_test_hook_fn hook,
                                                void *context) {
    if (!srv) {
        return;
    }
    srv->snapshot_read_test_hook = hook;
    srv->snapshot_read_test_context = context;
}

bool cbm_mcp_run_snapshot_read_test_hook(cbm_mcp_server_t *srv, const char *absolute_path) {
    return !srv->snapshot_read_test_hook ||
           srv->snapshot_read_test_hook(srv->snapshot_read_test_context, absolute_path);
}

void cbm_mcp_server_set_snippet_capture_test_hook(cbm_mcp_server_t *srv,
                                                  cbm_mcp_snippet_capture_test_hook_fn hook,
                                                  void *context) {
    if (!srv) {
        return;
    }
    srv->snippet_capture_test_hook = hook;
    srv->snippet_capture_test_context = context;
}

void cbm_mcp_run_snippet_capture_test_hook(cbm_mcp_server_t *srv, const char *rel_path) {
    if (srv->snippet_capture_test_hook) {
        srv->snippet_capture_test_hook(srv->snippet_capture_test_context, rel_path);
    }
}

void cbm_mcp_server_set_project_scan_test_hook(cbm_mcp_server_t *srv,
                                               cbm_mcp_project_scan_test_hook_fn hook,
                                               void *context) {
    if (!srv) {
        return;
    }
    srv->project_scan_test_hook = hook;
    srv->project_scan_test_context = context;
}
#endif

/* ── Cache dir + project DB path helpers ───────────────────────── */

/* Returns the cache directory. Writes to buf, returns buf for convenience. */
const char *cbm_mcp_cache_dir(char *buf, size_t bufsz) {
    const char *dir = cbm_resolve_cache_dir();
    if (!dir) {
        dir = cbm_tmpdir();
    }
    snprintf(buf, bufsz, "%s", dir);
    return buf;
}

/* Returns full .db path for a project: <cache_dir>/<project>.db */
const char *cbm_mcp_project_db_path(const char *project, char *buf, size_t bufsz) {
    if (!cbm_validate_project_name(project)) {
        buf[0] = '\0';
        return buf;
    }
    char dir[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir, sizeof(dir));
    snprintf(buf, bufsz, "%s/%s.db", dir, project);
    return buf;
}

/* ── Store resolution ──────────────────────────────────────────── */

/* Read the sole INTERNAL project name from a .db file at full_path.
 * Opens the file query-mode (no create) and succeeds ONLY when the db holds
 * exactly one project row with a non-empty name — this filters ghost/empty
 * /corrupt dbs (0-byte file, missing `projects` table, or >1 row). On success
 * the internal name is copied into name_out; if out_store is non-NULL the open
 * handle is transferred to the caller (who must cbm_store_close it). On failure
 * the store is always closed. Defined below. */
static bool db_internal_project_name(const char *full_path, char *name_out, size_t name_sz,
                                     cbm_store_t **out_store);

/* #704 fallback: scan the cache dir for the db whose sole internal project name
 * equals `project`, returning an open store handle (caller owns it) or NULL.
 * Used only when <project>.db is absent or its internal name differs from the
 * passed name (drifted filename). Defined below. */
static cbm_store_t *resolve_store_fallback_scan(cbm_mcp_server_t *srv, const char *project);

static bool reserve_unique_corrupt_pending(const char *path, char *pending, size_t pending_size,
                                           char *backup, size_t backup_size) {
    static atomic_uint_fast64_t sequence = 0;
    for (unsigned int attempt = 0; attempt < 128; attempt++) {
        uint64_t token = cbm_now_ns() ^ ((uint64_t)(unsigned int)getpid() << 32) ^
                         atomic_fetch_add_explicit(&sequence, 1, memory_order_relaxed);
        int backup_written =
            snprintf(backup, backup_size, "%s.corrupt.%016llx", path, (unsigned long long)token);
        int pending_written = snprintf(pending, pending_size, "%s.corrupt.pending.%016llx", path,
                                       (unsigned long long)token);
        if (backup_written <= 0 || (size_t)backup_written >= backup_size || pending_written <= 0 ||
            (size_t)pending_written >= pending_size) {
            return false;
        }
        if (cbm_file_exists(backup)) {
            continue;
        }
#ifdef _WIN32
        wchar_t *wide = cbm_path_to_wide(pending);
        HANDLE file = wide ? CreateFileW(wide, GENERIC_READ | GENERIC_WRITE, 0, NULL, CREATE_NEW,
                                         FILE_ATTRIBUTE_NORMAL, NULL)
                           : INVALID_HANDLE_VALUE;
        DWORD create_error = file == INVALID_HANDLE_VALUE ? GetLastError() : ERROR_SUCCESS;
        free(wide);
        if (file != INVALID_HANDLE_VALUE) {
            CloseHandle(file);
            return true;
        }
        if (create_error != ERROR_FILE_EXISTS && create_error != ERROR_ALREADY_EXISTS) {
            return false;
        }
#else
        int fd = open(pending, O_WRONLY | O_CREAT | O_EXCL, 0600);
        if (fd >= 0) {
            (void)close(fd);
            return true;
        }
        if (errno != EEXIST) {
            return false;
        }
#endif
    }
    return false;
}

static void discard_corrupt_pending(const char *pending) {
    if (!pending) {
        return;
    }
    (void)cbm_remove_db_sidecars(pending);
    (void)cbm_unlink(pending);
}

#ifndef _WIN32
static bool sync_parent_directory(const char *path) {
    char directory[CBM_SZ_2K];
    int written = snprintf(directory, sizeof(directory), "%s", path ? path : "");
    if (written <= 0 || (size_t)written >= sizeof(directory)) {
        return false;
    }
    char *slash = strrchr(directory, '/');
    if (!slash) {
        snprintf(directory, sizeof(directory), ".");
    } else if (slash == directory) {
        slash[1] = '\0';
    } else {
        *slash = '\0';
    }
    int fd = open(directory, O_RDONLY | O_DIRECTORY);
    if (fd < 0) {
        return false;
    }
    int rc;
    do {
        rc = fsync(fd);
    } while (rc != 0 && errno == EINTR);
    (void)close(fd);
    return rc == 0;
}
#endif

/* Publish only a fully closed SQLite snapshot, without ever replacing a prior
 * recovery file. POSIX link() and Windows MoveFileExW without REPLACE are
 * atomic no-clobber operations within the cache directory. */
static bool publish_corrupt_backup(const char *pending, const char *backup) {
#ifdef _WIN32
    wchar_t *wide_pending = cbm_path_to_wide(pending);
    wchar_t *wide_backup = cbm_path_to_wide(backup);
    bool published = wide_pending && wide_backup &&
                     MoveFileExW(wide_pending, wide_backup, MOVEFILE_WRITE_THROUGH) != 0;
    free(wide_pending);
    free(wide_backup);
    return published;
#else
    if (link(pending, backup) != 0) {
        return false;
    }
    if (!sync_parent_directory(backup)) {
        (void)cbm_unlink(backup);
        return false;
    }
    /* A crash before this cleanup merely leaves a second link to the same
     * complete snapshot; the published recovery generation is already safe. */
    (void)cbm_unlink(pending);
    (void)sync_parent_directory(backup);
    return true;
#endif
}

static bool quarantine_step_allowed(cbm_mcp_server_t *srv, const char *step) {
    return !srv || !srv->quarantine_test_hook ||
           srv->quarantine_test_hook(srv->quarantine_test_context, step);
}

/* Create one transactionally consistent, self-contained recovery snapshot
 * (SQLite backup incorporates committed WAL frames), publish it atomically,
 * and only then remove the corrupt live generation. A crash can therefore
 * leave the live DB, the completed backup, or both, but never destroys the
 * only recoverable generation. */
static bool quarantine_corrupt_store(cbm_mcp_server_t *srv, const char *project, const char *path,
                                     char *backup_out, size_t backup_out_size) {
    char backup[CBM_SZ_2K];
    char pending[CBM_SZ_2K];
    /* #1425 belt-and-braces: an empty store path would render the backup as a
     * bare relative ".corrupt.<hex>" in the process cwd. There is nothing at
     * such a path worth quarantining. */
    if (!path || !path[0]) {
        cbm_log_error("store.auto_clean_failed", "project", project, "path", "", "reason",
                      "empty store path");
        return false;
    }
    if (!reserve_unique_corrupt_pending(path, pending, sizeof(pending), backup, sizeof(backup))) {
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "cannot reserve unique backup");
        return false;
    }

    if (cbm_store_backup_path(path, pending) != CBM_STORE_OK ||
        cbm_store_prepare_path_for_replace(pending) != CBM_STORE_OK) {
        discard_corrupt_pending(pending);
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "cannot create self-contained recovery snapshot");
        return false;
    }

    cbm_store_t *snapshot = cbm_store_open_path_query(pending);
    if (!snapshot) {
        discard_corrupt_pending(pending);
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "recovery snapshot cannot be reopened");
        return false;
    }
    cbm_store_close(snapshot);

    if (!quarantine_step_allowed(srv, "before_snapshot_publish") ||
        !publish_corrupt_backup(pending, backup)) {
        discard_corrupt_pending(pending);
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "cannot atomically publish recovery snapshot");
        return false;
    }
    discard_corrupt_pending(pending);

    if (!quarantine_step_allowed(srv, "after_snapshot_publish")) {
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "backup complete; live generation retained", "backup", backup);
        return false;
    }

    if (cbm_unlink(path) != 0 && errno != ENOENT) {
        cbm_log_error("store.auto_clean_failed", "project", project, "path", path, "reason",
                      "backup complete; live database removal failed", "backup", backup);
        return false;
    }
    if (cbm_remove_db_sidecars(path) != 0) {
        cbm_log_error("store.auto_clean_sidecars", "project", project, "path", path, "reason",
                      "backup complete; stale sidecar cleanup deferred");
    }

    if (backup_out && backup_out_size > 0) {
        snprintf(backup_out, backup_out_size, "%s", backup);
    }
    return true;
}

cbm_store_t *cbm_mcp_resolve_store_internal(cbm_mcp_server_t *srv, const char *project,
                                            bool mutation_already_held, bool nonblocking_recovery,
                                            store_recovery_status_t *recovery_status,
                                            bool allow_autorecovery) {
    if (recovery_status) {
        *recovery_status = STORE_RECOVERY_NONE;
    }
    srv->readonly_resolve_hit_corrupt = false;
    srv->readonly_corrupt_project[0] = '\0';
    if (!project) {
        return NULL; /* project is required — no implicit fallback */
    }

    srv->store_last_used = time(NULL);

    /* Already open for this project? */
    if (srv->current_project && strcmp(srv->current_project, project) == 0 && srv->store) {
        return srv->store;
    }

    /* Close old store */
    if (srv->owns_store && srv->store) {
        cbm_store_close(srv->store);
        srv->store = NULL;
    }

    /* Open project's .db file — query-only open (no SQLITE_OPEN_CREATE) to
     * prevent ghost .db file creation for unknown/unindexed projects.
     * #1425: an invalid project name yields an empty path. SQLite opens ""
     * as an anonymous temp db, which then fails the integrity check and
     * quarantines a db that never existed — as a RELATIVE .corrupt.<hex>
     * file in the daemon's cwd. Skip the direct open entirely; the fallback
     * scan below still resolves legacy dbs whose internal name predates
     * validation. */
    char path[CBM_SZ_1K];
    cbm_mcp_project_db_path(project, path, sizeof(path));
    srv->store = path[0] ? cbm_store_open_path_query(path) : NULL;
    if (srv->store) {
        /* Query-only resolve: classify a failed integrity check without any
         * mutation — no lease, no quarantine. A corrupt database is reported
         * and left in place for a write-side open (index_repository) to
         * quarantine and rebuild; that is what keeps the ten read-only
         * tools' readOnlyHint=true honest. A transient failure (lock, IO, or
         * the shallow check's own prepare-error-as-corrupt blind spot) is
         * answered as busy and retried by the next resolve. */
        if (!allow_autorecovery && !cbm_store_check_integrity(srv->store)) {
            cbm_store_close(srv->store);
            srv->store = NULL;
            srv->store = cbm_store_open_path_query(path);
            cbm_integrity_verdict_t verdict = srv->store
                                                  ? cbm_store_check_integrity_verdict(srv->store)
                                                  : CBM_INTEGRITY_TRANSIENT;
            if (srv->store) {
                cbm_store_close(srv->store);
                srv->store = NULL;
            }
            if (verdict == CBM_INTEGRITY_CORRUPT) {
                srv->readonly_resolve_hit_corrupt = true;
                snprintf(srv->readonly_corrupt_project, sizeof(srv->readonly_corrupt_project), "%s",
                         project);
                cbm_log_warn("store.corrupt_readonly", "project", project, "path", path, "action",
                             "left in place for a write-side rebuild");
                if (recovery_status) {
                    *recovery_status = STORE_RECOVERY_CORRUPT;
                }
            } else if (recovery_status) {
                *recovery_status = STORE_RECOVERY_BUSY;
            }
            return NULL;
        }
        /* Check DB integrity — back up (never silently delete) a corrupt DB */
        if (!cbm_store_check_integrity(srv->store)) {
            cbm_store_close(srv->store);
            srv->store = NULL;
            bool mutation_acquired = mutation_already_held;
            if (!mutation_acquired) {
                mutation_acquired = nonblocking_recovery
                                        ? cbm_mcp_project_mutation_try_begin(srv, project)
                                        : cbm_mcp_project_mutation_begin(srv, project);
            }
            if (!mutation_acquired) {
                if (nonblocking_recovery && recovery_status) {
                    *recovery_status = srv->mutation_try_begin
                                           ? STORE_RECOVERY_BUSY
                                           : STORE_RECOVERY_TRY_GUARD_UNAVAILABLE;
                }
                return NULL;
            }

            /* The lease may have waited behind a publisher. Re-open and trust
             * only the current generation, never the stale pre-wait verdict.
             * Use the verdict API here — this is the point that decides whether
             * a healthy DB gets quarantined. The plain bool check cannot tell
             * corruption from a transient SQLITE_BUSY race (#1206: concurrent
             * instances quarantining each other's DBs) and does not run
             * quick_check, so page-torn DBs with an intact projects table sail
             * through (#1037). Only a confirmed CORRUPT verdict is quarantined;
             * TRANSIENT (lock/IO) falls through and retries on next access. */
            srv->store = cbm_store_open_path_query(path);
            cbm_integrity_verdict_t verdict = srv->store
                                                  ? cbm_store_check_integrity_verdict(srv->store)
                                                  : CBM_INTEGRITY_TRANSIENT;
            bool current_valid = (verdict == CBM_INTEGRITY_OK);
            if (verdict == CBM_INTEGRITY_TRANSIENT) {
                /* The DB could not be conclusively evaluated (lock contention,
                 * busy writer, IO hiccup). Do NOT quarantine — close and let
                 * the next resolve retry. A spurious quarantine here is exactly
                 * what destroys healthy DBs under concurrent access. */
                cbm_store_close(srv->store);
                srv->store = NULL;
                if (recovery_status) {
                    *recovery_status = STORE_RECOVERY_BUSY;
                }
                if (!mutation_already_held) {
                    cbm_mcp_project_mutation_end(srv, project);
                }
                return NULL;
            }
            if (!current_valid) {
                cbm_store_close(srv->store);
                srv->store = NULL;
                char backup[CBM_SZ_2K] = {0};
                bool quarantined =
                    quarantine_corrupt_store(srv, project, path, backup, sizeof(backup));
                cbm_log_error("store.auto_clean", "project", project, "path", path, "action",
                              quarantined ? "corrupt generation quarantined"
                                          : "corrupt generation preserved",
                              "backup", quarantined ? backup : "none");
            }
            if (!mutation_already_held) {
                cbm_mcp_project_mutation_end(srv, project);
            }
            if (!srv->store) {
                return NULL;
            }
        }

        /* Verify the project actually exists in this database.
         * A .db file may exist but be empty (e.g., after delete_project on
         * Linux where unlink defers actual removal). Opening an empty/deleted
         * store without closing it leaks the SQLite connection. */
        cbm_project_t proj_verify = {0};
        if (cbm_store_get_project(srv->store, project, &proj_verify) == CBM_STORE_OK) {
            cbm_project_free_fields(&proj_verify);
            srv->owns_store = true;
            free(srv->current_project);
            srv->current_project = cbm_mcp_heap_strdup(project);
            return srv->store; /* fast path: filename == internal name */
        }
        /* #704: <project>.db exists but its INTERNAL project name differs from
         * the passed name (a copied/renamed db, or a legacy '.'-vs-'-' username
         * twin). Close it and fall through to the cache-dir scan below. */
        cbm_store_close(srv->store);
        srv->store = NULL;
    }

    /* #704 fallback: either <project>.db is absent or its internal name drifted
     * from its filename. Node rows are keyed on the INTERNAL name (== the passed
     * name, since list_projects now advertises internal names), so scan the
     * cache dir for the db whose sole internal project name equals `project` and
     * adopt it. Runs ONLY on the fallback — the common fast path is unchanged.
     * No match → NULL (a genuine typo stays not-found). */
    cbm_store_t *scanned = resolve_store_fallback_scan(srv, project);
    if (scanned) {
        srv->store = scanned;
        srv->owns_store = true;
        free(srv->current_project);
        srv->current_project = cbm_mcp_heap_strdup(project);
    }

    return srv->store;
}

cbm_store_t *cbm_mcp_resolve_store(cbm_mcp_server_t *srv, const char *project) {
    /* Query-only callers (every read tool): strictly non-mutating resolve. */
    cbm_store_t *store = cbm_mcp_resolve_store_internal(srv, project, false, false, NULL, false);
    if (store && srv->read_batch_tool) {
        (void)cbm_store_read_batch_begin(store);
    }
    return store;
}

/* Forward decl: defined below with the other cache-directory scans. */
static bool project_scan_should_stop(cbm_mcp_server_t *srv, const char *db_file);

/* Scan cache dir for .db files, writing comma-separated quoted names into out.
 * Returns the number of projects found. It opens every project database, so
 * it stops like the other cache scans once the request is cancelled and sets
 * *cancelled (#2796). srv may be NULL (no request scope). */
static int collect_db_project_names(cbm_mcp_server_t *srv, const char *dir_path, char *out,
                                    size_t out_sz, bool *cancelled) {
    int count = 0;
    int offset = 0;
    cbm_dir_t *d = cbm_opendir(dir_path);
    if (!d) {
        return 0;
    }
    cbm_dirent_t *entry;
    while ((entry = cbm_readdir(d)) != NULL) {
        const char *n = entry->name;
        if (!cbm_is_project_index_db(n)) {
            continue;
        }
        if (project_scan_should_stop(srv, n)) {
            *cancelled = true;
            break;
        }
        /* #704: advertise the db's INTERNAL project name, not its filename, and
         * skip ghost/empty/corrupt dbs — so the hint lists names the user can
         * actually pass to resolve a store. */
        char full_path[CBM_SZ_2K];
        snprintf(full_path, sizeof(full_path), "%s/%s", dir_path, n);
        char iname[CBM_SZ_1K];
        if (!db_internal_project_name(full_path, iname, sizeof(iname), NULL)) {
            continue;
        }
        /* Element-boundary write: only emit this name if the WHOLE element —
         * optional leading comma + "iname" — plus the NUL fits in what remains.
         * Never truncate mid-token; a partial name would corrupt the JSON array
         * (issue #235). Stop cleanly at the last name that fits: the array then
         * always holds complete names and `count` == its length. */
        size_t off = (size_t)offset;
        size_t need = strlen(iname) + 2 /* quotes */ + (count > 0 ? 1u : 0u) /* comma */;
        if (off + need + 1 > out_sz) {
            break; /* would not fit entirely — stop at this element boundary */
        }
        if (count > 0) {
            out[offset++] = ',';
        }
        int wrote = snprintf(out + offset, out_sz - (size_t)offset, "\"%s\"", iname);
        if (wrote > 0) {
            offset += wrote; /* guaranteed to fit (checked above) — no truncation */
        }
        count++;
    }
    cbm_closedir(d);
    return count;
}

/* Build a helpful error listing available projects. Caller must free() result.
 * srv may be NULL (no request scope). A cancelled request gets the bare reason:
 * a partial list would mislead, and nobody is waiting for it (#2796). */
char *cbm_mcp_build_project_list_error(cbm_mcp_server_t *srv, const char *reason) {
    char dir_path[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir_path, sizeof(dir_path));

    char projects[CBM_SZ_4K] = "";
    bool cancelled = false;
    int count = collect_db_project_names(srv, dir_path, projects, sizeof(projects), &cancelled);

    enum { ERR_BUF_SZ = 5120 };
    char buf[ERR_BUF_SZ];
    if (cancelled) {
        snprintf(buf, sizeof(buf), "{\"error\":\"%s\"}", reason);
    } else if (count > 0) {
        /* #1690: say how to pick the project, so an agent that guessed a repo
         * or folder name can recover instead of dropping the graph. */
        snprintf(buf, sizeof(buf),
                 "{\"error\":\"%s\",\"hint\":\"Use list_projects and pass the name whose "
                 "root_path contains your working directory (or that absolute directory) as "
                 "the \\\"project\\\" argument; never a repo or folder "
                 "name.\",\"available_projects\":[%s],\"count\":%d}",
                 reason, projects, count);
    } else {
        snprintf(buf, sizeof(buf),
                 "{\"error\":\"%s\",\"hint\":\"No projects indexed yet. "
                 "Call index_repository first.\"}",
                 reason);
    }
    return cbm_mcp_heap_strdup(buf);
}

/* Distinct from "unknown project": the caller omitted the project argument
 * entirely (no recognized key). Name the literal "project" key so the fix is
 * obvious (#640). Caller must free() result. */
static char *build_missing_project_error(void) {
    return cbm_mcp_heap_strdup("{\"error\":\"missing required argument: project\",\"hint\":\"Pass "
                               "the project as the \\\"project\\\" argument, e.g. "
                               "{\\\"project\\\":\\\"<name from list_projects>\\\"}. Run "
                               "list_projects to see indexed projects.\"}");
}

/* Pick the right no-store error: a NULL project means the argument was missing
 * (clearer message); a non-NULL project that didn't resolve means it's
 * unknown/unindexed (list the available ones). */
static char *build_no_store_error(cbm_mcp_server_t *srv, const char *project) {
    return project ? cbm_mcp_build_project_list_error(srv, "project not found or not indexed")
                   : build_missing_project_error();
}

/* Same contract as build_no_store_error, but when the query-only resolve
 * confirmed a corrupt database and left it in place, name that instead of a
 * misleading "project not found". */
char *cbm_mcp_build_no_store_error_checked(cbm_mcp_server_t *srv, const char *project) {
    if (srv->readonly_resolve_hit_corrupt && project &&
        strcmp(project, srv->readonly_corrupt_project) == 0) {
        return cbm_mcp_build_project_list_error(
            srv, "project store is corrupt (left untouched); run index_repository to rebuild it");
    }
    return build_no_store_error(srv, project);
}

bool cbm_mcp_project_has_adr(cbm_store_t *store, const char *project, const char *root_path) {
    if (store && project) {
        cbm_adr_t adr;
        memset(&adr, 0, sizeof(adr));
        if (cbm_store_adr_get(store, project, &adr) == CBM_STORE_OK) {
            cbm_store_adr_free(&adr);
            return true;
        }
    }

    if (!root_path) {
        return false;
    }

    char adr_path[CBM_SZ_4K];
    snprintf(adr_path, sizeof(adr_path), "%s/.codebase-memory/adr.md", root_path);
    struct stat adr_st;
    return stat(adr_path, &adr_st) == 0;
}

int cbm_mcp_project_adr_presence(cbm_store_t *store, const char *project) {
    cbm_project_t info = {0};
    if (cbm_store_get_project(store, project, &info) != CBM_STORE_OK) {
        return -1;
    }
    int presence =
        info.root_path ? (int)cbm_mcp_project_has_adr(store, project, info.root_path) : -1;
    cbm_project_free_fields(&info);
    return presence;
}

/* ── Tool handler implementations ─────────────────────────────── */

/* db_internal_project_name — see forward declaration above cbm_mcp_resolve_store. */
static bool db_internal_project_name(const char *full_path, char *name_out, size_t name_sz,
                                     cbm_store_t **out_store) {
    if (out_store) {
        *out_store = NULL;
    }
    cbm_store_t *st = cbm_store_open_path_query(full_path);
    if (!st) {
        return false; /* nonexistent / unreadable */
    }
    cbm_project_t *projs = NULL;
    int n = 0;
    bool ok = false;
    if (cbm_store_list_projects(st, &projs, &n) == CBM_STORE_OK) {
        /* Ignore internal shadow projects ("<name>::missed" miss-graph rows):
         * they share the db with the primary project and must not make it
         * unresolvable — requiring n == 1 over ALL rows made every project
         * with a miss graph vanish from list_projects and the UI (#1044). */
        int primary = -1;
        int primary_count = 0;
        for (int i = 0; i < n; i++) {
            if (projs[i].name && projs[i].name[0] && !strstr(projs[i].name, "::")) {
                primary = i;
                primary_count++;
            }
        }
        if (primary_count == 1) {
            snprintf(name_out, name_sz, "%s", projs[primary].name);
            ok = true;
        }
    }
    cbm_store_free_projects(projs, n);
    if (ok && out_store) {
        *out_store = st; /* transfer ownership to caller */
    } else {
        cbm_store_close(st);
    }
    return ok;
}

/* A cache-directory scan opens and queries every project database, so its
 * cost grows with the cache, not with the request. It is the longest
 * uninterruptible stretch of a hook request: one hook from a directory with no
 * index walks up to HA_MAX_WALKUP ancestors, each a name miss that lands in
 * resolve_store_fallback_scan, then lists the registry. Poll before each
 * database so an abandoned request returns inside the daemon's join ceiling
 * instead of forcing the fail-stop that drops every other session (#2796).
 * Returns true when the scan must stop. srv may be NULL (no request scope). */
static bool project_scan_should_stop(cbm_mcp_server_t *srv, const char *db_file) {
#ifdef CBM_ENABLE_TEST_SEAMS
    if (srv && srv->project_scan_test_hook) {
        srv->project_scan_test_hook(srv->project_scan_test_context, db_file);
    }
#else
    (void)db_file;
#endif
    return cbm_mcp_request_cancelled(srv);
}

/* resolve_store_fallback_scan — see forward declaration above cbm_mcp_resolve_store. */
static cbm_store_t *resolve_store_fallback_scan(cbm_mcp_server_t *srv, const char *project) {
    char dir_path[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir_path, sizeof(dir_path));
    cbm_dir_t *d = cbm_opendir(dir_path);
    if (!d) {
        return NULL;
    }
    cbm_store_t *found = NULL;
    cbm_dirent_t *entry;
    while ((entry = cbm_readdir(d)) != NULL) {
        const char *n = entry->name;
        if (!cbm_is_project_index_db(n)) {
            continue;
        }
        if (project_scan_should_stop(srv, n)) {
            break; /* cancelled: not-found is the answer the caller discards */
        }
        char full_path[CBM_SZ_2K];
        snprintf(full_path, sizeof(full_path), "%s/%s", dir_path, n);
        char iname[CBM_SZ_1K];
        cbm_store_t *st = NULL;
        if (db_internal_project_name(full_path, iname, sizeof(iname), &st)) {
            if (strcmp(iname, project) == 0) {
                found = st; /* adopt — caller takes ownership */
                break;
            }
            cbm_store_close(st);
        }
    }
    cbm_closedir(d);
    return found;
}

void cbm_mcp_project_record_clear(mcp_project_record_t *record) {
    if (!record) {
        return;
    }
    free(record->name);
    free(record->root_path);
    free(record->db_file);
    free(record->branch);
    memset(record, 0, sizeof(*record));
}

static cbm_mcp_project_identity_reader_fn project_identity_reader;
static cbm_mcp_project_stats_reader_fn project_stats_reader;
static cbm_mcp_project_metadata_reader_fn project_metadata_reader;

void cbm_mcp_set_project_readers(cbm_mcp_project_identity_reader_fn identity,
                                 cbm_mcp_project_stats_reader_fn stats,
                                 cbm_mcp_project_metadata_reader_fn metadata) {
    project_identity_reader = identity;
    project_stats_reader = stats;
    project_metadata_reader = metadata;
}

void cbm_mcp_read_project_stats(cbm_store_t *store, const char *project, int *nodes, int *edges) {
    if (project_stats_reader) {
        project_stats_reader(store, project, nodes, edges);
    } else {
        *nodes = cbm_store_count_nodes(store, project);
        *edges = cbm_store_count_edges(store, project);
    }
}

static void copy_project_metadata(void *context, const char *root_path, const char *indexed_at) {
    cbm_project_t *project = context;
    project->root_path = cbm_mcp_heap_strdup(root_path);
    project->indexed_at = cbm_mcp_heap_strdup(indexed_at);
}

bool cbm_mcp_read_project_metadata(cbm_store_t *store, const char *project, cbm_project_t *out) {
    if (project_metadata_reader) {
        return project_metadata_reader(store, project, copy_project_metadata, out);
    }
    return cbm_store_get_project(store, project, out) == CBM_STORE_OK;
}

static int copy_project_identity(void *context, const char *name, const char *root_path) {
    mcp_project_record_t *record = context;
    record->name = cbm_mcp_heap_strdup(name);
    record->root_path = cbm_mcp_heap_strdup(root_path);
    return record->name && record->root_path ? PROJECT_RECORD_OK : PROJECT_RECORD_OOM;
}

static project_record_status_t read_project_identity(const char *full_path,
                                                     mcp_project_record_t *record) {
    if (project_identity_reader) {
        cbm_store_t *store = cbm_store_open_path_query(full_path);
        if (!store) {
            return PROJECT_RECORD_SKIP;
        }
        int status = project_identity_reader(store, CBM_SZ_1K, copy_project_identity, record);
        cbm_store_close(store);
        return (project_record_status_t)status;
    }

    char project_name[CBM_SZ_1K];
    cbm_store_t *pstore = NULL;
    if (!db_internal_project_name(full_path, project_name, sizeof(project_name), &pstore)) {
        return PROJECT_RECORD_SKIP;
    }
    record->name = cbm_mcp_heap_strdup(project_name);
    cbm_project_t proj = {0};
    if (cbm_store_get_project(pstore, project_name, &proj) == CBM_STORE_OK) {
        /* Transfer the entire root path. It is used for sorting, output, and
         * branch lookup, where a fixed-size buffer could truncate it. */
        record->root_path = (char *)proj.root_path;
        proj.root_path = NULL;
        cbm_project_free_fields(&proj);
    } else {
        record->root_path = cbm_mcp_heap_strdup("");
    }
    cbm_store_close(pstore);
    return record->name && record->root_path ? PROJECT_RECORD_OK : PROJECT_RECORD_OOM;
}

/* Open a .db file briefly and collect sortable identity only. Counts and Git
 * context are populated after paging so a 50-row response does not repeat
 * heavyweight work for every database in the cache. */
project_record_status_t cbm_mcp_read_project_record_identity(const char *dir_path, const char *name,
                                                             int64_t size_bytes,
                                                             mcp_project_record_t *record) {
    memset(record, 0, sizeof(*record));

    char full_path[CBM_SZ_2K];
    snprintf(full_path, sizeof(full_path), "%s/%s", dir_path, name);

    /* #704: key on the db's INTERNAL project name, not its filename. Node/edge
     * rows are tagged with the internal name, so a drifted filename (copied or
     * renamed db, legacy '.'-vs-'-' username twin) would otherwise report 0
     * nodes/edges and be unresolvable. Skip ghost/empty/corrupt dbs entirely so
     * they don't appear as resolvable projects. */
    project_record_status_t status = read_project_identity(full_path, record);
    if (status != PROJECT_RECORD_OK) {
        cbm_mcp_project_record_clear(record);
        return status;
    }
    record->db_file = cbm_mcp_heap_strdup(name);
    record->size_bytes = size_bytes;
    if (!record->db_file) {
        cbm_mcp_project_record_clear(record);
        return PROJECT_RECORD_OOM;
    }
    return PROJECT_RECORD_OK;
}

static bool populate_project_record(const char *dir_path, bool include_stats,
                                    mcp_project_record_t *record) {
    if (record->populated) {
        record->populated = true;
        return true;
    }
    if (include_stats) {
        char full_path[CBM_SZ_2K];
        snprintf(full_path, sizeof(full_path), "%s/%s", dir_path, record->db_file);
        cbm_store_t *pstore = cbm_store_open_path_query(full_path);
        if (!pstore) {
            return false;
        }
        cbm_mcp_read_project_stats(pstore, record->name, &record->nodes, &record->edges);
        cbm_store_close(pstore);
    }
    /* Listing stays lean: only the branch (the one git fact that
     * disambiguates same-repo projects). The 12-field git block — mostly
     * null for non-git roots — cost ~10KB across a full cache and is one
     * index_status call away for the project you actually care about. */
    if (record->root_path[0]) {
        bool is_git = false;
        char branch[CBM_GIT_BRANCH_MAX];
        (void)cbm_git_branch_resolve(record->root_path, &is_git, branch, sizeof(branch));
        if (is_git && branch[0]) {
            record->branch = cbm_mcp_heap_strdup(branch);
            if (!record->branch) {
                return false;
            }
        }
    }
    record->populated = true;
    return true;
}

void cbm_mcp_render_project_table(cbm_sb_t *sb, const cbm_mcp_project_record_t *records,
                                   int page_count, bool metadata_only, bool include_stats) {
    /* Stable union schema: branch is an explicit empty marker instead of
     * changing each object's shape and forcing the generic tree emitter
     * to repeat every key. Values and row order remain direct/copyable. */
    const char *metadata_cols[] = {"name", "root_path"};
    const char *identity_cols[] = {"name", "root_path", "branch"};
    const char *stats_cols[] = {"name", "root_path", "branch", "nodes", "edges", "size_bytes"};
    const char *const *cols = metadata_only   ? metadata_cols
                              : include_stats ? stats_cols
                                              : identity_cols;
    int column_count = metadata_only ? 2 : include_stats ? 6 : 3;
    size_t cell_count = (size_t)page_count * (size_t)column_count;
    const char **cells = cell_count > 0 && cell_count <= SIZE_MAX / sizeof(*cells)
                             ? malloc(cell_count * sizeof(*cells))
                             : NULL;
    char (*numbers)[32] = include_stats && page_count > 0
                              ? malloc((size_t)page_count * 3U * sizeof(*numbers))
                              : NULL;
    if (cells && (!include_stats || numbers)) {
        for (int row = 0; row < page_count; row++) {
            const mcp_project_record_t *record = &records[row];
            size_t base = (size_t)row * (size_t)column_count;
            cells[base] = record->name;
            cells[base + 1U] = record->root_path;
            if (!metadata_only) {
                cells[base + 2U] = record->branch ? record->branch : "";
            }
            if (include_stats) {
                size_t number_base = (size_t)row * 3U;
                snprintf(numbers[number_base], sizeof(numbers[number_base]), "%d",
                         record->nodes);
                snprintf(numbers[number_base + 1U], sizeof(numbers[number_base + 1U]), "%d",
                         record->edges);
                snprintf(numbers[number_base + 2U], sizeof(numbers[number_base + 2U]), "%lld",
                         (long long)record->size_bytes);
                cells[base + 3U] = numbers[number_base];
                cells[base + 4U] = numbers[number_base + 1U];
                cells[base + 5U] = numbers[number_base + 2U];
            }
        }
        const bool string_cols[] = {true, true, true, false, false, false};
        const bool prefix_cols[] = {false, true, false, false, false, false};
        cbm_tree_table_rows_profiled(sb, "projects", page_count, cols, column_count, cells,
                                     string_cols, prefix_cols);
    } else {
        cbm_tree_table_header(sb, "projects", page_count, cols, column_count);
        for (int i = 0; i < page_count; i++) {
            cbm_tree_row_begin(sb);
            cbm_tree_cell_str(sb, records[i].name, true);
            cbm_tree_cell_str(sb, records[i].root_path, false);
            if (!metadata_only) {
                cbm_tree_cell_str(sb, records[i].branch ? records[i].branch : "", false);
            }
            if (include_stats) {
                cbm_tree_cell_int(sb, records[i].nodes, false);
                cbm_tree_cell_int(sb, records[i].edges, false);
                cbm_tree_cell_int(sb, (long long)records[i].size_bytes, false);
            }
            cbm_tree_row_end(sb);
        }
    }
    free(numbers);
    free(cells);
}

/* Rust owns the list request and its page. This handle keeps native directory,
 * path, and database operations behind the platform abstraction. */
struct cbm_mcp_project_catalog {
    char path[CBM_SZ_1K];
    cbm_dir_t *dir;
    cbm_mcp_server_t *server;
};

cbm_mcp_project_catalog_t *cbm_mcp_project_catalog_open(cbm_mcp_server_t *server,
                                                        char **error) {
    cbm_mcp_project_catalog_t *catalog = malloc(sizeof(*catalog));
    if (!catalog) {
        *error = cbm_mcp_text_result("out of memory while listing projects", true);
        return NULL;
    }

    cbm_mcp_cache_dir(catalog->path, sizeof(catalog->path));
    catalog->dir = cbm_opendir(catalog->path);
    if (!catalog->dir) {
        char msg[CBM_SZ_1K];
        snprintf(msg, sizeof(msg),
                 "{\"error\":\"cannot read cache directory: %s\",\"hint\":"
                 "\"Check directory permissions or run index_repository first.\"}",
                 catalog->path);
        *error = cbm_mcp_text_result(msg, true);
        free(catalog);
        return NULL;
    }
    catalog->server = server;
    *error = NULL;
    return catalog;
}

cbm_mcp_project_catalog_result_t cbm_mcp_project_catalog_next(
    cbm_mcp_project_catalog_t *catalog, cbm_mcp_project_record_t *record) {
    cbm_dirent_t *entry;
    while ((entry = cbm_readdir(catalog->dir)) != NULL) {
        const char *name = entry->name;
        if (!cbm_is_project_index_db(name)) {
            continue;
        }
        if (project_scan_should_stop(catalog->server, name)) {
            return CBM_MCP_CATALOG_CANCELLED;
        }
        char full_path[CBM_SZ_2K];
        snprintf(full_path, sizeof(full_path), "%s/%s", catalog->path, name);
        int64_t size = cbm_file_size(full_path);
        if (size < 0) {
            continue;
        }
        project_record_status_t status =
            cbm_mcp_read_project_record_identity(catalog->path, name, size, record);
        if (status == PROJECT_RECORD_OOM) {
            return CBM_MCP_CATALOG_FAILED;
        }
        if (status == PROJECT_RECORD_OK) {
            return CBM_MCP_CATALOG_RECORD;
        }
    }
    cbm_closedir(catalog->dir);
    catalog->dir = NULL;
    return CBM_MCP_CATALOG_END;
}

cbm_mcp_project_catalog_result_t cbm_mcp_project_catalog_hydrate(
    cbm_mcp_project_catalog_t *catalog, cbm_mcp_project_record_t *record, bool include_stats) {
    if (cbm_mcp_request_cancelled(catalog->server)) {
        return CBM_MCP_CATALOG_CANCELLED;
    }
    return populate_project_record(catalog->path, include_stats, record)
               ? CBM_MCP_CATALOG_RECORD
               : CBM_MCP_CATALOG_FAILED;
}

void cbm_mcp_project_catalog_release_record(cbm_mcp_project_record_t *record) {
    cbm_mcp_project_record_clear(record);
}

void cbm_mcp_project_catalog_close(cbm_mcp_project_catalog_t *catalog) {
    if (catalog->dir) {
        cbm_closedir(catalog->dir);
    }
    free(catalog);
}

/* cbm_mcp_verify_project_indexed — returns a heap-allocated error JSON string when the
 * named project has not been indexed yet, or NULL when the project exists.
 * cbm_mcp_resolve_store uses cbm_store_open_path_query (no SQLITE_OPEN_CREATE), so
 * store is NULL for missing .db files (REQUIRE_STORE fires first). This
 * function catches the remaining case: a .db file exists but has no indexed
 * nodes (e.g., an empty or half-initialised project).
 * Callers that receive a non-NULL return value must free(project) themselves
 * before returning the error string. */
char *cbm_mcp_verify_project_indexed(cbm_store_t *store, const char *project) {
    cbm_project_t proj_check = {0};
    if (cbm_store_get_project(store, project, &proj_check) != CBM_STORE_OK) {
        char *err = cbm_mcp_build_project_list_error(
            NULL, "project not indexed — run index_repository first");
        char *res = cbm_mcp_text_result(err, true);
        free(err);
        return res;
    }
    cbm_project_free_fields(&proj_check);
    return NULL;
}

char *cbm_mcp_resolve_project_arg(const char *args_json) {
    return cbm_mcp_get_project_arg(args_json);
}

cbm_store_t *cbm_mcp_resolve_read_store(cbm_mcp_server_t *srv, const char *project, char **error) {
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    if (!store) {
        char *detail = cbm_mcp_build_project_list_error(srv, "project not found or not indexed");
        *error = cbm_mcp_text_result(detail, true);
        free(detail);
        return NULL;
    }
    *error = cbm_mcp_verify_project_indexed(store, project);
    return *error ? NULL : store;
}

cbm_store_t *cbm_mcp_resolve_tool_store(cbm_mcp_server_t *srv, const char *project, char **error) {
    cbm_store_t *store = cbm_mcp_resolve_store(srv, project);
    if (!store) {
        char *detail = cbm_mcp_build_no_store_error_checked(srv, project);
        *error = cbm_mcp_text_result(detail, true);
        free(detail);
        return NULL;
    }
    *error = cbm_mcp_verify_project_indexed(store, project);
    return *error ? NULL : store;
}

cbm_architecture_jobs_t *cbm_mcp_architecture_jobs(cbm_mcp_server_t *srv) {
    return srv->architecture_jobs;
}

bool cbm_mcp_read_request_cancelled(void *context) {
    return cbm_mcp_request_cancelled(context);
}

/* compare_graphs deliberately bypasses cbm_mcp_resolve_store(): it needs two
 * independently-owned request-scoped read handles, while cbm_mcp_resolve_store caches
 * one handle on the server. Direct-name lookup stays the fast path; the
 * existing internal-name fallback preserves legacy renamed databases. */
cbm_store_t *cbm_mcp_open_project_store(cbm_mcp_server_t *srv, const char *project) {
    char path[CBM_SZ_1K];
    cbm_mcp_project_db_path(project, path, sizeof(path));
    cbm_store_t *store = path[0] ? cbm_store_open_path_query(path) : NULL;
    if (store) {
        cbm_project_t row = {0};
        if (cbm_store_get_project(store, project, &row) == CBM_STORE_OK) {
            cbm_project_free_fields(&row);
            return store;
        }
        cbm_store_close(store);
    }
    return resolve_store_fallback_scan(srv, project);
}

/* ── Helper: read lines [start, end] from a file ─────────────── */

char *cbm_mcp_read_file_lines(const char *path, int start, int end) {
    FILE *fp = cbm_fopen(path, "r");
    if (!fp) {
        return NULL;
    }

    /* Whole line spans per memchr instead of one locked fgetc and one append
     * per byte: search_code's full mode reads the source of every result, and
     * the byte loop was half of a 500-result page. Same text-mode stream, so
     * Windows CRLF translation is unchanged. */
    enum { READ_FILE_LINES_CHUNK = 16384 };
    cbm_sb_t selected;
    cbm_sb_init(&selected);
    int lineno = 1;
    char chunk[READ_FILE_LINES_CHUNK];
    bool done = false;
    size_t got;
    while (!done && (got = fread(chunk, 1, sizeof(chunk), fp)) > 0) {
        size_t pos = 0;
        while (pos < got) {
            const char *newline = memchr(chunk + pos, '\n', got - pos);
            size_t span_end = newline ? (size_t)(newline - chunk) + SKIP_ONE : got;
            if (lineno >= start && lineno <= end) {
                cbm_sb_append_n(&selected, chunk + pos, span_end - pos);
            }
            pos = span_end;
            if (newline) {
                if (lineno >= end) {
                    done = true;
                    break;
                }
                lineno++;
            }
        }
    }

    (void)fclose(fp);
    char *result = cbm_sb_finish(&selected);
    if (result && result[0] == '\0') {
        free(result);
        return NULL;
    }
    return result;
}

/* ── Helper: get project root_path from store ─────────────────── */

char *cbm_mcp_project_root_from_store(cbm_store_t *store, const char *project) {
    if (!store || !project) {
        return NULL;
    }
    cbm_project_t proj = {0};
    if (cbm_store_get_project(store, project, &proj) != CBM_STORE_OK) {
        return NULL;
    }
    char *root = cbm_mcp_heap_strdup(proj.root_path);
    safe_str_free(&proj.name);
    safe_str_free(&proj.indexed_at);
    safe_str_free(&proj.root_path);
    return root;
}

char *cbm_mcp_get_project_root(cbm_mcp_server_t *srv, const char *project) {
    return cbm_mcp_project_root_from_store(cbm_mcp_resolve_store(srv, project), project);
}

/* Drop the cached store so the next query reopens whatever the worker wrote (each
 * worker is a fresh process that deletes + recreates the .db). NULL-safe: the
 * background watcher path (main.c) has no MCP server / cached store — the child
 * writes the DB and the parent only needs the return code, so there is nothing
 * to invalidate. */
void cbm_mcp_invalidate_cached_store(cbm_mcp_server_t *srv) {
    if (!srv) {
        return;
    }
    if (srv->owns_store && srv->store) {
        cbm_store_close(srv->store);
        srv->store = NULL;
    }
    free(srv->current_project);
    srv->current_project = NULL;
}

/* Resolve an absolute path from root_path + file_path, verify containment,
 * and read source lines. Sets *out_abs_path (caller frees). Returns source
 * string (caller frees) or NULL if path is invalid/unreadable. */
/* True only when abs_path, after realpath/_fullpath resolution (which collapses
 * `..` and resolves symlinks/junctions), stays within root_path. This is the
 * single containment guard every MCP file-read sink must pass before reading a
 * file into a tool response: both the snippet path (resolve_snippet_source) and
 * the search path (attach_result_source) route through it, so a result whose
 * indexed path escapes the project root — via a `..` segment, or a symlink /
 * Windows junction picked up during discovery — is never read back out. */
/* Canonicalize `path` (resolve symlinks/junctions and `..`) into `out`
 * (>= CBM_SZ_4K bytes); returns true on success. Isolating the per-OS resolver
 * keeps cbm_path_within_root's control flow unconditional: the previous `#ifdef`
 * opened the `if (...) {` brace in one branch and a different one in the other,
 * sharing a single close brace — legal C, but it splits the function's braces
 * across preprocessor branches, which defeats source-level tooling that parses
 * without the preprocessor (and left this function unindexed in the graph). */
static bool resolve_canonical_path(const char *path, char *out, size_t out_sz) {
    /* cbm_canonical_path: realpath on POSIX; an opened handle plus
     * GetFinalPathNameByHandleW on Windows.  The old bare _fullpath was ANSI
     * (CJK-locale corruption, #973), accepted nonexistent paths, and lexical
     * expansion alone did not resolve junctions for containment checks. */
    if (!cbm_canonical_path(path, out, out_sz)) {
        return false;
    }
#ifdef _WIN32
    cbm_normalize_path_sep(out);
#endif
    return true;
}

static bool canonical_path_has_root(const char *root_path, const char *candidate_path) {
#ifdef _WIN32
    wchar_t *wide_root = cbm_utf8_to_wide(root_path);
    wchar_t *wide_candidate = cbm_utf8_to_wide(candidate_path);
    bool contained = false;
    if (wide_root && wide_candidate) {
        size_t root_len = wcslen(wide_root);
        size_t candidate_len = wcslen(wide_candidate);
        bool prefix_equal = root_len <= candidate_len && root_len <= INT_MAX &&
                            CompareStringOrdinal(wide_candidate, (int)root_len, wide_root,
                                                 (int)root_len, TRUE) == CSTR_EQUAL;
        bool root_ends_separator =
            root_len > 0 && (wide_root[root_len - 1] == L'/' || wide_root[root_len - 1] == L'\\');
        bool boundary = root_ends_separator || root_len == candidate_len ||
                        (root_len < candidate_len &&
                         (wide_candidate[root_len] == L'/' || wide_candidate[root_len] == L'\\'));
        contained = prefix_equal && boundary;
    }
    free(wide_root);
    free(wide_candidate);
    return contained;
#else
    size_t root_len = strlen(root_path);
    size_t candidate_len = strlen(candidate_path);
    bool prefix_equal =
        root_len <= candidate_len && strncmp(candidate_path, root_path, root_len) == 0;
    bool root_ends_separator = root_len > 0 && root_path[root_len - 1] == '/';
    bool boundary = root_ends_separator || root_len == candidate_len ||
                    (root_len < candidate_len && candidate_path[root_len] == '/');
    return prefix_equal && boundary;
#endif
}

bool cbm_path_within_root(const char *root_path, const char *abs_path) {
    if (!root_path || !abs_path) {
        return false;
    }
    char real_root[CBM_SZ_4K];
    char real_file[CBM_SZ_4K];
    if (resolve_canonical_path(root_path, real_root, sizeof(real_root)) &&
        resolve_canonical_path(abs_path, real_file, sizeof(real_file))) {
        if (canonical_path_has_root(real_root, real_file)) {
            return true;
        }
    }
    return false;
}

enum { ROOT_CONTAINMENT_INSIDE = 1, ROOT_CONTAINMENT_OUTSIDE = 2 };

void cbm_mcp_root_containment_init(root_containment_t *containment, const char *root_path) {
    containment->verdicts = NULL;
    containment->resolved = root_path && resolve_canonical_path(root_path, containment->canonical,
                                                                sizeof(containment->canonical));
}

static void root_containment_free_key(const char *key, void *value, void *userdata) {
    (void)value;
    (void)userdata;
    cbm_free(CBM_MEM_CLASS_OTHER, (void *)key);
}

void cbm_mcp_root_containment_free(root_containment_t *containment) {
    if (containment->verdicts) {
        cbm_ht_foreach(containment->verdicts, root_containment_free_key, NULL);
        cbm_ht_free(containment->verdicts);
        containment->verdicts = NULL;
    }
}

bool cbm_mcp_root_containment_check(root_containment_t *containment, const char *abs_path) {
    if (!containment->resolved || !abs_path) {
        return false;
    }
    void *cached = containment->verdicts ? cbm_ht_get(containment->verdicts, abs_path) : NULL;
    if (cached) {
        return (uintptr_t)cached == ROOT_CONTAINMENT_INSIDE;
    }
    char real_file[CBM_SZ_4K];
    bool inside = resolve_canonical_path(abs_path, real_file, sizeof(real_file)) &&
                  canonical_path_has_root(containment->canonical, real_file);
    if (!containment->verdicts) {
        containment->verdicts = cbm_ht_create(0);
    }
    char *key = containment->verdicts ? cbm_mem_strdup(CBM_MEM_CLASS_OTHER, abs_path) : NULL;
    if (key) {
        (void)cbm_ht_set(
            containment->verdicts, key,
            (void *)(uintptr_t)(inside ? ROOT_CONTAINMENT_INSIDE : ROOT_CONTAINMENT_OUTSIDE));
    }
    return inside;
}

/* #1690: a path-shaped `project` names a directory; the installed guidance tells
 * agents to pass their working directory. Turning it into the path-DERIVED name
 * alone missed a checkout indexed under an explicit name and every directory
 * below an indexed root, so the agent got "project not found" and dropped the
 * graph. Keep the derived name when an index exists under it (the unchanged
 * fast path); otherwise adopt the indexed project whose stored root_path owns
 * the directory. The deepest owning root wins. Two projects owning that root
 * are ambiguous and keep the derived name, so the not-found error lists every
 * project instead of a guess. Takes ownership of `derived`; returns a heap name. */
static char *resolve_path_owner(const char *path, char *derived) {
    char db_path[CBM_SZ_1K];
    cbm_mcp_project_db_path(derived, db_path, sizeof(db_path));
    if (db_path[0] && cbm_file_exists(db_path)) {
        return derived;
    }
    char real_path[CBM_SZ_4K];
    char dir_path[CBM_SZ_1K];
    cbm_mcp_cache_dir(dir_path, sizeof(dir_path));
    cbm_dir_t *d =
        resolve_canonical_path(path, real_path, sizeof(real_path)) ? cbm_opendir(dir_path) : NULL;
    if (!d) {
        return derived;
    }
    char *owner = NULL;
    size_t owner_depth = 0;
    bool ambiguous = false;
    cbm_dirent_t *entry;
    while ((entry = cbm_readdir(d)) != NULL) {
        mcp_project_record_t record = {0};
        if (!cbm_is_project_index_db(entry->name) ||
            cbm_mcp_read_project_record_identity(dir_path, entry->name, 0, &record) !=
                PROJECT_RECORD_OK) {
            continue;
        }
        char real_root[CBM_SZ_4K];
        if (record.root_path[0] &&
            resolve_canonical_path(record.root_path, real_root, sizeof(real_root)) &&
            canonical_path_has_root(real_root, real_path)) {
            size_t depth = strlen(real_root);
            if (depth > owner_depth) {
                safe_free(owner);
                owner = record.name;
                record.name = NULL;
                owner_depth = depth;
                ambiguous = false;
            } else if (depth == owner_depth) {
                ambiguous = true;
            }
        }
        cbm_mcp_project_record_clear(&record);
    }
    cbm_closedir(d);
    if (!owner || ambiguous) {
        safe_free(owner);
        return derived;
    }
    cbm_log_info("mcp.project_path_resolved", "path", real_path, "resolved", owner);
    safe_free(derived);
    return owner;
}

/* Keep in sync with TreeBuffer in file_outline/request.rs and Node and Candidate
 * in snippet_window/response/native.rs. */
#if UINTPTR_MAX == UINT64_MAX
_Static_assert(sizeof(cbm_sb_t) == 32 && _Alignof(cbm_sb_t) == 8 &&
                   offsetof(cbm_sb_t, buf) == 0 && offsetof(cbm_sb_t, len) == 8 &&
                   offsetof(cbm_sb_t, cap) == 16 && offsetof(cbm_sb_t, oom) == 24,
               "Rust file-outline buffer layout");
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

/* ── Tool dispatch ────────────────────────────────────────────── */

static char *dispatch_tool(cbm_mcp_server_t *srv, const char *tool_name, const char *args_json) {
    if (!tool_name) {
        return cbm_mcp_text_result("missing tool name", true);
    }
    if (srv && !mcp_tool_allowed(srv->tool_profile, tool_name)) {
        char message[CBM_SZ_256];
        snprintf(message, sizeof(message), "tool '%s' is not available in the %s tool profile",
                 tool_name, mcp_tool_profile_name(srv->tool_profile));
        return cbm_mcp_text_result(message, true);
    }

    if (strcmp(tool_name, "list_projects") == 0) {
        cbm_log_debug("list_projects.dispatch", "implementation", "rust");
        return cbm_rust_mcp_list_projects(srv, args_json);
    }
    if (strcmp(tool_name, "get_graph_schema") == 0) {
        return cbm_rust_mcp_get_graph_schema(srv, args_json);
    }
    if (strcmp(tool_name, "compare_graphs") == 0) {
        return cbm_rust_mcp_compare_graphs(srv, args_json);
    }
    if (strcmp(tool_name, "search_graph") == 0) {
        return cbm_rust_mcp_search_graph(srv, args_json);
    }
    if (strcmp(tool_name, "query_graph") == 0) {
        return cbm_rust_mcp_query_graph(srv, args_json);
    }
    if (strcmp(tool_name, "index_status") == 0) {
        return cbm_rust_mcp_index_status(srv, args_json);
    }
    if (strcmp(tool_name, "check_index_coverage") == 0) {
        return cbm_rust_mcp_check_index_coverage(srv, args_json);
    }
    if (strcmp(tool_name, "delete_project") == 0) {
        return cbm_rust_mcp_delete_project(srv, args_json);
    }
    if (strcmp(tool_name, "trace_path") == 0 || strcmp(tool_name, "trace_call_path") == 0) {
        return cbm_rust_mcp_trace_path(srv, args_json);
    }
    if (strcmp(tool_name, "get_architecture") == 0) {
        return cbm_rust_mcp_get_architecture(srv, args_json);
    }

    /* Pipeline-dependent tools */
    if (strcmp(tool_name, "index_repository") == 0) {
        return cbm_rust_mcp_index_repository(srv, args_json);
    }
    if (strcmp(tool_name, "get_code_snippet") == 0) {
        return cbm_rust_mcp_get_code_snippet(srv, args_json);
    }
    if (strcmp(tool_name, "get_file_outline") == 0) {
        return cbm_rust_mcp_get_file_outline(srv, args_json);
    }
    if (strcmp(tool_name, "search_code") == 0) {
        return cbm_rust_mcp_search_code(srv, args_json);
    }
    if (strcmp(tool_name, "detect_changes") == 0) {
        return cbm_rust_mcp_detect_changes(srv, args_json);
    }
    if (strcmp(tool_name, "manage_adr") == 0) {
        return cbm_rust_mcp_manage_adr(srv, args_json);
    }
    if (strcmp(tool_name, "ingest_traces") == 0) {
        return cbm_rust_mcp_ingest_traces(srv, args_json);
    }
    char msg[CBM_SZ_256];
    snprintf(msg, sizeof(msg), "unknown tool: %s", tool_name);
    return cbm_mcp_text_result(msg, true);
}

/* Read tools whose work is store reads from start to end run them in one store
 * read batch (cbm_store_read_batch_begin). Left out: tools that write, open
 * their own transaction or read scope (detect_changes), or hold the store
 * across a long scan or a git subprocess (search_code, index_status). */
static bool mcp_tool_reads_in_batch(const char *tool_name) {
    static const char *const batched[] = {
        "query_graph",      "trace_path",           "trace_call_path",  "search_graph",
        "get_architecture", "get_graph_schema",     "get_code_snippet", "get_file_outline",
        "compare_graphs",   "check_index_coverage",
    };
    for (size_t i = 0; tool_name && i < sizeof(batched) / sizeof(batched[0]); i++) {
        if (strcmp(tool_name, batched[i]) == 0) {
            return true;
        }
    }
    return false;
}

/* File-backed query stores are request-scoped. Keeping one open between MCP
 * calls pins an old database generation after another process atomically
 * replaces the project DB. On Windows it can also prevent that replacement
 * entirely. Embedded/in-memory stores have no path and retain their existing
 * process lifetime. */
static void release_request_store(cbm_mcp_server_t *srv) {
    if (!srv || !srv->owns_store || !srv->store || !cbm_store_db_path(srv->store)) {
        return;
    }
    cbm_store_close(srv->store);
    srv->store = NULL;
    free(srv->current_project);
    srv->current_project = NULL;
    /* The close above frees a connection's worth of page cache. Ask the
     * allocator to hand those pages back now, which keeps a long-lived daemon
     * flat across thousands of request-scoped stores (#581). This only became
     * meaningful once the Windows interposer made the pages mimalloc's: an
     * earlier attempt aimed at the CRT heap instead and could not release
     * them. POSIX already purges on free, so this is a no-op there. */
    cbm_mem_collect();
}

char *cbm_mcp_handle_tool(cbm_mcp_server_t *srv, const char *tool_name, const char *args_json) {
    /* Phase marks bracket the WHOLE request with no unlabelled gap, so growth
     * cannot hide between them (CBM_MEM_PHASES=1; see foundation/mem.h). The
     * "idle" label owns everything outside a request, which is what makes a
     * request-path retainer distinguishable from background growth. */
    cbm_mem_phase_mark("request.scope_begin");
    bool request_scope = !srv || cbm_mcp_server_request_scope_begin(srv);
    if (!request_scope) {
        release_request_store(srv);
        cbm_mem_phase_mark("idle");
        return cbm_mcp_text_result("request cancellation scope unavailable", true);
    }
    cbm_mem_phase_mark("request.dispatch_tool");
    if (srv) {
        srv->read_batch_tool = mcp_tool_reads_in_batch(tool_name);
    }
    char *result = dispatch_tool(srv, tool_name, args_json);
    if (srv) {
        /* An embedded store outlives the request: end its batch here. */
        srv->read_batch_tool = false;
        cbm_store_read_batch_end(srv->store);
    }
    cbm_mem_phase_mark("request.scope_end");
    if (srv) {
        cbm_mcp_server_request_scope_end(srv);
    }
    cbm_mem_phase_mark("request.release_store");
    release_request_store(srv);
    /* Adjacency layers nobody used for a while go now: the next request is
     * the daemon's clock, so no timer thread is needed (store/graph_mem.h). */
    cbm_graph_mem_evict_expired();
    cbm_mem_phase_mark("idle");
    /* One census per completed request, so growth can be attributed to a POOL
     * rather than inferred from a process total (#581). Emitted after the
     * request store is released, which is the point where a well-behaved
     * request has given everything back. */
    cbm_mem_census_log("mcp.request");
    return result;
}

/* ── Session detection + auto-index ────────────────────────────── */

/* Detect session root from CWD (fallback: single indexed project from DB). */
static void detect_session(cbm_mcp_server_t *srv) {
    if (srv->session_detected) {
        return;
    }
    srv->session_detected = true;

    /* 1. Try CWD */
    char cwd[CBM_SZ_1K];
    if (getcwd(cwd, sizeof(cwd)) != NULL) {
        const char *home = cbm_get_home_dir();
        /* Skip useless roots: / and $HOME */
        if (strcmp(cwd, "/") != 0 && (home == NULL || strcmp(cwd, home) != 0)) {
            snprintf(srv->session_root, sizeof(srv->session_root), "%s", cwd);
            cbm_log_info("session.root.cwd", "path", cwd);
        }
    }

    /* Derive project name from path — must match cbm_project_name_from_path
     * used by the pipeline, otherwise session queries look for a .db file
     * that doesn't match the indexed project name. */
    if (srv->session_root[0]) {
        char *pname = cbm_project_name_from_path(srv->session_root);
        if (pname) {
            snprintf(srv->session_project, sizeof(srv->session_project), "%s", pname);
            free(pname);
        }
    }
}

/* ignore_worktrees config: gates automatic indexing of LINKED git worktrees
 * (default off, so existing setups keep indexing them). Users who create many
 * short-lived worktrees can stop each throwaway checkout from registering a
 * new permanent project with `config set ignore_worktrees true`. */
bool cbm_mcp_ignore_worktrees_enabled(const cbm_mcp_server_t *srv) {
    if (!srv || !srv->config) {
        return false; /* default off */
    }
    return cbm_config_get_bool(srv->config, CBM_CONFIG_IGNORE_WORKTREES, false);
}

/* The same key for a caller whose server may have no store: the stand-alone
 * lifecycle hook builds one with cbm_mcp_server_new(NULL), and the daemon lends
 * its session server, which this must not modify. A server with a store answers
 * from it. Otherwise the runtime store is opened only to read this key, and only
 * when it exists: a missing store leaves every key at its default, so this read
 * never creates one. */
bool cbm_mcp_ignore_worktrees_runtime_enabled(const cbm_mcp_server_t *srv) {
    if (srv && srv->config) {
        return cbm_mcp_ignore_worktrees_enabled(srv);
    }
    const char *store_dir = cbm_resolve_cache_dir();
    if (!store_dir) {
        return false;
    }
    char store_path[CBM_SZ_4K];
    int written = snprintf(store_path, sizeof(store_path), "%s/" CBM_CONFIG_DB_FILENAME, store_dir);
    cbm_path_info_t info;
    if (written < 0 || (size_t)written >= sizeof(store_path) ||
        cbm_path_info_utf8(store_path, &info) != CBM_PATH_INFO_OK || !info.is_regular) {
        return false;
    }
    cbm_config_t *config = cbm_config_open(store_dir);
    bool enabled = config && cbm_config_get_bool(config, CBM_CONFIG_IGNORE_WORKTREES, false);
    cbm_config_close(config);
    return enabled;
}

bool cbm_mcp_auto_index_within_file_limit(const char *root_path, int file_limit,
                                          int *file_count_out) {
    if (file_count_out) {
        *file_count_out = -1;
    }
    if (!root_path || !root_path[0] || file_limit < 0) {
        return false;
    }
    enum { AUTO_INDEX_COUNT_TIMEOUT_MS = 5000 };
    cbm_discover_opts_t options = {
        .mode = CBM_MODE_FULL,
        .ignore_file = NULL,
        .max_file_size = 0,
    };
    int count = -1;
    cbm_discover_status_t status = cbm_discover_count_bounded(
        root_path, &options, file_limit, cbm_now_ms() + AUTO_INDEX_COUNT_TIMEOUT_MS, &count);
    if (file_count_out) {
        *file_count_out = status == CBM_DISCOVER_LIMIT_EXCEEDED
                              ? (file_limit < INT_MAX ? file_limit + 1 : INT_MAX)
                              : count;
    }
    return status == CBM_DISCOVER_OK;
}

/* ── Server request handler ───────────────────────────────────── */

static long long mcp_elapsed_us(struct timespec start, struct timespec end) {
    return ((long long)(end.tv_sec - start.tv_sec) * MCP_S_TO_US) +
           ((long long)(end.tv_nsec - start.tv_nsec) / MCP_MS_TO_US);
}

typedef struct {
    cbm_mcp_server_t *srv;
    cbm_jsonrpc_request_t req;
    struct timespec started_at;
    char *result_json;
    char *error_json;
    char *tool_name;
    long long tool_handler_us;
    bool is_error;
    bool cancelled;
    bool timed_out;
} mcp_request_context_t;

static void mcp_request_initialize(mcp_request_context_t *ctx) {
    cbm_mcp_server_t *srv = ctx->srv;
    ctx->result_json = cbm_mcp_initialize_response_for_profile(ctx->req.params_raw, srv->tool_profile);
    detect_session(srv);
}

static void mcp_request_ping(mcp_request_context_t *ctx) {
    ctx->result_json = cbm_mcp_heap_strdup("{}");
}

static void mcp_request_resources_list(mcp_request_context_t *ctx) {
    /* Clients probe even when capabilities omit resources. An empty list
     * avoids treating -32601 as a failed connection (#958). */
    ctx->result_json = cbm_mcp_heap_strdup("{\"resources\":[]}");
}

static void mcp_request_resource_templates_list(mcp_request_context_t *ctx) {
    ctx->result_json = cbm_mcp_heap_strdup("{\"resourceTemplates\":[]}");
}

static void mcp_request_prompts_list(mcp_request_context_t *ctx) {
    ctx->result_json = cbm_mcp_prompts_list();
}

static void mcp_request_prompts_get(mcp_request_context_t *ctx) {
    ctx->result_json = cbm_mcp_prompt_get(ctx->req.params_raw, &ctx->error_json);
}

static void mcp_request_tools_list(mcp_request_context_t *ctx) {
    ctx->result_json = cbm_mcp_tools_list_page(ctx->srv->tool_profile, ctx->req.params_raw);
}

static void mcp_request_tools_call(mcp_request_context_t *ctx) {
    cbm_mcp_server_t *srv = ctx->srv;
    char *tool_args;
    mcp_decode_tool_call(ctx->req.params_raw, &ctx->tool_name, &tool_args);
    srv->active_request_id = ctx->req.id;
    free(srv->active_request_id_str);
    srv->active_request_id_str = ctx->req.id_str ? cbm_mcp_heap_strdup(ctx->req.id_str) : NULL;

    struct timespec t0;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t0);
    ctx->result_json = cbm_mcp_handle_tool(srv, ctx->tool_name, tool_args);
    srv->active_request_id = CBM_NOT_FOUND;
    free(srv->active_request_id_str);
    srv->active_request_id_str = NULL;
    struct timespec t1;
    cbm_clock_gettime(CLOCK_MONOTONIC, &t1);
    ctx->is_error = ctx->result_json && strstr(ctx->result_json, "\"isError\":true") != NULL;
    cbm_diag_record_query(mcp_elapsed_us(t0, t1), ctx->is_error);
    ctx->tool_handler_us = mcp_elapsed_us(ctx->started_at, t1);
    ctx->cancelled = cbm_mcp_request_cancelled(srv);
    ctx->timed_out = ctx->result_json &&
                     strstr(ctx->result_json, "\"code\":\"request_timeout\"") != NULL;
    free(tool_args);
}

static void mcp_request_cancel_notification(mcp_request_context_t *ctx) {
    cbm_mcp_server_t *srv = ctx->srv;
    if (cbm_mcp_cancel_request_matches(ctx->req.params_raw, srv->active_request_id,
                                       srv->active_request_id_str) &&
        cbm_mcp_server_cancel_active(srv)) {
        cbm_log_info("mcp.cancelled", "match", "true");
    }
}

static void mcp_request_start_timer(mcp_request_context_t *ctx) {
    cbm_clock_gettime(CLOCK_MONOTONIC, &ctx->started_at);
}

static void mcp_request_trace_dispatch(mcp_request_context_t *ctx) {
    cbm_log_debug("mcp.dispatch", "backend", "rust", "method", ctx->req.method ? ctx->req.method : "",
                  "has_id", ctx->req.has_id ? "true" : "false");
}

static char *mcp_request_finish(mcp_request_context_t *ctx, const char *protocol_error_json,
                                bool unexpected_method) {
    cbm_jsonrpc_response_t resp = {
        .id = ctx->req.id,
        .id_str = ctx->req.id_str,
        .result_json = ctx->result_json,
        .error_json = protocol_error_json ? protocol_error_json : ctx->error_json,
    };
    struct timespec serialize_t0;
    cbm_clock_gettime(CLOCK_MONOTONIC, &serialize_t0);
    char *out = cbm_jsonrpc_format_response(&resp);
    struct timespec serialize_t1;
    cbm_clock_gettime(CLOCK_MONOTONIC, &serialize_t1);
    long long serialization_us = mcp_elapsed_us(serialize_t0, serialize_t1);
    long long duration_us = mcp_elapsed_us(ctx->started_at, serialize_t1);
    long long handler_us = ctx->tool_name ? ctx->tool_handler_us
                                         : mcp_elapsed_us(ctx->started_at, serialize_t0);
    bool is_error = ctx->is_error || ctx->error_json || unexpected_method ||
                    (!protocol_error_json && !out);
    cbm_log_mcp_request(ctx->req.method, ctx->tool_name, is_error, duration_us, handler_us,
                        serialization_us, ctx->cancelled, ctx->timed_out);
    free(ctx->tool_name);
    free(ctx->result_json);
    free(ctx->error_json);
    return out;
}

/* Mirrors RequestOps in mcp_dispatch/methods.rs. Rust controls when the
 * request is admitted, dispatched, serialized, and released. These callbacks
 * retain C ownership of the codec and the native allocator. */
typedef struct {
    int (*parse)(const char *, cbm_jsonrpc_request_t *);
    bool (*begin_scope)(cbm_mcp_server_t *);
    void (*start_timer)(mcp_request_context_t *);
    void (*trace_dispatch)(mcp_request_context_t *);
    char *(*finish)(mcp_request_context_t *, const char *, bool);
    void (*end_scope)(cbm_mcp_server_t *);
    void (*free_parsed)(cbm_jsonrpc_request_t *);
    char *(*format_error)(int64_t, int, const char *);
    void (*initialize)(mcp_request_context_t *);
    void (*ping)(mcp_request_context_t *);
    void (*resources_list)(mcp_request_context_t *);
    void (*resource_templates_list)(mcp_request_context_t *);
    void (*prompts_list)(mcp_request_context_t *);
    void (*prompts_get)(mcp_request_context_t *);
    void (*tools_list)(mcp_request_context_t *);
    void (*tools_call)(mcp_request_context_t *);
    void (*cancel_notification)(mcp_request_context_t *);
} mcp_request_ops_t;

extern void cbm_rust_mcp_handle_request(const char *line, cbm_mcp_server_t *srv,
                                        cbm_jsonrpc_request_t *request, mcp_request_context_t *ctx,
                                        const mcp_request_ops_t *ops, char **out);

char *cbm_mcp_server_handle(cbm_mcp_server_t *srv, const char *line) {
    static const mcp_request_ops_t ops = {
        .parse = cbm_jsonrpc_parse,
        .begin_scope = cbm_mcp_server_request_scope_begin,
        .start_timer = mcp_request_start_timer,
        .trace_dispatch = mcp_request_trace_dispatch,
        .finish = mcp_request_finish,
        .end_scope = cbm_mcp_server_request_scope_end,
        .free_parsed = cbm_jsonrpc_request_free,
        .format_error = cbm_jsonrpc_format_error,
        .initialize = mcp_request_initialize,
        .ping = mcp_request_ping,
        .resources_list = mcp_request_resources_list,
        .resource_templates_list = mcp_request_resource_templates_list,
        .prompts_list = mcp_request_prompts_list,
        .prompts_get = mcp_request_prompts_get,
        .tools_list = mcp_request_tools_list,
        .tools_call = mcp_request_tools_call,
        .cancel_notification = mcp_request_cancel_notification,
    };
    mcp_request_context_t ctx = {.srv = srv};
    char *out = NULL;
    cbm_rust_mcp_handle_request(line, srv, &ctx.req, &ctx, &ops, &out);
    return out;
}
