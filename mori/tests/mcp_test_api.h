#ifndef MORI_MCP_TEST_API_H
#define MORI_MCP_TEST_API_H

/* C tests exercise these native entry points in the Rust library. */
#include "daemon/mcp_types.h"
#include "mcp/mcp.h"
#include "pipeline/pipeline.h"
#include "store/store.h"
#include <stdatomic.h>

#define CBM_INDEX_WORKER_SINGLE_THREAD_ARG "--index-worker-single-thread"
#define CBM_INDEX_WORKER_MARKER_ARG "--index-worker-marker"
#define CBM_INDEX_WORKER_QUARANTINE_ARG "--index-worker-quarantine"
#define CBM_INDEX_WORKER_MEMORY_BUDGET_ARG "--index-worker-memory-budget-bytes"
#define CBM_INDEX_WORKER_BUILD_ARG "--index-worker-build"
#define CBM_INDEX_WORKER_PUBLISH_FENCE_ARG "--index-worker-publish-fence"
#define CBM_INDEX_WORKER_BUILD_FINGERPRINT_LENGTH 64U
#define CBM_INDEX_WORKER_BUILD_FINGERPRINT_SIZE 65U
#define CBM_INDEX_WORKER_LOG_START_EVENT "index.worker.start"
void cbm_index_set_worker_role(bool is_worker, const char *response_out);
void cbm_index_set_worker_role_options(bool is_worker, const char *response_out, bool single_thread,
                                       const char *marker_file, const char *quarantine_file,
                                       size_t memory_budget_bytes);
const char *cbm_index_worker_response_out(void);
void cbm_index_set_worker_publish_fence(const char *fence_file);
const char *cbm_index_worker_publish_fence(void);
bool cbm_index_worker_claim_publication(void);
void cbm_index_worker_log_begin(const char *args_json, const char *repo_path);
bool cbm_index_supervisor_capture_build_fingerprint(void);
const char *cbm_index_supervisor_build_fingerprint(void);
typedef struct {
    const char *expected_build_fingerprint;
    const char *args_json;
    const char *response_out;
    bool single_thread;
    const char *marker_file;
    const char *quarantine_file;
    size_t memory_budget_bytes;
    const char *publish_fence_file;
} cbm_index_worker_invocation_t;
typedef enum {
    CBM_INDEX_WORKER_ARGV_NOT_WORKER = 0,
    CBM_INDEX_WORKER_ARGV_VALID,
    CBM_INDEX_WORKER_ARGV_INVALID,
    CBM_INDEX_WORKER_ARGV_BUILD_UNAVAILABLE,
    CBM_INDEX_WORKER_ARGV_BUILD_MISMATCH,
} cbm_index_worker_argv_status_t;
cbm_index_worker_argv_status_t cbm_index_worker_parse_process_argv(
    int argc, char *const argv[], cbm_index_worker_invocation_t *invocation_out);
const char *cbm_index_worker_argv_status_message(cbm_index_worker_argv_status_t status);
void cbm_index_supervisor_mark_host(void);
int cbm_index_supervisor_spawn_count(void);
int cbm_index_supervisor_spawn_st_count(void);
typedef struct cbm_index_worker_handle cbm_index_worker_handle_t;
size_t cbm_index_worker_job_memory_limit(size_t memory_budget_bytes);
int cbm_index_worker_start(const char *args_json, size_t memory_budget_bytes, bool single_thread,
                           const char *marker_file, const char *quarantine_file,
                           cbm_index_worker_handle_t **handle_out);
int cbm_index_worker_start_with_policy(const char *args_json, size_t memory_budget_bytes,
                                       const cbm_index_resource_policy_t *resource_policy,
                                       bool single_thread, const char *marker_file,
                                       const char *quarantine_file, uint64_t duration_origin_ms,
                                       cbm_index_worker_handle_t **handle_out);
int cbm_index_worker_start_with_log(const char *args_json, size_t memory_budget_bytes,
                                    bool single_thread, const char *marker_file,
                                    const char *quarantine_file, cbm_proc_log_cb log_callback,
                                    void *log_context, cbm_index_worker_handle_t **handle_out);
cbm_index_worker_poll_t cbm_index_worker_poll(cbm_index_worker_handle_t *handle,
                                              const cbm_index_worker_result_t **result_out);
