/* Shared by http_server.c and the http_handlers_*.c files. Not a public API. */
#ifndef CBM_UI_HTTP_SERVER_INTERNAL_H
#define CBM_UI_HTTP_SERVER_INTERNAL_H

#include "ui/http_server.h"
#include "foundation/compat_thread.h"
#include "mcp/mcp.h"
#include "store/store.h"

#include <stdatomic.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* The transport consumes the reply synchronously. Headers and body may
 * reference stack or handler-owned buffers. */
typedef struct {
    cbm_ui_http_reply_fn send;
    void *context;
    int send_deadline_ms;
    char cors[256];
    char cors_json[512];
    char cors_html[512];
} ui_response_t;

/* ── Server state ─────────────────────────────────────────────── */

#define MAX_INDEX_JOBS 4
/* Capacity of the buffer POST /api/index resolves the root into, and of the
 * job field that buffer is copied to: the job carries the resolved string
 * whole, so the path handed to the daemon is the one the route checked. */
#define INDEX_JOB_ROOT_CAP 4096
#define INDEX_JOB_ERROR_CAP 256
/* GET /api/index-status sizes its body from the table: per entry the framing
 * below ({"slot":N,"status":"indexing","path":"","error":""} and a separator,
 * well under 64 bytes) plus both strings at cbm_json_escape's widest expansion,
 * six bytes for a control character (\u00XX). */
#define INDEX_STATUS_ENTRY_FRAMING 64
#define JSON_ESCAPE_MAX_EXPANSION 6

enum {
    HTTP_RUN_IDLE = 0,
    HTTP_RUN_SCHEDULED = 1,
    HTTP_RUN_RUNNING = 2,
    HTTP_RUN_COMPLETED = 3,
};

typedef struct {
    cbm_http_server_t *server;
    char root_path[INDEX_JOB_ROOT_CAP]; /* resolved form, see handle_index_start */
    char project_name[256];
    atomic_int status; /* 0=idle, 1=running, 2=done, 3=error */
    char error_msg[INDEX_JOB_ERROR_CAP];
    cbm_thread_t thread;
    bool thread_started;
    atomic_int completed;
} index_job_t;

struct cbm_http_server {
    mori_ui_http_transport_t *listener;
    cbm_mcp_server_t *mcp;       /* own MCP server instance (read-only) */
    struct cbm_watcher *watcher; /* external watcher ref (not owned) */
    cbm_http_index_executor_fn index_executor;
    void *index_executor_context;
    cbm_http_project_mutation_begin_fn mutation_begin;
    cbm_http_project_mutation_end_fn mutation_end;
    void *mutation_context;
    index_job_t index_jobs[MAX_INDEX_JOBS];
    atomic_int stop_flag;
    atomic_int run_state;
    int port;
    bool listener_ok;
    bool read_only;
    uint8_t readiness_secret[CBM_SHA256_DIGEST_LEN];
    bool readiness_secret_set;
};

/* ── Helpers defined in http_server.c ─────────────────────────── */

void reply_buf(ui_response_t *response, int status, const char *headers, const void *data,
               size_t len);
void replyf(ui_response_t *response, int status, const char *headers, const char *format, ...)
#if defined(__GNUC__) || defined(__clang__)
    __attribute__((format(printf, 4, 5)))
#endif
    ;
void http_appendf(char *buf, size_t bufsz, int *pos, const char *fmt, ...)
    __attribute__((format(printf, 4, 5)));
void db_path_for_project(const char *project, char *buf, size_t bufsz);
cbm_store_t *atlas_open_project(ui_response_t *c, const cbm_http_req_t *req, char *project,
                                size_t project_cap);
void atlas_reply_json(ui_response_t *c, char *json, int missing_status, const char *missing_body);

/* ── logs.rs ──────────────────────────────────────────────────── */

void mori_ui_logs_reply(const cbm_http_req_t *req, cbm_ui_http_reply_fn reply, void *context,
                        const char *headers, int deadline_ms);
void mori_ui_agent_events_reply(const cbm_http_req_t *req, cbm_ui_http_reply_fn reply,
                                void *context, const char *headers, int deadline_ms);
void mori_ui_log_reply(const cbm_http_req_t *req, cbm_ui_http_reply_fn reply, void *context,
                       const char *headers, int deadline_ms);
void mori_ui_config_reply(const char *version, const cbm_http_req_t *req,
                          cbm_ui_http_reply_fn reply, void *context, const char *headers,
                          int deadline_ms);
void mori_ui_runtime_config_reply(int port, const cbm_http_req_t *req, cbm_ui_http_reply_fn reply,
                                  void *context, int deadline_ms);

/* ── http_handlers_layout.c ───────────────────────────────────── */

void handle_layout(ui_response_t *c, const cbm_http_req_t *req);

/* ── http_handlers_atlas.c ────────────────────────────────────── */

void handle_atlas_tree(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_symbol(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_repository(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_trace(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_impact(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_blast(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_bridges(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_scent(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_flows(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_flow(ui_response_t *c, const cbm_http_req_t *req);

/* ── http_handlers_source.c ───────────────────────────────────── */

void handle_atlas_metrics(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_who(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_symbol_history(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_impact_analysis(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_why(ui_response_t *c, const cbm_http_req_t *req);
void handle_atlas_handout(ui_response_t *c, const cbm_http_req_t *req);

#endif /* CBM_UI_HTTP_SERVER_INTERNAL_H */
