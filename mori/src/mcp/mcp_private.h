/*
 * mcp_private.h — shared by mcp.c and the mcp_*.c tool files only.
 *
 * Holds the server struct, the constants and the helpers that more than one of
 * those files uses. Everything else includes mcp.h or mcp_internal.h.
 */
#ifndef CBM_MCP_PRIVATE_H
#define CBM_MCP_PRIVATE_H

#include "foundation/constants.h"

enum {
    MCP_FIELD_SIZE = 1040,
    MCP_TIMEOUT_MS = 1000,
    MCP_HALF_SEC_US = 500000,
    MCP_COL_2 = 2,
    MCP_COL_3 = 3,
    MCP_COL_4 = 4,
    MCP_COL_7 = 7,
    MCP_COL_10 = 10,
    MCP_COL_16 = 16,
    MCP_DB_EXT = 3,    /* strlen(".db") */
    MCP_SEPARATOR = 2, /* space for separator chars */
    MCP_DEFAULT_DEPTH = 3,
    MCP_DEFAULT_BFS_DEPTH = 2,
    MCP_DEFAULT_LIMIT = 10,
    MCP_BFS_LIMIT = 100,            /* default per-direction trace budget (limit param raises) */
    MCP_BFS_LIMIT_MAX = 5000,       /* hard ceiling for the limit param (context-bomb guard) */
    MCP_DEFAULT_IMPACT_LIMIT = 200, /* detect_changes per-symbol rows; rollup stays complete */
    MCP_N_DEFAULTS_2 = 2,
    MCP_URI_PREFIX = 7,      /* strlen("file://") */
    MCP_CONTENT_PREFIX = 15, /* strlen("Content-Length:") */
    MCP_RETURN_2 = 2,
    MCP_TOOLS_PAGE_SIZE = 8,
    MCP_HELP_TOOLS_WRAP_COL = 74, /* --help tool list stays readable on 80-col terminals */
    MCP_MAX_CROSS_REPO_TARGETS = 4096,
    MCP_QUERY_MAX_VISIBLE_ROWS = 99998,
    /* max_output_tokens is model-neutral sizing guidance, not a tokenizer
     * promise. The actual cross-platform contract is this deterministic UTF-8
     * byte ceiling, applied only at whole semantic-unit boundaries. */
    MCP_OUTPUT_BYTES_PER_TOKEN_ESTIMATE = 4,
    MCP_STATUS_SAMPLE_MAX = 16, /* per-class path samples in verbose freshness */
    MCP_REASONS_MAX = 8,        /* freshness reasons array ceiling (see below) */
};
#define MCP_MS_TO_US 1000LL
#define MCP_S_TO_US 1000000LL

#define SLEN(s) (sizeof(s) - 1)
#include "mcp/mcp.h"
#include "mcp/mcp_internal.h"
#include "mcp/architecture_jobs.h"
#include "mcp/detect_changes.h"
#include "mcp/test_impact.h"
#include "mcp/test_impact_engine.h"
#include "store/graph_mem.h"
#include "store/store.h"
#include "store/store_impact.h"
#include <sqlite3.h>
#include "cypher/cypher.h"
#include "discover/discover.h"
#include "pipeline/pipeline.h"
#include "callable_sig.h"       /* cbm_qn_callable_base_len */
#include "pipeline/doc_links.h" /* cbm_doclink_reason_name: the reasons the layer writes */
#include "pipeline/pass_cross_repo.h"
#include "git/git_context.h"
#include "cli/cli.h"
#include "watcher/watcher.h"
#include "foundation/mem.h"
#include "foundation/mem_core.h"
#include "foundation/sanitized.h"
#include "foundation/hash_table.h"
#include "foundation/dyn_array.h"
#include "foundation/json_writer.h"
#include "foundation/arena.h"
#include "foundation/diagnostics.h"
#include "foundation/platform.h"
#include "foundation/compat.h"
#include "foundation/compat_fs.h"
#include "foundation/compat_thread.h"
#include "foundation/log.h"
#include "foundation/limits.h"
#include "foundation/hash_table.h"
#include "foundation/subprocess.h"
#include "foundation/sha256.h"
#include "mcp/index_supervisor.h"
#include "mcp/compact_out.h"
#include "mcp/search_code_abi.h"
#include "foundation/str_util.h"
#include "foundation/workspace.h"
#include "foundation/dump_verify.h"
#include "foundation/compat_regex.h"
#include "pipeline/artifact.h"

