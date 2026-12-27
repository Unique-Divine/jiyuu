use super::*;

#[test]
fn connection_bound_ids() {
    let c = cbm_daemon_coordinator_new(250);
    assert!(!c.is_null());
    // SAFETY: the coordinator stays live until the final free.
    unsafe {
        let a = cbm_daemon_client_connected(c, 1000);
        let b = cbm_daemon_client_connected(c, 1001);
        assert_ne!(a, 0);
        assert_ne!(b, 0);
        assert_ne!(a, b);
        assert_eq!(cbm_daemon_active_clients(c), 2);
        assert!(cbm_daemon_client_disconnected(c, a, 1010));
        assert!(!cbm_daemon_client_disconnected(c, a, 1011));
        let next = cbm_daemon_client_connected(c, 1012);
        assert!(![0, a, b].contains(&next));
        assert_eq!(cbm_daemon_active_clients(c), 2);
        cbm_daemon_coordinator_free(c);
    }
}

#[test]
fn last_client_stops_immediately() {
    let c = cbm_daemon_coordinator_new(250);
    assert!(!c.is_null());
    // SAFETY: the coordinator stays live until the final free.
    unsafe {
        let client = cbm_daemon_client_connected(c, 5000);
        assert_ne!(client, 0);
        assert_eq!(cbm_daemon_coordinator_state(c), RUNNING);
        assert!(!cbm_daemon_should_exit(c, 5000));
        assert!(cbm_daemon_client_disconnected(c, client, 5200));
        assert_eq!(cbm_daemon_active_clients(c), 0);
        assert_eq!(cbm_daemon_coordinator_state(c), STOPPING);
        assert!(cbm_daemon_should_exit(c, 5200));
        assert_eq!(cbm_daemon_client_connected(c, 5201), 0);
        assert!(!cbm_daemon_client_disconnected(c, client, 5201));
        cbm_daemon_coordinator_free(c);
    }
}

#[test]
fn holds_and_null_handles() {
    // SAFETY: each handle is null or belongs to this test until freed.
    unsafe {
        let none = std::ptr::null_mut();
        assert_eq!(cbm_daemon_coordinator_state(none), STOPPING);
        assert_eq!(cbm_daemon_active_clients(none), 0);
        assert!(!cbm_daemon_should_exit(none, 0));
        assert_eq!(cbm_daemon_client_connected(none, 0), 0);
        assert!(!cbm_daemon_client_disconnected(none, 1, 0));
        cbm_daemon_coordinator_set_permanent(none, true);
        cbm_daemon_coordinator_set_linger(none, true);
        cbm_daemon_coordinator_free(none);

        let c = cbm_daemon_coordinator_new(0);
        assert!(!c.is_null());
        assert_eq!(cbm_daemon_client_connected(c, 0), 1);
        assert!(!cbm_daemon_client_disconnected(c, 0, 0));
        cbm_daemon_coordinator_set_linger(c, true);
        assert!(cbm_daemon_client_disconnected(c, 1, 0));
        assert_eq!(cbm_daemon_coordinator_state(c), RUNNING);
        assert!(!cbm_daemon_should_exit(c, 0));
        assert_eq!(cbm_daemon_client_connected(c, 0), 2);
        cbm_daemon_coordinator_set_linger(c, false);
        assert_eq!(cbm_daemon_coordinator_state(c), RUNNING);
        cbm_daemon_coordinator_set_permanent(c, true);
        assert!(cbm_daemon_client_disconnected(c, 2, 0));
        cbm_daemon_coordinator_set_linger(c, false);
        assert_eq!(cbm_daemon_coordinator_state(c), RUNNING);
        cbm_daemon_coordinator_set_permanent(c, false);
        assert_eq!(cbm_daemon_coordinator_state(c), RUNNING);
        cbm_daemon_coordinator_set_linger(c, false);
        assert_eq!(cbm_daemon_coordinator_state(c), STOPPING);
        assert!(cbm_daemon_should_exit(c, 0));
        let busy = cbm_daemon_coordinator_new(1);
        assert!(!busy.is_null());
        assert_eq!(cbm_daemon_client_connected(busy, 0), 1);
        cbm_daemon_coordinator_free(busy);
        cbm_daemon_coordinator_free(c);
    }
}
