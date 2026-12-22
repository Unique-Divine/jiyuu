/*
 * daemon.h: Process-local coordination and wire framing for the CBM daemon.
 * Implemented in Rust (coordinator.rs and ipc/native.rs).
 *
 * Transport and worker supervision live outside this module. The coordinator
 * binds clients to transport connections and defines the daemon's terminal
 * shutdown transition.
 */
#ifndef CBM_DAEMON_H
#define CBM_DAEMON_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* Permanent framing version for the account-wide rendezvous endpoint. Never
 * bump this for detailed runtime payload changes: a client and a daemon that
 * cannot work together must still exchange the stable HELLO conflict envelope.
 * CBM_DAEMON_PROTOCOL_VERSION (service.h) is the number to raise for those. */
#define CBM_DAEMON_RENDEZVOUS_FRAME_VERSION 1U
#define CBM_DAEMON_FRAME_HEADER_SIZE 12U
#define CBM_DAEMON_MAX_FRAME_SIZE (10U * 1024U * 1024U)
#define CBM_DAEMON_KEY_SIZE 17U

typedef enum {
    CBM_DAEMON_FRAME_REQUEST = 1,
    CBM_DAEMON_FRAME_RESPONSE = 2,
} cbm_daemon_frame_type_t;

typedef struct {
    cbm_daemon_frame_type_t type;
    uint16_t flags;
    uint32_t length;
} cbm_daemon_frame_t;

typedef struct cbm_daemon_coordinator cbm_daemon_coordinator_t;

typedef uint64_t cbm_daemon_client_id_t;

#define CBM_DAEMON_CLIENT_ID_INVALID ((cbm_daemon_client_id_t)0)

typedef enum {
    CBM_DAEMON_COORDINATOR_RUNNING = 1,
    CBM_DAEMON_COORDINATOR_STOPPING = 2,
} cbm_daemon_coordinator_state_t;

/* Connections own client lifetime, so lease_timeout_ms and the now_ms
 * arguments below are unused. */
cbm_daemon_coordinator_t *cbm_daemon_coordinator_new(uint64_t lease_timeout_ms);

/* A PERMANENT coordinator (backing a `daemon start` generation) never
 * self-transitions to STOPPING when its client count reaches zero; only the
 * explicit stop/drain paths end it. */
void cbm_daemon_coordinator_set_permanent(cbm_daemon_coordinator_t *coordinator, bool permanent);
/* Transient, runtime-driven hold (distinct from `permanent`) that keeps an
 * ephemeral coordinator RUNNING — still admitting new clients — after its last
 * client disconnects, while other clients are still mid-bootstrap racing
 * connect() (cold-storm race, 2026-09). Setting it before the last disconnect
 * suppresses the self-transition to STOPPING; clearing it while the coordinator
 * is already idle transitions to STOPPING at once, so retirement stays prompt
 * and bounded. Has no effect on a permanent coordinator. */
void cbm_daemon_coordinator_set_linger(cbm_daemon_coordinator_t *coordinator, bool linger);
/* The caller must first quiesce coordinator calls. */
void cbm_daemon_coordinator_free(cbm_daemon_coordinator_t *coordinator);

cbm_daemon_coordinator_state_t cbm_daemon_coordinator_state(cbm_daemon_coordinator_t *coordinator);

/* Client IDs are daemon-issued, nonzero, monotonic, and never recycled. */
cbm_daemon_client_id_t cbm_daemon_client_connected(cbm_daemon_coordinator_t *coordinator,
                                                   uint64_t now_ms);
bool cbm_daemon_client_disconnected(cbm_daemon_coordinator_t *coordinator,
                                    cbm_daemon_client_id_t client_id, uint64_t now_ms);
size_t cbm_daemon_active_clients(cbm_daemon_coordinator_t *coordinator);

/* STOPPING is terminal. Exit is ready once every client is gone. */
bool cbm_daemon_should_exit(cbm_daemon_coordinator_t *coordinator, uint64_t now_ms);

/* Encode/decode the permanently stable 12-byte "CBMD" rendezvous frame header
 * in network byte order. Detailed operation ABIs live above this framing. */
bool cbm_daemon_frame_header_encode(uint8_t header[CBM_DAEMON_FRAME_HEADER_SIZE],
                                    cbm_daemon_frame_type_t type, uint16_t flags, uint32_t length);
bool cbm_daemon_frame_header_decode(const uint8_t header[CBM_DAEMON_FRAME_HEADER_SIZE],
                                    cbm_daemon_frame_t *frame);

#endif /* CBM_DAEMON_H */