#ifdef _WIN32
#include "foundation/win_utf8.h"
#include <direct.h>
#include <io.h>
#include <process.h>
#include <windows.h>
#define getpid _getpid
/* Write through the descriptor cbm_mkstemp returned rather than reopening its
 * path — see search_scratch_open. Mirrors config_toml_edit.c's toml_fdopen. */
#define mcp_fdopen _fdopen
#define mcp_close _close
#else
#include <fnmatch.h>
#include <unistd.h>
#include <poll.h>
#include <fcntl.h>
#include <sys/wait.h>
#define mcp_fdopen fdopen
#define mcp_close close
#endif
#include <yyjson/yyjson.h>
#include <ctype.h>
#include <limits.h>
#include <stdarg.h> // va_list, for the bounded help-list appender
#include <stdint.h> // int64_t
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <errno.h>
#include <stdatomic.h>

/* ══════════════════════════════════════════════════════════════════
 *  MCP SERVER
 * ══════════════════════════════════════════════════════════════════ */

struct cbm_mcp_server {
    cbm_store_t *store;     /* currently open project store (or NULL) */
    bool owns_store;        /* true if we opened the store */
    char *current_project;  /* which project store is open for (heap) */
    time_t store_last_used; /* last time cbm_mcp_resolve_store was called for a named project */
    /* Set by a query-only resolve that hit a confirmed-corrupt database and
     * left it in place (no quarantine, no rebuild). Error builders read this
     * so the tool reply names the corruption instead of a misleading
     * "project not found". */
    bool readonly_resolve_hit_corrupt;
    char readonly_corrupt_project[CBM_SZ_1K];

    /* Session + auto-index state */
    char session_root[CBM_SZ_1K];     /* detected project root path */
    char session_project[CBM_SZ_256]; /* derived project name */
    bool session_detected;            /* true after first detection attempt */
    char *allowed_root;               /* explicit per-session boundary (heap, nullable) */
    bool allowed_root_policy_set;     /* true even when explicit policy is unrestricted */
    bool background_tasks;            /* per-server update/auto-index work enabled */
    struct cbm_watcher *watcher;      /* external watcher ref (not owned) */
    struct cbm_config *config;        /* external config ref (not owned) */
    /* index_status watch visibility (#2167) */
    cbm_mcp_watch_status_fn watch_status_fn;
    void *watch_status_context;
    cbm_mcp_index_executor_fn index_executor;
    void *index_executor_context;
    cbm_mcp_index_status_fn index_status_provider; /* #2144; NULL outside the daemon */
    void *index_status_context;
    cbm_mcp_index_named_owner_fn index_named_owner;
    void *index_named_owner_context;
    cbm_proc_log_cb index_log_callback;
    void *index_log_context;
    cbm_mcp_project_mutation_begin_fn mutation_begin;
    cbm_mcp_project_mutation_try_begin_fn mutation_try_begin;
    cbm_mcp_project_mutation_end_fn mutation_end;
    void *mutation_context;
    cbm_mcp_quarantine_test_hook_fn quarantine_test_hook;
    void *quarantine_test_context;
    cbm_mcp_command_test_hook_fn command_test_hook;
    void *command_test_context;
#ifdef CBM_ENABLE_TEST_SEAMS
    cbm_mcp_auto_index_count_test_hook_fn auto_index_count_test_hook;
    void *auto_index_count_test_context;
    cbm_mcp_snapshot_read_test_hook_fn snapshot_read_test_hook;
    void *snapshot_read_test_context;
    cbm_mcp_snippet_capture_test_hook_fn snippet_capture_test_hook;
    void *snippet_capture_test_context;
    cbm_mcp_project_scan_test_hook_fn project_scan_test_hook;
    void *project_scan_test_context;
#endif
    bool read_batch_tool; /* this request's store reads run in a read batch */
    size_t search_output_limit_override;
    const char *search_scan_command_override;
    const char *search_scratch_dir_override; /* NULL = cbm_tmpdir() */
    uint64_t search_scan_timeout_override_ms;
    bool search_scan_timeout_override_set;
    cbm_thread_t autoindex_tid;
    bool autoindex_active; /* true if auto-index thread was started */

