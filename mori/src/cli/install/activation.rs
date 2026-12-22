//! Reservation and mutation ordering shared by install and uninstall.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Diagnostic {
    Busy,
    Refused,
    Partial,
    MutationFailed,
}

pub(super) trait Operations {
    type Lease;

    fn reserve(&mut self) -> (i32, Option<Self::Lease>);
    fn release(&mut self, lease: Self::Lease);
    fn diagnostic(&mut self, failure: Diagnostic);
}

pub(super) fn guard<T: Operations>(
    ops: &mut T,
    mutate: impl FnOnce(&mut T) -> i32,
) -> i32 {
    let (status, lease) = ops.reserve();
    let lease = match (status, lease) {
        (1, Some(lease)) => lease,
        (_, lease) => {
            if let Some(lease) = lease {
                ops.release(lease);
            }
            ops.diagnostic(if status == 0 {
                Diagnostic::Busy
            } else {
                Diagnostic::Refused
            });
            return 1;
        }
    };
    let result = mutate(ops);
    ops.release(lease);
    match result {
        0 => {}
        2 => ops.diagnostic(Diagnostic::Partial),
        _ => ops.diagnostic(Diagnostic::MutationFailed),
    }
    result
}

#[cfg(test)]
#[path = "activation_test.rs"]
mod tests;

impl Diagnostic {
    pub(super) fn message(
        self,
        refusal_note: &str,
        validation_detail: &str,
    ) -> String {
        if matches!(self, Self::Busy | Self::Refused) && !refusal_note.is_empty()
        {
            return format!(
                concat!(
                    "error: activation was refused by a filesystem safety check before any ",
                    "change was made: {}\n",
                    "error: this is not a session problem. If the flagged directory is one you ",
                    "trust, remove the flagged permission grant (icacls <dir> /remove:g <sid>; ",
                    "an INHERITED grant needs icacls <dir> /inheritance:r /grant:r ",
                    "\"%USERNAME%\":(OI)(CI)F instead, because /remove:g cannot delete one) ",
                    "or use an owner-private directory for --dir/CBM_CACHE_DIR, then retry."
                ),
                refusal_note
            );
        }
        if self == Self::Refused && !validation_detail.is_empty() {
            return format!(
                concat!(
                    "error: activation could not reserve exclusive access; no activation ",
                    "was committed.\n",
                    "error: this is NOT a running-session problem — nothing needs to be ",
                    "closed. The check that refused was: {}"
                ),
                validation_detail
            );
        }
        match self {
            Self::Busy => concat!(
                "error: active CBM sessions and operations could not be stopped safely; ",
                "no activation was committed.\n",
                "error: something is still using CBM. If an editor or agent is running an ",
                "MCP server, close it and retry; 'mori daemon status' lists ",
                "the holders when a cbm binary is still installed."
            ),
            Self::Refused => concat!(
                "error: activation could not reserve exclusive access; no activation was ",
                "committed.\n",
                "error: this is NOT a running-session problem — the reservation itself ",
                "failed (coordination lock, leftover state, or permissions). Nothing needs ",
                "to be closed. Check the errors above, and report this with the output of ",
                "'ls -la \"${CBM_CACHE_DIR:-$HOME/.cache/codebase-memory-mcp}\"' if it ",
                "persists."
            ),
            Self::Partial => concat!(
                "error: activation stopped after one or more agent configuration or ",
                "cleanup operations failed; the published/current executable was kept, ",
                "and configuration changes that completed may remain. Please restart ",
                "your coding-agent sessions after resolving the errors above."
            ),
            Self::MutationFailed => concat!(
                "error: activation failed while CBM sessions were stopped; filesystem ",
                "changes that completed before the failure may remain. Review the errors ",
                "above and restart your coding-agent sessions before retrying."
            ),
        }.into()
    }
}

/// What the running daemon means for this command.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Scope {
    /// Any running daemon must stop before the binary changes.
    Active,
    NothingToReplace,
    /// The running daemon serves another `CBM_CACHE_DIR`. It stays up.
    Foreign,
}

pub(super) fn deadline_after(now: u64, timeout: u32) -> u64 {
    now.saturating_add(u64::from(timeout)).min(u64::MAX - 1)
}

pub(super) fn remaining_timeout(now: u64, deadline: u64) -> u32 {
    deadline
        .saturating_sub(now)
        .clamp(1, u64::from(u32::MAX - 1)) as u32
}

/// One line of the activation audit log. Field order is the record's key
/// order, and counts are written as signed integers like the C build.
#[derive(serde::Serialize)]
pub(super) struct LogRecord<'a> {
    pub event: &'static str,
    pub phase: &'a str,
    pub action: &'a str,
    pub requester_pid: i64,
    pub timestamp_unix_s: i64,
    pub source_version: &'a str,
    pub source_build: &'a str,
    pub daemon_active_clients: i64,
    pub daemon_active_connections: i64,
    pub restart_required: bool,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub target_version: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub target_build: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub detail: &'a str,
}