bool cbm_index_worker_request_cancel(cbm_index_worker_handle_t *handle);
const char *cbm_index_worker_response_path(const cbm_index_worker_handle_t *handle);
const char *cbm_index_worker_log_path(const cbm_index_worker_handle_t *handle);
void cbm_index_worker_destroy(cbm_index_worker_handle_t *handle);
int cbm_index_spawn_worker_with_log_cancel(const char *args_json, bool single_thread,
                                           const char *marker_file, const char *quarantine_file,
                                           cbm_proc_log_cb log_callback, void *log_context,
                                           const atomic_int *cancel_requested,
                                           cbm_index_worker_result_t *result);
void cbm_index_worker_result_free(cbm_index_worker_result_t *result);
typedef uint64_t (*cbm_index_supervisor_clock_fn)(void *context);
typedef cbm_proc_tree_rss_status_t (*cbm_index_supervisor_rss_fn)(cbm_subprocess_t *process,
                                                                  uint64_t *rss_bytes,
                                                                  void *context);
void cbm_index_supervisor_set_resource_hooks_for_testing(cbm_index_supervisor_clock_fn clock_fn,
                                                         cbm_index_supervisor_rss_fn rss_fn,
                                                         void *context);
void cbm_index_supervisor_reset_resource_hooks_for_testing(void);
const char *cbm_index_worker_publish_fence_path_for_testing(
    const cbm_index_worker_handle_t *handle);
typedef struct {
    char *buf;
    size_t len;
    size_t cap;
    bool oom;
} cbm_sb_t;
void cbm_sb_init(cbm_sb_t *sb);
char *cbm_sb_finish(cbm_sb_t *sb);
bool cbm_output_encode_text(const char *data, size_t len, char **encoded, size_t *encoded_len);
void cbm_tree_cell_str(cbm_sb_t *sb, const char *val, bool first);
void cbm_tree_table_rows(cbm_sb_t *sb, const char *key, int nrows, const char *const *cols,
                         int ncols, const char *const *cells);
void cbm_tree_table_rows_typed(cbm_sb_t *sb, const char *key, int nrows, const char *const *cols,
                               int ncols, const char *const *cells, const bool *string_cols);
void cbm_tree_table_rows_profiled(cbm_sb_t *sb, const char *key, int nrows, const char *const *cols,
                                  int ncols, const char *const *cells, const bool *string_cols,
                                  const bool *prefix_cols);
char *cbm_json_to_tree(const char *json);
typedef struct cbm_architecture_jobs cbm_architecture_jobs_t;
cbm_architecture_jobs_t *cbm_architecture_jobs_new(void);
void cbm_architecture_jobs_free(cbm_architecture_jobs_t *jobs);
char *cbm_architecture_jobs_request(cbm_architecture_jobs_t *jobs, cbm_store_t *store,
                                    const char *project, int64_t entry_node_id);
typedef struct cbm_store cbm_store_t;
struct cbm_config;
int cbm_jsonrpc_parse(const char *line, cbm_jsonrpc_request_t *out);
void cbm_jsonrpc_request_free(cbm_jsonrpc_request_t *r);
char *cbm_jsonrpc_format_response(const cbm_jsonrpc_response_t *resp);
char *cbm_jsonrpc_format_error(int64_t id, int code, const char *message);
char *cbm_mcp_text_result(const char *text, bool is_error);
char *cbm_mcp_tool_result_add_notice(char *result, const char *notice);
bool cbm_mcp_cancel_request_matches(const char *params_json, int64_t active_id,
                                    const char *active_id_str);
char *cbm_mcp_tools_list(void);
const char *cbm_mcp_tool_input_schema(const char *tool_name);
int cbm_mcp_tool_count(void);
const char *cbm_mcp_tool_name(int index);
const char *cbm_mcp_tool_description(const char *tool_name);
char *cbm_mcp_tools_help_list(void);
char *cbm_mcp_initialize_response(const char *params_json);
char *cbm_mcp_get_string_arg(const char *args_json, const char *key);
int cbm_mcp_get_int_arg(const char *args_json, const char *key, int default_val);
bool cbm_mcp_get_bool_arg(const char *args_json, const char *key);
char *cbm_mcp_get_tool_name(const char *params_json);
char *cbm_mcp_get_arguments(const char *params_json);
int cbm_mcp_parse_tool_profile_args(int argc, const char *const argv[const],
                                    cbm_mcp_tool_profile_t *profile_out);
