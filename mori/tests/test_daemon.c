/*
 * test_daemon.c — Guards for shared MCP-daemon coordination and framing.
 */
#include "mcp_test_api.h"
#include "test_framework.h"

#include "daemon/daemon.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

TEST(daemon_client_ids_are_connection_bound) {
    cbm_daemon_coordinator_t *c = cbm_daemon_coordinator_new(250);
    ASSERT_NOT_NULL(c);

    cbm_daemon_client_id_t a = cbm_daemon_client_connected(c, 1000);
    cbm_daemon_client_id_t b = cbm_daemon_client_connected(c, 1001);
    ASSERT_NEQ(a, CBM_DAEMON_CLIENT_ID_INVALID);
    ASSERT_NEQ(b, CBM_DAEMON_CLIENT_ID_INVALID);
    ASSERT_NEQ(a, b);
    ASSERT_EQ(cbm_daemon_active_clients(c), 2);

    ASSERT_TRUE(cbm_daemon_client_disconnected(c, a, 1010));
    ASSERT_FALSE(cbm_daemon_client_disconnected(c, a, 1011));

    cbm_daemon_client_id_t c_id = cbm_daemon_client_connected(c, 1012);
    ASSERT_NEQ(c_id, CBM_DAEMON_CLIENT_ID_INVALID);
    ASSERT_NEQ(c_id, a); /* closed connection IDs are never recycled */
    ASSERT_NEQ(c_id, b);
    ASSERT_EQ(cbm_daemon_active_clients(c), 2);

    cbm_daemon_coordinator_free(c);
    PASS();
}

TEST(daemon_last_client_stops_immediately) {
    cbm_daemon_coordinator_t *c = cbm_daemon_coordinator_new(250);
    ASSERT_NOT_NULL(c);

    cbm_daemon_client_id_t client = cbm_daemon_client_connected(c, 5000);
    ASSERT_NEQ(client, CBM_DAEMON_CLIENT_ID_INVALID);
    ASSERT_EQ(cbm_daemon_coordinator_state(c), CBM_DAEMON_COORDINATOR_RUNNING);
    ASSERT_FALSE(cbm_daemon_should_exit(c, 5000));

    ASSERT_TRUE(cbm_daemon_client_disconnected(c, client, 5200));
    ASSERT_EQ(cbm_daemon_active_clients(c), 0);
    ASSERT_EQ(cbm_daemon_coordinator_state(c), CBM_DAEMON_COORDINATOR_STOPPING);
    ASSERT_TRUE(cbm_daemon_should_exit(c, 5200));

    /* STOPPING is terminal for this daemon instance. */
    ASSERT_EQ(cbm_daemon_client_connected(c, 5201), CBM_DAEMON_CLIENT_ID_INVALID);
    ASSERT_FALSE(cbm_daemon_client_disconnected(c, client, 5201));

    cbm_daemon_coordinator_free(c);
    PASS();
}

TEST(daemon_coordinator_holds_and_null_handles) {
    ASSERT_EQ(cbm_daemon_coordinator_state(NULL), CBM_DAEMON_COORDINATOR_STOPPING);
    ASSERT_EQ(cbm_daemon_active_clients(NULL), 0);
    ASSERT_FALSE(cbm_daemon_should_exit(NULL, 0));
    ASSERT_EQ(cbm_daemon_client_connected(NULL, 0), CBM_DAEMON_CLIENT_ID_INVALID);
    ASSERT_FALSE(cbm_daemon_client_disconnected(NULL, 1, 0));
    cbm_daemon_coordinator_set_permanent(NULL, true);
    cbm_daemon_coordinator_set_linger(NULL, true);
    cbm_daemon_coordinator_free(NULL);

    cbm_daemon_coordinator_t *c = cbm_daemon_coordinator_new(0);
    ASSERT_NOT_NULL(c);
    ASSERT_EQ(cbm_daemon_client_connected(c, 0), 1);
    ASSERT_FALSE(cbm_daemon_client_disconnected(c, CBM_DAEMON_CLIENT_ID_INVALID, 0));
    cbm_daemon_coordinator_set_linger(c, true);
    ASSERT_TRUE(cbm_daemon_client_disconnected(c, 1, 0));
    ASSERT_EQ(cbm_daemon_coordinator_state(c), CBM_DAEMON_COORDINATOR_RUNNING);
    ASSERT_FALSE(cbm_daemon_should_exit(c, 0));
    ASSERT_EQ(cbm_daemon_client_connected(c, 0), 2);
    /* Clearing the hold with a client attached changes nothing. */
    cbm_daemon_coordinator_set_linger(c, false);
    ASSERT_EQ(cbm_daemon_coordinator_state(c), CBM_DAEMON_COORDINATOR_RUNNING);
    cbm_daemon_coordinator_set_permanent(c, true);
    ASSERT_TRUE(cbm_daemon_client_disconnected(c, 2, 0));
    cbm_daemon_coordinator_set_linger(c, false);
    ASSERT_EQ(cbm_daemon_coordinator_state(c), CBM_DAEMON_COORDINATOR_RUNNING);
    /* Dropping permanence alone does not retire an idle coordinator. */
    cbm_daemon_coordinator_set_permanent(c, false);
    ASSERT_EQ(cbm_daemon_coordinator_state(c), CBM_DAEMON_COORDINATOR_RUNNING);
    cbm_daemon_coordinator_set_linger(c, false);
    ASSERT_EQ(cbm_daemon_coordinator_state(c), CBM_DAEMON_COORDINATOR_STOPPING);
    ASSERT_TRUE(cbm_daemon_should_exit(c, 0));
    /* A coordinator with clients still attached frees them. */
    cbm_daemon_coordinator_t *busy = cbm_daemon_coordinator_new(1);
    ASSERT_NOT_NULL(busy);
    ASSERT_EQ(cbm_daemon_client_connected(busy, 0), 1);
    cbm_daemon_coordinator_free(busy);
    cbm_daemon_coordinator_free(c);
    PASS();
}

