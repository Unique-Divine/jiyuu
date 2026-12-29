use super::*;

#[derive(Default)]
struct Fake {
    reserve_status: i32,
    lease: bool,
    held: bool,
    released: usize,
    last_diagnostic: Option<Diagnostic>,
}

impl Operations for Fake {
    type Lease = ();

    fn reserve(&mut self) -> (i32, Option<Self::Lease>) {
        self.held = self.lease;
        (self.reserve_status, self.lease.then_some(()))
    }

    fn release(&mut self, _: Self::Lease) {
        assert!(self.held);
        self.held = false;
        self.released += 1;
    }

    fn diagnostic(&mut self, failure: Diagnostic) {
        assert!(!self.held);
        self.last_diagnostic = Some(failure);
    }
}

#[test]
fn cli_activation_refuses_an_unsafe_reservation() {
    let mut fake = Fake {
        reserve_status: -1,
        ..Fake::default()
    };
    assert_eq!(guard(&mut fake, |_| panic!("mutation after refusal")), 1);
    assert_eq!(fake.released, 0);
    assert_eq!(fake.last_diagnostic, Some(Diagnostic::Refused));
}

#[test]
fn cli_activation_distinguishes_busy_from_reservation_failure_issue1537() {
    let mut fake = Fake::default();
    assert_eq!(guard(&mut fake, |_| panic!("mutation after busy")), 1);
    assert_eq!(fake.last_diagnostic, Some(Diagnostic::Busy));
    fake.reserve_status = -1;
    fake.lease = true;
    assert_eq!(guard(&mut fake, |_| panic!("mutation after refusal")), 1);
    assert_eq!(fake.last_diagnostic, Some(Diagnostic::Refused));
    assert_eq!(fake.released, 1);
}

#[test]
fn cli_activation_releases_maintenance_lease_after_success() {
    let mut fake = Fake {
        reserve_status: 1,
        lease: true,
        ..Fake::default()
    };
    assert_eq!(
        guard(&mut fake, |ops| {
            assert!(ops.held);
            0
        }),
        0
    );
    assert_eq!(fake.released, 1);
    assert!(!fake.held);
    assert_eq!(fake.last_diagnostic, None);
}

#[test]
fn cli_activation_releases_maintenance_lease_when_mutation_fails() {
    let mut fake = Fake {
        reserve_status: 1,
        lease: true,
        ..Fake::default()
    };
    for (result, diagnostic) in
        [(7, Diagnostic::MutationFailed), (2, Diagnostic::Partial)]
    {
        assert_eq!(
            guard(&mut fake, |ops| {
                assert!(ops.held);
                result
            }),
            result
        );
        assert!(!fake.held);
        assert_eq!(fake.last_diagnostic, Some(diagnostic));
    }
    assert_eq!(fake.released, 2);
}

#[test]
fn cli_activation_refusal_note_reaches_diagnostic_issue1416() {
    for kind in [Diagnostic::Busy, Diagnostic::Refused] {
        let message = kind.message("unsafe ACL", "lock failed");
        assert!(message.contains("filesystem safety check"));
        assert!(message.contains("unsafe ACL"));
        assert!(!message.contains("lock failed"));
    }
}

#[test]
fn cli_activation_refusal_shows_the_detail_it_points_at_issue1537() {
    assert!(
        Diagnostic::Refused
            .message("", "unsafe log directory")
            .contains("unsafe log directory")
    );
    assert!(
        !Diagnostic::Busy
            .message("", "unsafe log directory")
            .contains("unsafe log directory")
    );
}

#[test]
fn bounded_deadlines_and_shutdown_counts() {
    assert_eq!(deadline_after(u64::MAX - 1, 2000), u64::MAX - 1);
    assert_eq!(remaining_timeout(10, 9), 1);
    assert_eq!(remaining_timeout(0, u64::MAX), u32::MAX - 1);
    let mut state = DaemonResult::default();
    state.merge(&DaemonResult {
        accepted: false,
        active_clients: 7,
        active_connections: 8,
    });
    assert_eq!(state.active_clients, 0);
    state.merge(&DaemonResult {
        accepted: true,
        active_clients: u64::MAX,
        active_connections: 8,
    });
    state.merge(&DaemonResult {
        accepted: true,
        active_clients: 7,
        active_connections: 8,
    });
    assert_eq!(state.active_clients, u64::MAX);
    assert_eq!(state.active_connections, 16);
    assert!(state.accepted);
}

/// A daemon that answers each probe in turn, then is gone.
struct Coordinated {
    scope: Scope,
    startup: i32,
    generations: Vec<i32>,
    retries: usize,
    events: Vec<&'static str>,
}

