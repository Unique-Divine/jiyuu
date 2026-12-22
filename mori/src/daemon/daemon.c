/*
 * daemon.c — Process-local coordination and wire framing for the CBM daemon.
 */
#include "daemon/daemon.h"
#include "foundation/sanitized.h"
#include "daemon/ipc_codec.h"

#include "foundation/compat_thread.h"

#include <stdlib.h>
#include <string.h>

typedef struct cbm_daemon_client {
    cbm_daemon_client_id_t id;
    struct cbm_daemon_client *next;
} cbm_daemon_client_t;

struct cbm_daemon_coordinator {
    cbm_mutex_t mutex;
    cbm_daemon_client_t *clients;
    size_t client_count;
    /* See cbm_daemon_coordinator_set_permanent. */
    bool permanent;
    /* See cbm_daemon_coordinator_set_linger. Distinct from `permanent`: a
     * transient, runtime-driven hold that keeps an ephemeral coordinator
     * admitting while cohort participants are still mid-bootstrap (cold-storm
     * race, 2026-09). Clearing it while idle retires the coordinator at once. */
    bool linger;
    cbm_daemon_client_id_t last_client_id;
    cbm_daemon_coordinator_state_t state;
};

static cbm_daemon_client_id_t issue_client_id_locked(cbm_daemon_coordinator_t *coordinator) {
    if (coordinator->last_client_id == UINT64_MAX) {
        return CBM_DAEMON_CLIENT_ID_INVALID;
    }
    coordinator->last_client_id++;
    return coordinator->last_client_id;
}

void cbm_daemon_coordinator_set_permanent(cbm_daemon_coordinator_t *coordinator, bool permanent) {
    if (!coordinator) {
        return;
    }
    cbm_mutex_lock(&coordinator->mutex);
    coordinator->permanent = permanent;
    cbm_mutex_unlock(&coordinator->mutex);
}

void cbm_daemon_coordinator_set_linger(cbm_daemon_coordinator_t *coordinator, bool linger) {
    if (!coordinator) {
        return;
    }
    cbm_mutex_lock(&coordinator->mutex);
    coordinator->linger = linger;
    /* Clearing the hold while the coordinator is already idle is the retirement
     * signal: an ephemeral generation whose cohort participants have all
     * connected and left (or whose linger window elapsed) transitions to
     * STOPPING now, exactly as the last-client disconnect would have. */
    if (!linger && !coordinator->permanent && coordinator->client_count == 0 &&
        coordinator->state == CBM_DAEMON_COORDINATOR_RUNNING) {
        coordinator->state = CBM_DAEMON_COORDINATOR_STOPPING;
    }
    cbm_mutex_unlock(&coordinator->mutex);
}

cbm_daemon_coordinator_t *cbm_daemon_coordinator_new(uint64_t lease_timeout_ms) {
    (void)lease_timeout_ms;
    cbm_daemon_coordinator_t *coordinator = calloc(1, sizeof(*coordinator));
    if (!coordinator) {
        return NULL;
    }
    cbm_mutex_init(&coordinator->mutex);
    coordinator->state = CBM_DAEMON_COORDINATOR_RUNNING;
    return coordinator;
}

void cbm_daemon_coordinator_free(cbm_daemon_coordinator_t *coordinator) {
    if (!coordinator) {
        return;
    }

    cbm_daemon_client_t *client = coordinator->clients;
    while (client) {
        cbm_daemon_client_t *next = client->next;
        free(client);
        client = next;
    }

    cbm_mutex_destroy(&coordinator->mutex);
    free(coordinator);
}

cbm_daemon_coordinator_state_t cbm_daemon_coordinator_state(cbm_daemon_coordinator_t *coordinator) {
    if (!coordinator) {
        return CBM_DAEMON_COORDINATOR_STOPPING;
    }
    cbm_mutex_lock(&coordinator->mutex);
    cbm_daemon_coordinator_state_t state = coordinator->state;
    cbm_mutex_unlock(&coordinator->mutex);
    return state;
}

