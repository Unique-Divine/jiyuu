//! The activation guard every test build gets instead of the native one.
//!
//! The native guard stops the daemon of the account that runs it. A test
//! build has no path to it: `activate` here is the only one compiled, and it
//! panics unless the test installed a fake daemon first.

use super::{Coordination, Diagnostic, Scope, guard_scoped};
use std::cell::RefCell;
use std::ffi::{CStr, c_int};

/// A scripted daemon and the record of what the guard did with it.
#[derive(Default)]
pub(in crate::install) struct Fake {
    /// Whether the daemon outlives every shutdown request.
    pub stuck: bool,
    running: bool,
    pub actions: Vec<c_int>,
    pub events: Vec<&'static str>,
    pub diagnostics: Vec<Diagnostic>,
}

thread_local! {
    static FAKE: RefCell<Option<Fake>> = const { RefCell::new(None) };
}

/// Gives the guard on this thread a running daemon.
pub(in crate::install) fn install(stuck: bool) {
    FAKE.set(Some(Fake {
        stuck,
        running: true,
        ..Fake::default()
    }));
}

/// Removes the fake and returns what the guard did.
pub(in crate::install) fn take() -> Fake {
    FAKE.take().expect("no fake activation guard is installed")
}

fn fake<T>(edit: impl FnOnce(&mut Fake) -> T) -> T {
    FAKE.with_borrow_mut(|fake| {
        edit(
            fake.as_mut().expect(
                "a test reached the activation guard without a fake daemon",
            ),
        )
    })
}

struct Daemon;

impl Coordination for Daemon {
    fn resolve_scope(&mut self) -> Scope {
        Scope::Active
    }
    fn report_scope(&mut self, _: &Scope) {}
    fn log(&mut self, phase: &str, _: &str) -> bool {
        // Only the phases the guard writes are recorded, by their names.
        let phase = [
            "requested",
            "quiesce_skipped",
            "daemon_stopped",
            "completed",
            "failed",
        ]
        .into_iter()
        .find(|known| *known == phase)
        .unwrap_or("log");
        fake(|fake| fake.events.push(phase));
        true
    }
    fn scope_detail(&self) -> String {
        String::new()
    }
    fn stop_message(&mut self) {}
    fn acquire_startup(&mut self) -> i32 {
        fake(|fake| fake.events.push("lock"));
        1
    }
    fn release_startup(&mut self) {
        fake(|fake| fake.events.push("unlock"));
    }
    fn probe_generation(&mut self) -> i32 {
        fake(|fake| fake.running.into())
    }
    fn request_shutdown(&mut self) {
        fake(|fake| {
            fake.events.push("shutdown");
            fake.running = fake.stuck;
        });
    }
    fn retry(&mut self) -> bool {
        fake(|fake| !fake.stuck)
    }
    fn shutdown_requested(&self) -> bool {
        true
    }
    fn diagnostic(&mut self, diagnostic: Diagnostic) {
        fake(|fake| fake.diagnostics.push(diagnostic));
    }
    fn close(&mut self) -> bool {
        true
    }
}

/// The signature of the native `activate`; only the action is recorded.
pub(in crate::install) fn activate(
    action: c_int,
    _version: &CStr,
    _target: (&str, &str),
    _required: bool,
    _runtime_parent: Option<&CStr>,
    mutate: impl FnOnce() -> i32,
) -> i32 {
    fake(|fake| fake.actions.push(action));
    guard_scoped(Daemon, || {
        fake(|fake| fake.events.push("mutation"));
        mutate()
    })
}
