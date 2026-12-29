//! Client admission and the daemon's terminal shutdown transition.

use std::sync::{Mutex, MutexGuard, PoisonError};

const RUNNING: i32 = 1;
const STOPPING: i32 = 2;

#[derive(Default)]
struct State {
    clients: Vec<u64>,
    /// A `daemon start` generation. Only the stop paths end it.
    permanent: bool,
    /// A bounded hold set by the runtime while another client is connecting.
    linger: bool,
    last_id: u64,
    stopping: bool,
}

impl State {
    /// Issues the next id, or `None` once stopping or out of ids.
    fn connect(&mut self) -> Option<u64> {
        if self.stopping {
            return None;
        }
        self.last_id = self.last_id.checked_add(1)?;
        self.clients.push(self.last_id);
        Some(self.last_id)
    }

    fn disconnect(&mut self, id: u64) -> bool {
        let Some(index) = self.clients.iter().position(|&held| held == id)
        else {
            return false;
        };
        self.clients.swap_remove(index);
        self.retire_if_idle();
        true
    }

    fn set_linger(&mut self, linger: bool) {
        self.linger = linger;
        self.retire_if_idle();
    }

    fn retire_if_idle(&mut self) {
        if self.clients.is_empty() && !self.permanent && !self.linger {
            self.stopping = true;
        }
    }
}

#[derive(Default)]
struct Coordinator(Mutex<State>);

impl Coordinator {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

// Each function borrows a handle from `cbm_daemon_coordinator_new` that C
// keeps alive for the call, or NULL.

#[unsafe(no_mangle)]
extern "C" fn cbm_daemon_coordinator_new(
    _lease_timeout_ms: u64,
) -> *mut Coordinator {
    Box::into_raw(Box::default())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_coordinator_free(coordinator: *mut Coordinator) {
    if !coordinator.is_null() {
        // SAFETY: C returns the handle once, after its last call with it.
        drop(unsafe { Box::from_raw(coordinator) });
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_coordinator_set_permanent(
    coordinator: *const Coordinator,
    permanent: bool,
) {
    // SAFETY: see the note above these functions.
    if let Some(coordinator) = unsafe { coordinator.as_ref() } {
        coordinator.state().permanent = permanent;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_coordinator_set_linger(
    coordinator: *const Coordinator,
    linger: bool,
) {
    // SAFETY: see the note above these functions.
    if let Some(coordinator) = unsafe { coordinator.as_ref() } {
        coordinator.state().set_linger(linger);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_coordinator_state(
    coordinator: *const Coordinator,
) -> i32 {
    // SAFETY: see the note above these functions.
    match unsafe { coordinator.as_ref() } {
        Some(coordinator) if !coordinator.state().stopping => RUNNING,
        _ => STOPPING,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_client_connected(
    coordinator: *const Coordinator,
    _now_ms: u64,
) -> u64 {
    // SAFETY: see the note above these functions.
    unsafe { coordinator.as_ref() }
        .and_then(|coordinator| coordinator.state().connect())
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_client_disconnected(
    coordinator: *const Coordinator,
    client_id: u64,
    _now_ms: u64,
) -> bool {
    // SAFETY: see the note above these functions.
    unsafe { coordinator.as_ref() }
        .is_some_and(|coordinator| coordinator.state().disconnect(client_id))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_active_clients(
    coordinator: *const Coordinator,
) -> usize {
    // SAFETY: see the note above these functions.
    unsafe { coordinator.as_ref() }
        .map_or(0, |coordinator| coordinator.state().clients.len())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_should_exit(
    coordinator: *const Coordinator,
    _now_ms: u64,
) -> bool {
    // SAFETY: see the note above these functions.
    unsafe { coordinator.as_ref() }.is_some_and(|coordinator| {
        let state = coordinator.state();
        state.stopping && state.clients.is_empty()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_never_repeat_and_run_out_instead_of_wrapping() {
        let mut state = State {
            last_id: u64::MAX - 1,
            ..State::default()
        };
        assert_eq!(state.connect(), Some(u64::MAX));
        assert_eq!(state.connect(), None);
        assert_eq!(state.clients, [u64::MAX]);
        assert!(!state.disconnect(0));
        assert!(state.disconnect(u64::MAX));
        assert!(state.stopping);
    }

    #[test]
    fn a_hold_keeps_an_idle_daemon_open_until_it_is_cleared() {
        let mut state = State::default();
        let id = state.connect().unwrap();
        state.set_linger(true);
        assert!(state.disconnect(id));
        assert!(!state.stopping);
        assert_eq!(state.connect(), Some(2));
        state.set_linger(false);
        assert!(!state.stopping);
        assert!(state.disconnect(2));
        assert!(state.stopping);
        assert_eq!(state.connect(), None);
    }
}

#[cfg(test)]
#[path = "coordinator_test.rs"]
mod coordinator_test;
