use super::*;

/// A server must refuse to be freed while a run is scheduled, and accept it
/// once the failed thread start has cancelled that run.
#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_host_http_thread_create_failure_lifecycle_for_test()
-> bool {
    // SAFETY: This test owns the server. A refused free leaves it live.
    unsafe {
        let server = cbm_http_server_new(0);
        if server.is_null() {
            return false;
        }
        let mut refused = false;
        let started = start_http_thread(server, |server| {
            refused = !cbm_http_server_free(server);
            Err(-1)
        });
        started.is_err() && refused && cbm_http_server_free(server)
    }
}
