/*
 * frontend.h — Stateless stdio bridge for a daemon-backed MCP session.
 */
#ifndef CBM_DAEMON_FRONTEND_H
#define CBM_DAEMON_FRONTEND_H

#include "daemon/bootstrap.h"
#include "daemon/runtime.h"
#include "daemon/mcp_types.h"

#include <stdbool.h>
#include <stdio.h>

/* Connection settings replayed when the authenticated daemon is replaced.
 * Background activation
 * from initialize is not restored here.
 * Pointer fields are borrowed for the complete frontend
 * call. */
typedef struct {
    cbm_daemon_bootstrap_config_t bootstrap;
    const char *session_root;
    const char *allowed_root;
    cbm_mcp_tool_profile_t tool_profile;
    uint8_t ui_update_mask;
    bool ui_enabled;
    int ui_port;
} cbm_daemon_frontend_session_config_t;

/* Parse one JSON-RPC message and recognize only the exact cancellation
 * notification method. String contents, nested fields, method prefixes, and
 * requests carrying an id are not cancellation notifications. */
bool cbm_daemon_frontend_is_cancellation_notification(const char *message);

/* Return true only when message is an exact cancellation notification whose
 * params.requestId has the same JSON type and value as the active request.
 * Empty, stale, and numeric-vs-string targets never authorize request
 * cancellation. */
bool cbm_daemon_frontend_cancellation_matches_request(const char *message, int64_t active_id,
                                                      const char *active_id_str);

/* The JSON-RPC error message answered for a cancelled request (#2144). A
 * cancelled index_repository call is usually a client deadline on a long
 * index, so its reply names the async alternative; every other request keeps
 * the plain message. Returns a static string free of JSON metacharacters. */
const char *cbm_daemon_frontend_cancelled_error_message(const char *request_message);

#if defined(CBM_ENABLE_TEST_SEAMS) && CBM_ENABLE_TEST_SEAMS
uint32_t cbm_daemon_frontend_test_eof_drain_ms(void);
/* Counts matching cancellations marked under the frontend mutex.
 * Tests snapshot this monotonic
 * count before sending a notification. */
uint64_t cbm_daemon_frontend_test_routed_cancellations(void);
/* Budget in ms that the most recent session replay gave its context and UI
 * settings requests. Recovery tests use distinct connect and startup budgets
 * and compare. */
uint32_t cbm_daemon_frontend_test_replay_timeout_ms(void);
#endif

/* Takes ownership of client.
 * A dedicated reader keeps observing stdin while one joinable worker performs
 * daemon requests. Kernel IPC close cancels
 * only this session's daemon work. EOF/parse failure closes the authenticated
 * session. A transport failure before the application frame is sent replaces
 * the daemon client and retries once. Sent or repeated failures terminate the
 * process so an agent waiting with stdin still open observes server EOF. */
int cbm_daemon_frontend_mcp_run(cbm_daemon_runtime_client_t *client,
                                const cbm_daemon_frontend_session_config_t *session, FILE *in,
                                FILE *out);

/* daemon/ipc/frontend_queue/ declares the same layouts in Rust. */
_Static_assert(sizeof(cbm_daemon_frontend_session_config_t) == 80, "session config layout");
_Static_assert(sizeof(cbm_jsonrpc_request_t) == 48, "JSON-RPC request layout");
_Static_assert(sizeof(cbm_jsonrpc_response_t) == 40, "JSON-RPC response layout");

#endif /* CBM_DAEMON_FRONTEND_H */