bool cbm_mcp_tool_profile_allows_http(cbm_mcp_tool_profile_t profile);
typedef char *(*cbm_mcp_index_executor_fn)(void *context, const char *repo_path,
                                           const char *args_json, bool async);
typedef bool (*cbm_mcp_project_mutation_begin_fn)(void *context, const char *project);
typedef void (*cbm_mcp_project_mutation_end_fn)(void *context, const char *project);
typedef bool (*cbm_mcp_project_mutation_try_begin_fn)(void *context, const char *project);
void cbm_mcp_server_set_tool_profile(cbm_mcp_server_t *srv, cbm_mcp_tool_profile_t profile);
typedef struct {
    bool watched;
    const char *reason;
    const char *strategy;
    int poll_interval_ms;
    int64_t last_scan_unix_s;
    int index_failures;
} cbm_mcp_watch_status_t;
void cbm_mcp_server_set_config(cbm_mcp_server_t *srv, struct cbm_config *cfg);
bool cbm_mcp_server_set_session_context(cbm_mcp_server_t *srv, const char *session_root,
                                        const char *allowed_root);
const char *cbm_mcp_server_session_root(const cbm_mcp_server_t *srv);
const char *cbm_mcp_server_session_project(const cbm_mcp_server_t *srv);
const char *cbm_mcp_server_allowed_root(const cbm_mcp_server_t *srv);
void cbm_mcp_server_set_index_executor(cbm_mcp_server_t *srv, cbm_mcp_index_executor_fn executor,
                                       void *context);
void cbm_mcp_server_set_project_mutation_guard(cbm_mcp_server_t *srv,
                                               cbm_mcp_project_mutation_begin_fn begin,
                                               cbm_mcp_project_mutation_end_fn end, void *context);
void cbm_mcp_server_set_project_mutation_try_guard(cbm_mcp_server_t *srv,
                                                   cbm_mcp_project_mutation_try_begin_fn try_begin);
char *cbm_mcp_server_handle(cbm_mcp_server_t *srv, const char *line);
typedef struct {
    const char *data;
    size_t len;
} cbm_mcp_cypher_cell_t;
typedef struct {
    void *context;
    bool (*begin)(void *context, const cbm_mcp_cypher_cell_t *columns, size_t column_count,
                  size_t row_capacity, bool truncated, cbm_mcp_cypher_cell_t warning);
    bool (*row)(void *context, const cbm_mcp_cypher_cell_t *cells);
    void (*storage_error)(void *context, cbm_mcp_cypher_cell_t detail);
} cbm_mcp_cypher_sink_t;
typedef struct {
    int limit;
    int offset;
    bool include_properties;
} cbm_mcp_graph_schema_options_t;
char *cbm_mcp_index_worker_no_response_failure(const char *args,
                                               const cbm_index_worker_result_t *worker_result);
typedef enum {
    CBM_MCP_SUPERVISED_RESULT_FALLBACK = 0,
    CBM_MCP_SUPERVISED_RESULT_SUCCESS,
    CBM_MCP_SUPERVISED_RESULT_RESOURCE_FAILURE,
    CBM_MCP_SUPERVISED_RESULT_CONTAINED_FAILURE,
    CBM_MCP_SUPERVISED_RESULT_UNSAFE_TERMINAL,
} cbm_mcp_supervised_result_disposition_t;
cbm_mcp_supervised_result_disposition_t cbm_mcp_supervised_result_disposition(
    int spawn_result, const cbm_index_worker_result_t *worker_result);
char *cbm_mcp_index_run_supervised_path(const char *root_path);
void cbm_mcp_server_evict_idle(cbm_mcp_server_t *srv, int timeout_s);
bool cbm_mcp_server_has_cached_store(cbm_mcp_server_t *srv);
cbm_store_t *cbm_mcp_server_store(cbm_mcp_server_t *srv);
void cbm_mcp_server_set_project(cbm_mcp_server_t *srv, const char *project);
bool cbm_mcp_server_cancel_active(cbm_mcp_server_t *srv);
bool cbm_mcp_server_request_scope_begin(cbm_mcp_server_t *srv);
void cbm_mcp_server_request_scope_end(cbm_mcp_server_t *srv);
int cbm_index_restart_cap_for_testing(void);
typedef struct {
    const cbm_node_t *node;
    double probability;
    const char *kind;
    const char *position;
    int shared_terms;
    int name_tokens;
    bool has_shared_terms;
    bool has_name_tokens;
} cbm_mcp_snippet_candidate_t;
typedef bool (*cbm_mcp_quarantine_test_hook_fn)(void *context, const char *step);
typedef bool (*cbm_mcp_command_test_hook_fn)(void *context, const char *command);
void cbm_mcp_doc_links_test_fail_sample_alloc_after(int successful_copies);
bool cbm_mcp_doc_links_test_sample_alloc_failed(void);
void cbm_mcp_server_set_quarantine_test_hook(cbm_mcp_server_t *srv,
                                             cbm_mcp_quarantine_test_hook_fn hook, void *context);