cbm_daemon_client_id_t cbm_daemon_client_connected(cbm_daemon_coordinator_t *coordinator,
                                                   uint64_t now_ms) {
    (void)now_ms;
    if (!coordinator) {
        return CBM_DAEMON_CLIENT_ID_INVALID;
    }

    cbm_daemon_client_t *client = malloc(sizeof(*client));
    if (!client) {
        return CBM_DAEMON_CLIENT_ID_INVALID;
    }

    cbm_mutex_lock(&coordinator->mutex);
    if (coordinator->state != CBM_DAEMON_COORDINATOR_RUNNING) {
        cbm_mutex_unlock(&coordinator->mutex);
        free(client);
        return CBM_DAEMON_CLIENT_ID_INVALID;
    }
    cbm_daemon_client_id_t client_id = issue_client_id_locked(coordinator);
    if (client_id == CBM_DAEMON_CLIENT_ID_INVALID) {
        cbm_mutex_unlock(&coordinator->mutex);
        free(client);
        return CBM_DAEMON_CLIENT_ID_INVALID;
    }
    client->id = client_id;
    client->next = coordinator->clients;
    coordinator->clients = client;
    coordinator->client_count++;
    cbm_mutex_unlock(&coordinator->mutex);
    return client_id;
}

bool cbm_daemon_client_disconnected(cbm_daemon_coordinator_t *coordinator,
                                    cbm_daemon_client_id_t client_id, uint64_t now_ms) {
    (void)now_ms;
    if (!coordinator || client_id == CBM_DAEMON_CLIENT_ID_INVALID) {
        return false;
    }

    cbm_mutex_lock(&coordinator->mutex);
    cbm_daemon_client_t **cursor = &coordinator->clients;
    while (*cursor && (*cursor)->id != client_id) {
        cursor = &(*cursor)->next;
    }
    if (!*cursor) {
        cbm_mutex_unlock(&coordinator->mutex);
        return false;
    }
    cbm_daemon_client_t *client = *cursor;
    *cursor = client->next;
    free(client);
    coordinator->client_count--;
    if (coordinator->client_count == 0 && !coordinator->permanent && !coordinator->linger) {
        coordinator->state = CBM_DAEMON_COORDINATOR_STOPPING;
    }
    cbm_mutex_unlock(&coordinator->mutex);
    return true;
}

size_t cbm_daemon_active_clients(cbm_daemon_coordinator_t *coordinator) {
    if (!coordinator) {
        return 0;
    }
    cbm_mutex_lock(&coordinator->mutex);
    size_t count = coordinator->client_count;
    cbm_mutex_unlock(&coordinator->mutex);
    return count;
}

bool cbm_daemon_should_exit(cbm_daemon_coordinator_t *coordinator, uint64_t now_ms) {
    (void)now_ms;
    if (!coordinator) {
        return false;
    }
    cbm_mutex_lock(&coordinator->mutex);
    bool should_exit = coordinator->state == CBM_DAEMON_COORDINATOR_STOPPING &&
                       coordinator->client_count == 0;
    cbm_mutex_unlock(&coordinator->mutex);
    return should_exit;
}

bool cbm_daemon_frame_header_encode(uint8_t header[CBM_DAEMON_FRAME_HEADER_SIZE],
                                    cbm_daemon_frame_type_t type, uint16_t flags, uint32_t length) {
    if (!mori_ipc_frame_header_encode(header, (int)type, flags, length)) {
        return false;
    }
    CBM_MSAN_WRITTEN(header, CBM_DAEMON_FRAME_HEADER_SIZE);
    return true;
}

bool cbm_daemon_frame_header_decode(const uint8_t header[CBM_DAEMON_FRAME_HEADER_SIZE],
                                    cbm_daemon_frame_t *frame) {
    return cbm_daemon_frame_header_decode_bounded(header, CBM_DAEMON_MAX_FRAME_SIZE, frame);
}

bool cbm_daemon_frame_header_decode_bounded(const uint8_t header[CBM_DAEMON_FRAME_HEADER_SIZE],
                                           uint32_t max_payload_length, cbm_daemon_frame_t *frame) {
    uint8_t type;
    uint16_t flags;
    uint32_t length;
    if (!frame ||
        !mori_ipc_frame_header_decode(header, max_payload_length, &type, &flags, &length)) {
        return false;
    }
    CBM_MSAN_WRITTEN(&type, sizeof(type));
    CBM_MSAN_WRITTEN(&flags, sizeof(flags));
    CBM_MSAN_WRITTEN(&length, sizeof(length));
    frame->type = (cbm_daemon_frame_type_t)type;
    frame->flags = flags;
    frame->length = length;
    return true;
}