    /* Request-scoped cancellation. The flag is shared by every cancellable
     * operation reached during one tool dispatch; active_pipeline remains a
     * diagnostic pointer for index_repository only. */
    cbm_mutex_t request_scope_mutex;
    unsigned int request_scope_depth;
    atomic_int pipeline_cancel_requested;
    cbm_pipeline_t *active_pipeline; /* non-NULL while index_repository runs */
    int64_t active_request_id;       /* JSON-RPC id of the in-progress tool call */
    char *active_request_id_str;     /* string JSON-RPC id of the in-progress tool call */
    cbm_mcp_tool_profile_t tool_profile;
    cbm_architecture_jobs_t *architecture_jobs;
};

/* Open the right project's .db file for query tools.
 * Caches the connection — reopens only when project changes.
 * Tracks last-access time so the event loop can evict idle stores. */
typedef enum {
    STORE_RECOVERY_NONE,
    STORE_RECOVERY_BUSY,
    STORE_RECOVERY_TRY_GUARD_UNAVAILABLE,
    /* Query-only resolve: a confirmed-corrupt database was reported and left
     * in place. Not an error state of the recovery machinery — the caller is
     * expected to answer with the corruption, not retry. */
    STORE_RECOVERY_CORRUPT,
} store_recovery_status_t;

/* Bail with the right error when no store is available. */
#define REQUIRE_STORE(store, project)                                        \
    do {                                                                     \
        if (!(store)) {                                                      \
            char *_err = cbm_mcp_build_no_store_error_checked(srv, project); \
            char *_res = cbm_mcp_text_result(_err, true);                    \
            free(_err);                                                      \
            free(project);                                                   \
            return _res;                                                     \
        }                                                                    \
    } while (0)

typedef cbm_mcp_project_record_t mcp_project_record_t;

typedef enum {
    PROJECT_RECORD_SKIP = 0,
    PROJECT_RECORD_OK = 1,
    PROJECT_RECORD_OOM = -1,
} project_record_status_t;

/* query_graph response cursors bind one fully materialized result, not merely
 * an integer offset. Re-executing an unordered query may otherwise produce a
 * different order even while the store's coarse generation is unchanged.
 *
 * Token: q1.<generation>.<params-hash>.<result-digest>.<offset>.<seal>
 *
 * The SHA-256 materialization digest covers ordered columns and rows, explicit
 * NULL markers, engine truncation, and the warning. The short seal makes an
 * edited offset or token field fail closed instead of silently skipping rows.
 * It is an integrity checksum for an opaque token, not an authentication MAC.
 */
enum {
    QUERY_GRAPH_CURSOR_TOKEN_CAP = 224,
    QUERY_GRAPH_GENERATION_CAP = 96,
    QUERY_GRAPH_CURSOR_DIGEST_HEX_LEN = 32
};

/* doc_candidates for one index, explicit or unset: an explicit boolean
 * argument wins, else a doc_candidates setting the user set to a boolean.
 * Neither: unset, and the pipeline's index mode decides (on for full, off
 * for moderate and fast). The parent resolves an explicit value once and
 * passes it on, so a daemon job or supervised worker gets it as an argument
 * instead of reading a config of its own; an unset one is not passed. */
typedef enum {
    INDEX_DOC_CANDIDATES_BY_MODE = 0,
    INDEX_DOC_CANDIDATES_ON,
    INDEX_DOC_CANDIDATES_OFF,
} index_doc_candidates_t;

/* cbm_path_within_root with the root resolved once per request: search_code
 * checks every hit file and every rendered result against the same root, and
 * resolving the root again for each check was a third of a 500-result page.
 * An unresolvable root fails every check, exactly as cbm_path_within_root. */
typedef struct {
    char canonical[CBM_SZ_4K];
    bool resolved;
    /* Verdict per absolute path, for the life of one request: the reply is
     * rendered up to dozens of times while it is fitted to its byte budget,
     * and each render checks every result's file again. Keys are owned. */
    CBMHashTable *verdicts;
} root_containment_t;