void cbm_mcp_server_set_command_test_hook(cbm_mcp_server_t *srv, cbm_mcp_command_test_hook_fn hook,
                                          void *context);
void cbm_mcp_server_set_search_output_limit_for_test(cbm_mcp_server_t *srv, size_t limit);
void cbm_mcp_server_set_search_scan_command_for_test(cbm_mcp_server_t *srv, const char *command);
void cbm_mcp_server_set_search_scan_timeout_for_test(cbm_mcp_server_t *srv, uint64_t timeout_ms,
                                                     bool override_set);
void cbm_mcp_server_set_search_scratch_dir_for_test(cbm_mcp_server_t *srv, const char *dir);
int cbm_mcp_search_scan_for_test(cbm_mcp_server_t *srv, const char *filelist_path,
                                 const char *pattern, bool use_regex, const char *out_path,
                                 size_t output_limit, uint64_t deadline_ms);
typedef struct {
    bool serving_index_existed;
    bool publication_committed;
} cbm_mcp_index_request_facts_t;
void cbm_mcp_index_request_facts_begin(const char *args, cbm_mcp_index_request_facts_t *facts);
void cbm_mcp_index_request_facts_record(cbm_mcp_index_request_facts_t *facts,
                                        const cbm_index_worker_result_t *worker_result);
char *cbm_mcp_index_worker_resource_response(const char *args,
                                             const cbm_index_worker_result_t *worker_result,
                                             const cbm_mcp_index_request_facts_t *facts);
const char *cbm_mcp_edge_strategy_class(const char *strategy);
bool cbm_mcp_auto_index_within_file_limit(const char *root_path, int file_limit,
                                          int *file_count_out);
bool cbm_mcp_ignore_worktrees_enabled(const cbm_mcp_server_t *srv);
bool cbm_mcp_ignore_worktrees_runtime_enabled(const cbm_mcp_server_t *srv);
bool cbm_detect_node_in_hunks(const cbm_node_t *node, const cbm_changed_hunk_t *hunks,
                              int hunk_count, const char *file);
bool cbm_search_code_file_pattern_can_prefilter(const char *file_pattern);
bool cbm_search_code_windows_path_matches_prefilter(const char *path, const char *file_pattern);
void cbm_search_code_build_grep_cmd(char *cmd, size_t cmd_sz, bool use_regex, bool scoped,
                                    const char *file_pattern, const char *tmpfile,
                                    const char *filelist, const char *root_path);
typedef bool (*cbm_mcp_snapshot_read_test_hook_fn)(void *context, const char *absolute_path);
void cbm_mcp_server_set_snapshot_read_test_hook(cbm_mcp_server_t *srv,
                                                cbm_mcp_snapshot_read_test_hook_fn hook,
                                                void *context);
typedef void (*cbm_mcp_snippet_capture_test_hook_fn)(void *context, const char *rel_path);
void cbm_mcp_server_set_snippet_capture_test_hook(cbm_mcp_server_t *srv,
                                                  cbm_mcp_snippet_capture_test_hook_fn hook,
                                                  void *context);
typedef void (*cbm_mcp_project_scan_test_hook_fn)(void *context, const char *db_file);
void cbm_mcp_server_set_project_scan_test_hook(cbm_mcp_server_t *srv,
                                               cbm_mcp_project_scan_test_hook_fn hook,
                                               void *context);
char *cbm_mcp_render_search_rows_for_testing(const char *const *qualified_names,
                                             const char *const *file_paths, int row_count,
                                             bool json_format);
char *cbm_mcp_render_raw_preview_for_testing(const char *content, bool content_offset_set,
                                             size_t content_offset, bool json_format);
char *cbm_mcp_render_semantic_paging_for_testing(int total, int offset, int returned, int limit,
                                                 bool total_exact, bool json_format);

#endif