impl Coordination for Coordinated {
    fn resolve_scope(&mut self) -> Scope {
        std::mem::replace(&mut self.scope, Scope::NothingToReplace)
    }
    fn report_scope(&mut self, _: &Scope) {}
    fn log(&mut self, phase: &str, _: &str) -> bool {
        self.events.push(match phase {
            "daemon_stopped" => "daemon_stopped",
            "quiesce_skipped" => "quiesce_skipped",
            _ => "log",
        });
        true
    }
    fn scope_detail(&self) -> String {
        String::new()
    }
    fn stop_message(&mut self) {}
    fn acquire_startup(&mut self) -> i32 {
        self.events.push("lock");
        self.startup
    }
    fn release_startup(&mut self) {
        self.events.push("unlock");
    }
    fn probe_generation(&mut self) -> i32 {
        self.events.push("probe");
        if self.generations.is_empty() {
            0
        } else {
            self.generations.remove(0)
        }
    }
    fn request_shutdown(&mut self) {
        self.events.push("shutdown");
    }
    fn retry(&mut self) -> bool {
        self.retries -= 1;
        self.retries > 0
    }
    fn shutdown_requested(&self) -> bool {
        true
    }
    fn diagnostic(&mut self, diagnostic: Diagnostic) {
        self.events.push(match diagnostic {
            Diagnostic::Busy => "busy",
            Diagnostic::Refused => "refused",
            _ => "diagnostic",
        });
    }
    fn close(&mut self) -> bool {
        true
    }
}

/// Runs the guard and returns its status and everything it did in order.
fn run(
    scope: Scope,
    startup: i32,
    generations: &[i32],
) -> (i32, Vec<&'static str>) {
    let mut ops = ProductionGuard {
        backend: Coordinated {
            scope,
            startup,
            generations: generations.to_vec(),
            retries: 3,
            events: vec![],
        },
        authorized: false,
    };
    let status = guard(&mut ops, |ops| {
        ops.backend.events.push("mutation");
        0
    });
    (status, ops.backend.events)
}

#[test]
fn cli_activation_holds_the_startup_lock_while_it_changes_files() {
    let (status, events) = run(Scope::Active, 1, &[]);
    assert_eq!(status, 0);
    assert_eq!(
        events,
        ["lock", "probe", "daemon_stopped", "mutation", "unlock"]
    );
}

#[test]
fn cli_activation_stops_a_daemon_that_a_session_started_again() {
    let (status, events) = run(Scope::Active, 1, &[1, 1]);
    assert_eq!(status, 0);
    let stop = ["lock", "probe", "unlock", "shutdown"];
    let change = ["lock", "probe", "daemon_stopped", "mutation", "unlock"];
    assert_eq!(events, [&stop[..], &stop, &change].concat());
}

#[test]
fn cli_activation_changes_nothing_under_a_daemon_it_cannot_stop() {
    let (status, events) = run(Scope::Active, 1, &[1; 9]);
    assert_eq!(status, 1);
    assert_eq!(events.last(), Some(&"busy"));
    assert_eq!(
        events.iter().filter(|event| **event == "shutdown").count(),
        3
    );
    assert!(!events.contains(&"mutation"));

    let (status, events) = run(Scope::Active, 1, &[-1]);
    assert_eq!(status, 1);
    assert_eq!(events, ["lock", "probe", "unlock", "refused"]);
    assert_eq!(run(Scope::Active, 0, &[]), (1, vec!["lock", "busy"]));
    assert_eq!(run(Scope::Active, -1, &[]), (1, vec!["lock", "refused"]));
}

#[test]
fn foreign_cache_holds_no_claims() {
    for scope in [Scope::Foreign, Scope::NothingToReplace] {
        let (status, events) = run(scope, 1, &[1]);
        assert_eq!(status, 0);
        assert_eq!(events, ["quiesce_skipped", "mutation"]);
    }
}

#[test]
fn log_record_keeps_the_reference_key_order() {
    let record = LogRecord {
        event: "cbm.activation",
        phase: "requested",
        action: "uninstall",
        requester_pid: 7,
        timestamp_unix_s: 9,
        source_version: "1.2.3",
        source_build: "abc",
        daemon_active_clients: u64::MAX as i64,
        daemon_active_connections: 2,
        restart_required: true,
        target_version: "",
        target_build: "",
        detail: "why",
    };
    assert_eq!(
        serde_json::to_string(&record).unwrap(),
        concat!(
            r#"{"event":"cbm.activation","phase":"requested","#,
            r#""action":"uninstall","requester_pid":7,"timestamp_unix_s":9,"#,
            r#""source_version":"1.2.3","source_build":"abc","#,
            r#""daemon_active_clients":-1,"daemon_active_connections":2,"#,
            r#""restart_required":true,"detail":"why"}"#
        )
    );
}
