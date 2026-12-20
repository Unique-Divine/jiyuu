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

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Scope {
    Active,
    NothingToReplace,
    Unconfirmed(&'static str),
    Foreign,
    Error,
}

pub(super) fn scope(
    required: bool,
    status: i32,
    active_cache: &str,
    target: &str,
) -> Scope {
    if !required {
        return Scope::NothingToReplace;
    }
    match status {
        0 => Scope::Active,
        2 => Scope::Unconfirmed(
            "the session group was busy, so its cache identity could not be read",
        ),
        1 if active_cache.is_empty() => {
            Scope::Unconfirmed("its cache identity could not be read")
        }
        1 if active_cache == target => Scope::Active,
        1 => Scope::Foreign,
        _ => Scope::Error,
    }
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

// The backend owns the native endpoint and claims. The guard owns the order
// in which those claims are acquired, audited and released.
pub(super) trait Coordination {
    type Lease;

    fn resolve_scope(&mut self) -> Scope;
    fn report_scope(&mut self, scope: &Scope);
    fn log(&mut self, phase: &str, detail: &str) -> bool;
    fn scope_detail(&self) -> String;
    fn stop_message(&mut self);
    fn eager_shutdown(&mut self);
    fn reserve_cohort(&mut self) -> (i32, Option<Self::Lease>);
    fn release_cohort(&mut self, lease: Self::Lease);
    fn acquire_startup(&mut self) -> bool;
    fn release_startup(&mut self);
    fn probe_generation(&mut self) -> i32;
    fn shutdown_requested(&self) -> bool;
    fn diagnostic(&mut self, diagnostic: Diagnostic);
    fn close(&mut self) -> bool;
}

pub(super) struct ProductionGuard<B> {
    pub backend: B,
    authorized: bool,
}

impl<B: Coordination> Operations for ProductionGuard<B> {
    type Lease = Option<B::Lease>;

    fn reserve(&mut self) -> (i32, Option<Self::Lease>) {
        let scope = self.backend.resolve_scope();
        self.backend.report_scope(&scope);
        match scope {
            Scope::Error => return (-1, None),
            Scope::Active => {}
            _ => {
                let detail = self.backend.scope_detail();
                if !self.backend.log("quiesce_skipped", &detail) {
                    return (-1, None);
                }
                self.authorized = true;
                return (1, Some(None));
            }
        }
        self.backend.stop_message();
        self.backend.eager_shutdown();
        let (status, lease) = self.backend.reserve_cohort();
        let lease = match (status, lease) {
            (0, Some(lease)) => lease,
            (_, lease) => {
                if let Some(lease) = lease {
                    self.backend.release_cohort(lease);
                }
                return (if status == 2 { 0 } else { -1 }, None);
            }
        };
        if !self.backend.acquire_startup() {
            self.backend.release_cohort(lease);
            return (-1, None);
        }
        let generation = self.backend.probe_generation();
        if generation != 0 {
            self.backend.release_startup();
            self.backend.release_cohort(lease);
            return (if generation == 1 { 0 } else { -1 }, None);
        }
        let detail = if self.backend.shutdown_requested() {
            "cohort drained"
        } else {
            "no active cohort"
        };
        if !self.backend.log("daemon_stopped", detail) {
            self.backend.release_startup();
            self.backend.release_cohort(lease);
            return (-1, None);
        }
        self.authorized = true;
        (1, Some(Some(lease)))
    }

    fn release(&mut self, lease: Self::Lease) {
        if let Some(lease) = lease {
            self.backend.release_startup();
            self.backend.release_cohort(lease);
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
            "cohort drain or coordination failed"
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