typedef enum {
    MCP_SCAN_SUCCESS = 0,
    MCP_SCAN_COMMAND_FAILURE,
    MCP_SCAN_CONTAINED_COMMAND_FAILURE,
    MCP_SCAN_OUTPUT_LIMIT,
    MCP_SCAN_DEADLINE,
    MCP_SCAN_CANCELLED,
    MCP_SCAN_SUPERVISION_FAILURE,
} mcp_scan_cause_t;

/* ── mcp.c ── */

bool cbm_validate_project_name(const char *project);
bool cbm_path_within_root(const char *root_path, const char *abs_path);
char *cbm_mcp_heap_strdup(const char *s);
bool cbm_mcp_yy_mut_normalize_output_text(yyjson_mut_doc *doc, yyjson_mut_val *value,
                                          bool escape_reserved);
char *cbm_mcp_yy_doc_to_str(yyjson_mut_doc *doc);
const char *cbm_mcp_string_arg_buf(const char *args_json, const char *key, char *buf,
                                   size_t buf_sz);
char *cbm_mcp_canonicalize_repo_path_if_exists(char *repo_path);
bool cbm_mcp_repo_path_is_absolute(const char *path);
char *cbm_mcp_normalize_project_arg(char *project);
char *cbm_mcp_resolve_project_tail(char *project);
char *cbm_mcp_get_project_arg(const char *args_json);
bool cbm_mcp_wants_json(const char *args_json);
char *cbm_mcp_result_from_json(const char *args_json, const char *json);
char *cbm_mcp_try_read_override(const char *tool, const char *args, const void *options,
                                cbm_store_t *store, const char *project);
bool cbm_mcp_project_mutation_begin(cbm_mcp_server_t *srv, const char *project);
bool cbm_mcp_project_mutation_try_begin(cbm_mcp_server_t *srv, const char *project);
void cbm_mcp_project_mutation_end(cbm_mcp_server_t *srv, const char *project);
bool cbm_mcp_request_cancelled(const cbm_mcp_server_t *srv);
const char *cbm_mcp_cache_dir(char *buf, size_t bufsz);
const char *cbm_mcp_project_db_path(const char *project, char *buf, size_t bufsz);
cbm_store_t *cbm_mcp_resolve_store_internal(cbm_mcp_server_t *srv, const char *project,
                                            bool mutation_already_held, bool nonblocking_recovery,
                                            store_recovery_status_t *recovery_status,
                                            bool allow_autorecovery);
cbm_store_t *cbm_mcp_resolve_store(cbm_mcp_server_t *srv, const char *project);
char *cbm_mcp_build_project_list_error(cbm_mcp_server_t *srv, const char *reason);
char *cbm_mcp_build_no_store_error_checked(cbm_mcp_server_t *srv, const char *project);
bool cbm_mcp_project_has_adr(cbm_store_t *store, const char *project, const char *root_path);
void cbm_mcp_project_record_clear(mcp_project_record_t *record);
void cbm_mcp_read_project_stats(cbm_store_t *store, const char *project, int *nodes, int *edges);
bool cbm_mcp_read_project_metadata(cbm_store_t *store, const char *project, cbm_project_t *out);
project_record_status_t cbm_mcp_read_project_record_identity(const char *dir_path, const char *name,
                                                             int64_t size_bytes,
                                                             mcp_project_record_t *record);
char *cbm_mcp_verify_project_indexed(cbm_store_t *store, const char *project);
char *cbm_mcp_read_file_lines(const char *path, int start, int end);
char *cbm_mcp_project_root_from_store(cbm_store_t *store, const char *project);
char *cbm_mcp_get_project_root(cbm_mcp_server_t *srv, const char *project);
void cbm_mcp_invalidate_cached_store(cbm_mcp_server_t *srv);
void cbm_mcp_root_containment_init(root_containment_t *containment, const char *root_path);
void cbm_mcp_root_containment_free(root_containment_t *containment);
bool cbm_mcp_root_containment_check(root_containment_t *containment, const char *abs_path);

/* ── mcp_graph_tools.c ── */

