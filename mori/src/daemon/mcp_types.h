#ifndef MORI_DAEMON_MCP_TYPES_H
#define MORI_DAEMON_MCP_TYPES_H

/* Layouts shared with the native daemon entry points. */
#include "foundation/index_policy.h"
#include "foundation/subprocess.h"

typedef struct {
    cbm_proc_outcome_t outcome;
    int exit_code;
    int term_signal;
    bool cancellation_requested;
    bool forced;
    bool tree_quiesced;
    bool supervision_failed;

    bool response_missing;
    char last_phase[128];
    char worker_log[4096];
    bool response_rejected;
    cbm_index_resource_violation_t resource_violation;
    bool resource_probe_failed;

    bool publication_committed;
    char *response;
} cbm_index_worker_result_t;
typedef enum {
    CBM_INDEX_WORKER_POLL_ERROR = -1,
    CBM_INDEX_WORKER_POLL_RUNNING = 0,
    CBM_INDEX_WORKER_POLL_TERMINAL = 1,
} cbm_index_worker_poll_t;
typedef struct {
    const char *jsonrpc;
    const char *method;
    int64_t id;
    const char *id_str;
    bool has_id;
    const char *params_raw;
} cbm_jsonrpc_request_t;
typedef struct {
    int64_t id;
    const char *id_str;
    const char *result_json;
    const char *error_json;
    int error_code;
} cbm_jsonrpc_response_t;
typedef enum {
    CBM_MCP_TOOL_PROFILE_ALL = 0,

    CBM_MCP_TOOL_PROFILE_ANALYSIS = 1,
    CBM_MCP_TOOL_PROFILE_SCOUT = 2,
} cbm_mcp_tool_profile_t;

#endif
