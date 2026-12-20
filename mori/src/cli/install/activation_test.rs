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
fn cli_activation_refuses_unsafe_cohort_reservation() {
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
fn only_confirmed_cache_can_quiesce() {
    assert_eq!(scope(false, 0, "", "ours"), Scope::NothingToReplace);
    assert_eq!(scope(true, 0, "", "ours"), Scope::Active);
    assert_eq!(scope(true, 1, "ours", "ours"), Scope::Active);
    assert_eq!(scope(true, 1, "other", "ours"), Scope::Foreign);
    assert!(matches!(scope(true, 1, "", "ours"), Scope::Unconfirmed(_)));
    assert!(matches!(
        scope(true, 2, "ours", "ours"),
        Scope::Unconfirmed(_)
    ));
    assert_eq!(scope(true, 4, "", "ours"), Scope::Error);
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

struct Coordinated {
    scope: Scope,
    generation: i32,
    events: Vec<&'static str>,
}

impl Coordination for Coordinated {
    type Lease = ();
    fn resolve_scope(&mut self) -> Scope {
        std::mem::replace(&mut self.scope, Scope::Error)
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
    fn eager_shutdown(&mut self) {
        self.events.push("shutdown");
    }
    fn reserve_cohort(&mut self) -> (i32, Option<()>) {
        self.events.push("cohort");
        (0, Some(()))
    }
    fn release_cohort(&mut self, _: ()) {
        self.events.push("release_cohort");
    }
    fn acquire_startup(&mut self) -> bool {
        self.events.push("startup");
        true
    }
    fn release_startup(&mut self) {
        self.events.push("release_startup");
    }
    fn probe_generation(&mut self) -> i32 {
        self.events.push("probe");
        self.generation
    }
    fn shutdown_requested(&self) -> bool {
        true
    }
    fn diagnostic(&mut self, _: Diagnostic) {
        self.events.push("diagnostic");
    }
    fn close(&mut self) -> bool {
        true
    }
}

#[test]
fn cli_activation_quiesces_active_cohort_before_mutation() {
    let mut ops = ProductionGuard {
        backend: Coordinated {
            scope: Scope::Active,
            generation: 0,
            events: vec![],
        },
        authorized: false,
    };
    assert_eq!(
        guard(&mut ops, |ops| {
            ops.backend.events.push("mutation");
            0
        }),
        0
    );
    assert_eq!(
        ops.backend.events,
        [
            "shutdown",
            "cohort",
            "startup",
            "probe",
            "daemon_stopped",
            "mutation",
            "release_startup",
            "release_cohort"
        ]
    );
}

#[test]
fn cli_activation_refuses_when_cohort_does_not_drain() {
    let mut ops = ProductionGuard {
        backend: Coordinated {
            scope: Scope::Active,
            generation: 1,
            events: vec![],
        },
        authorized: false,
    };
    assert_eq!(guard(&mut ops, |_| panic!("mutation after refusal")), 1);
    assert_eq!(
        ops.backend.events,
        [
            "shutdown",
            "cohort",
            "startup",
            "probe",
            "release_startup",
            "release_cohort",
            "diagnostic"
        ]
    );
}

#[test]
fn foreign_cache_holds_no_claims() {
    let mut ops = ProductionGuard {
        backend: Coordinated {
            scope: Scope::Foreign,
            generation: 0,
            events: vec![],
        },
        authorized: false,
    };
    assert_eq!(
        guard(&mut ops, |ops| {
            ops.backend.events.push("mutation");
            0
        }),
        0
    );
    assert_eq!(ops.backend.events, ["quiesce_skipped", "mutation"]);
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
