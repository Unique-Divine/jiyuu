/*
 * ipc_internal.h — Private seams used by daemon IPC tests.
 */
#ifndef CBM_DAEMON_IPC_INTERNAL_H
#define CBM_DAEMON_IPC_INTERNAL_H

#include "daemon/ipc.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Internal receive path for fixed-size unauthenticated protocol envelopes.
 * Payloads above max_payload_length poison the stream. The implementation must
 * reject from the decoded header before allocating or reading that payload. */
int cbm_daemon_ipc_receive_frame_bounded(cbm_daemon_ipc_connection_t *connection,
                                         uint32_t timeout_ms, uint32_t max_payload_length,
                                         cbm_daemon_frame_t *frame_out, uint8_t **payload_out);

/* Bounded receive of an answer the peer queued before it closed, on a
 * connection whose send just failed. A daemon at capacity or stopping answers
 * from its accept loop without reading the request and closes at once; when
 * that close lands before the client's first send, the send fails (EPIPE) and
 * poisons the connection although the complete answer is still queued for
 * reading, since a stream socket keeps it readable after the peer's close. A failed
 * send consumes no inbound bytes, so the inbound frame boundary is intact;
 * call this ONLY before anything was read from the connection. The connection
 * stays poisoned for sends afterwards. Returns like
 * cbm_daemon_ipc_receive_frame_bounded. */
int cbm_daemon_ipc_receive_frame_after_failed_send(cbm_daemon_ipc_connection_t *connection,
                                                   uint32_t timeout_ms, uint32_t max_payload_length,
                                                   cbm_daemon_frame_t *frame_out,
                                                   uint8_t **payload_out);

#endif /* CBM_DAEMON_IPC_INTERNAL_H */