TEST(daemon_frame_header_rejects_wrong_protocol_and_oversize) {
    uint8_t header[CBM_DAEMON_FRAME_HEADER_SIZE];
    cbm_daemon_frame_t frame;

    ASSERT_TRUE(cbm_daemon_frame_header_encode(header, CBM_DAEMON_FRAME_REQUEST, 0, 1234));
    ASSERT_TRUE(cbm_daemon_frame_header_decode(header, &frame));
    ASSERT_EQ(frame.type, CBM_DAEMON_FRAME_REQUEST);
    ASSERT_EQ(frame.flags, 0);
    ASSERT_EQ(frame.length, 1234);

    header[4] = (uint8_t)(CBM_DAEMON_RENDEZVOUS_FRAME_VERSION + 1);
    ASSERT_FALSE(cbm_daemon_frame_header_decode(header, &frame));
    ASSERT_FALSE(cbm_daemon_frame_header_decode(header, NULL));

    ASSERT_FALSE(cbm_daemon_frame_header_encode(header, CBM_DAEMON_FRAME_REQUEST, 0,
                                                CBM_DAEMON_MAX_FRAME_SIZE + 1));
    PASS();
}

TEST(daemon_sessions_keep_distinct_roots_and_allowed_root_policy) {
    cbm_mcp_server_t *a = cbm_mcp_server_new(NULL);
    cbm_mcp_server_t *b = cbm_mcp_server_new(NULL);
    ASSERT_NOT_NULL(a);
    ASSERT_NOT_NULL(b);

    ASSERT_TRUE(cbm_mcp_server_set_session_context(a, "/tmp/cbm-session-a", "/tmp"));
    ASSERT_TRUE(cbm_mcp_server_set_session_context(b, "/tmp/cbm-session-b", NULL));

    ASSERT_STR_EQ(cbm_mcp_server_session_root(a), "/tmp/cbm-session-a");
    ASSERT_STR_EQ(cbm_mcp_server_allowed_root(a), "/tmp");
    ASSERT_STR_EQ(cbm_mcp_server_session_root(b), "/tmp/cbm-session-b");
    ASSERT_NULL(cbm_mcp_server_allowed_root(b));
    ASSERT_STR_NEQ(cbm_mcp_server_session_project(a), cbm_mcp_server_session_project(b));

    cbm_mcp_server_free(a);
    cbm_mcp_server_free(b);
    PASS();
}

/* The session policy keeps a root in the spelling the daemon canonicalized it
 * to - the platform's native form, backslashes on Windows. The sensitive-root
 * and allowed-root containment checks compare that spelling byte-exact against
 * HOME and the granted roots, so a root respelled with forward slashes on the
 * way in stopped matching them, and $HOME was admitted for auto-index and
 * watch on Windows. One directory being one root for the job registry is
 * folded at that comparison, never by respelling the policy. */
TEST(daemon_session_context_keeps_the_policy_spelling_of_a_root) {
    cbm_mcp_server_t *srv = cbm_mcp_server_new(NULL);
    ASSERT_NOT_NULL(srv);

    ASSERT_TRUE(cbm_mcp_server_set_session_context(srv, "C:\\repos\\cbm", "C:\\repos"));
    ASSERT_STR_EQ(cbm_mcp_server_session_root(srv), "C:\\repos\\cbm");
    ASSERT_STR_EQ(cbm_mcp_server_allowed_root(srv), "C:\\repos");

    cbm_mcp_server_free(srv);
    PASS();
}

SUITE(daemon) {
    RUN_TEST(daemon_client_ids_are_connection_bound);
    RUN_TEST(daemon_last_client_stops_immediately);
    RUN_TEST(daemon_coordinator_holds_and_null_handles);
    RUN_TEST(daemon_frame_header_rejects_wrong_protocol_and_oversize);
    RUN_TEST(daemon_sessions_keep_distinct_roots_and_allowed_root_policy);
    RUN_TEST(daemon_session_context_keeps_the_policy_spelling_of_a_root);
}