char *cbm_mcp_handle_get_graph_schema(cbm_mcp_server_t *srv, const char *args);
size_t cbm_mcp_sg_qn_prefix_len(const char *qn, const char *name);
char *cbm_mcp_handle_search_graph(cbm_mcp_server_t *srv, const char *args);
char *cbm_mcp_handle_query_graph(cbm_mcp_server_t *srv, const char *args);

/* ── mcp_project_tools.c ── */

bool cbm_mcp_coverage_freshness_current(const char *freshness, bool content_verified);
const char *cbm_mcp_coverage_path_freshness_capture(cbm_store_t *store, const char *project,
                                                    const char *root_path, const char *rel_path,
                                                    bool *outside, bool *content_verified,
                                                    cbm_sb_t *captured, bool *captured_ok);
char *cbm_mcp_handle_check_index_coverage(cbm_mcp_server_t *srv, const char *args);
char *cbm_mcp_handle_index_status(cbm_mcp_server_t *srv, const char *args);
char *cbm_mcp_handle_delete_project(cbm_mcp_server_t *srv, const char *args);
char *cbm_mcp_handle_manage_adr(cbm_mcp_server_t *srv, const char *args);
char *cbm_mcp_handle_ingest_traces(cbm_mcp_server_t *srv, const char *args);

/* ── mcp_trace_tools.c ── */

int cbm_mcp_tree_hop_cmp_qn(const void *pa, const void *pb);
int cbm_mcp_clamp_depth(int depth, const char *tool);
char *cbm_mcp_handle_trace_call_path(cbm_mcp_server_t *srv, const char *args);
size_t cbm_mcp_utf8_sequence_len(const unsigned char *p, const unsigned char *end);
char *cbm_mcp_sanitize_utf8_lossy(const char *s);
char *cbm_mcp_handle_get_code_snippet(cbm_mcp_server_t *srv, const char *args);

/* ── mcp_search_code.c ── */

mcp_scan_cause_t cbm_mcp_search_scan_in_process(cbm_mcp_server_t *srv, const char *filelist_path,
                                                const char *pattern, bool use_regex, FILE *out,
                                                size_t output_limit, uint64_t deadline_ms);
char *cbm_mcp_handle_search_code(cbm_mcp_server_t *srv, const char *args);

/* ── mcp_child_process.c ── */

mcp_scan_cause_t cbm_mcp_run_shell_command_cancellable_bounded(
    cbm_mcp_server_t *srv, const char *command, char output_path[CBM_SZ_2K], size_t output_limit,
    uint64_t deadline_ms, bool deadline_enabled, bool deadline_latched, bool exit_one_is_no_match,
    bool git_child, cbm_proc_result_t *result_out);
int cbm_mcp_run_shell_command_cancellable(cbm_mcp_server_t *srv, const char *command,
                                          char output_path[CBM_SZ_2K],
                                          cbm_proc_result_t *result_out);
#ifndef _WIN32
/* POSIX-only: the unscoped search_code scan as find/sort argv stages feeding the
 * in-process scanner. */
mcp_scan_cause_t cbm_mcp_run_search_scan_argv(cbm_mcp_server_t *srv, bool use_regex,
                                              const char *file_pattern, const char *pattern,
                                              const char *filelist, const char *root_path,
                                              char output_path[CBM_SZ_2K], size_t output_limit,
                                              uint64_t deadline_ms, bool deadline_latched,
                                              cbm_proc_result_t *result_out);
#endif

/* ── mcp_detect_changes.c ── */

char *cbm_mcp_handle_detect_changes(cbm_mcp_server_t *srv, const char *args);

/* ── mcp_index_repository.c ── */

char *cbm_mcp_index_run_supervised_path_for_server(cbm_mcp_server_t *srv, const char *root_path);
index_doc_candidates_t cbm_mcp_index_doc_candidates_choice(cbm_mcp_server_t *srv, const char *args);
void cbm_mcp_index_doc_candidates_apply(cbm_pipeline_t *p, index_doc_candidates_t choice);
bool cbm_mcp_project_has_committed_index(const char *project);
char *cbm_mcp_handle_index_repository(cbm_mcp_server_t *srv, const char *args);

#endif /* CBM_MCP_PRIVATE_H */