#[derive(Default)]
pub(super) struct DaemonResult {
    pub accepted: bool,
    pub active_clients: u64,
    pub active_connections: u64,
}

impl DaemonResult {
    pub fn merge(&mut self, result: &Self) {
        if result.accepted {
            self.accepted = true;
            self.active_clients =
                self.active_clients.saturating_add(result.active_clients);
            self.active_connections = self
                .active_connections
                .saturating_add(result.active_connections);
        }
    }
}

// The backend owns the native endpoint and the startup lock. The guard owns
// the order of stopping, locking, logging and changing files.
pub(super) trait Coordination {
    fn resolve_scope(&mut self) -> Scope;
    fn report_scope(&mut self, scope: &Scope);
    fn log(&mut self, phase: &str, detail: &str) -> bool;
    fn scope_detail(&self) -> String;
    fn stop_message(&mut self);
    /// While this lock is held no daemon can start. As the native lock: 1
    /// held, 0 another process kept it, negative on an error.
    fn acquire_startup(&mut self) -> i32;
    fn release_startup(&mut self);
    /// Under the startup lock: 0 no daemon, 1 a live one, negative unknown.
    fn probe_generation(&mut self) -> i32;
    fn request_shutdown(&mut self);
    /// Pauses before another look at the daemon. False past the deadline.
    fn retry(&mut self) -> bool;
    fn shutdown_requested(&self) -> bool;
    fn diagnostic(&mut self, diagnostic: Diagnostic);
    fn close(&mut self) -> bool;
}

pub(super) struct ProductionGuard<B> {
    pub backend: B,
    authorized: bool,
}

impl<B: Coordination> ProductionGuard<B> {
    /// Stops the daemon until none is left and the startup lock is held. A
    /// session may start another one between the stop and the lock, so ask
    /// again as long as one answers.
    fn stop_daemon(&mut self) -> i32 {
        loop {
            let locked = self.backend.acquire_startup();
            if locked != 1 {
                return locked;
            }
            let generation = self.backend.probe_generation();
            if generation == 0 {
                return 1;
            }
            self.backend.release_startup();
            if generation != 1 {
                return -1;
            }
            self.backend.request_shutdown();
            if !self.backend.retry() {
                return 0;
            }
        }
    }
}

impl<B: Coordination> Operations for ProductionGuard<B> {
    /// Whether the startup lock is held.
    type Lease = bool;

    fn reserve(&mut self) -> (i32, Option<bool>) {
        let scope = self.backend.resolve_scope();
        self.backend.report_scope(&scope);
        if scope != Scope::Active {
            let detail = self.backend.scope_detail();
            if !self.backend.log("quiesce_skipped", &detail) {
                return (-1, None);
            }
            self.authorized = true;
            return (1, Some(false));
        }
        self.backend.stop_message();
        let stopped = self.stop_daemon();
        if stopped != 1 {
            return (stopped, None);
        }
        // Log records keep the wording of earlier versions.
        let detail = if self.backend.shutdown_requested() {
            "cohort drained"
        } else {
            "no active cohort"
        };
        if !self.backend.log("daemon_stopped", detail) {
            return (-1, Some(true));
        }
        self.authorized = true;
        (1, Some(true))
    }

    fn release(&mut self, locked: bool) {
        if locked {
            self.backend.release_startup();
        }
    }

    fn diagnostic(&mut self, diagnostic: Diagnostic) {
        self.backend.diagnostic(diagnostic);
    }
}

pub(super) fn guard_scoped<B: Coordination>(
    backend: B,
    mutate: impl FnOnce() -> i32,
) -> i32 {
    let mut production = ProductionGuard {
        backend,
        authorized: false,
    };
    if !production.backend.log("requested", "") {
        production.backend.close();
        eprintln!(
            "error: activation request could not be recorded safely; no activation was committed."
        );
        return 1;
    }
    let status = guard(&mut production, |_| mutate());
    if status == 0 {
        if !production.backend.log("completed", "activation mutation completed; configuration APIs do not provide an aggregate rollback status") {
            eprintln!("warning: activation completed, but its final log record could not be written.");
        }
    } else {
        let detail = if !production.authorized {
            "daemon drain or coordination failed"
        } else if status == 2 {
            "published/current binary retained; agent configuration refresh or cleanup incomplete"
        } else {
            "activation mutation failed; filesystem writes may have completed"
        };
        production.backend.log("failed", detail);
    }
    if !production.backend.close() {
        eprintln!(
            "error: activation coordination cleanup failed; restart your coding-agent sessions before retrying."
        );
        return 1;
    }
    status
}

#[cfg(feature = "native-engine-abi")]
#[path = "activation_native.rs"]
pub(super) mod native;

// The guard the commands run under. A test build compiles only the fake, so
// no test can stop the daemon of the account that runs it.
#[cfg(test)]
#[path = "activation_fake.rs"]
pub(super) mod fake;
#[cfg(all(feature = "native-engine-abi", test))]
pub(super) use fake::activate;
#[cfg(all(feature = "native-engine-abi", not(test)))]
pub(super) use native::activate;
