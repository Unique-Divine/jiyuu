use super::endpoint_test::endpoint;
use super::*;
use crate::{
    daemon_test::TempDir, ipc::native::cbm_daemon_ipc_listen as listen,
};

fn startup(ep: &Endpoint) -> StartupLock {
    StartupLock::try_acquire(ep).unwrap().unwrap()
}

#[test]
fn one_winner() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"5555666677778888");
    let first = startup(&ep);
    std::thread::scope(|scope| {
        scope
            .spawn(|| assert!(StartupLock::try_acquire(&ep).unwrap().is_none()));
    });
    drop(first);
    drop(startup(&ep));
}

#[test]
fn matching_claim() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"5c5c6d6d7e7e8f8f");
    let wrong = endpoint(&dir, c"5c5c6d6d7e7e8f90");
    let probe = cbm_daemon_ipc_generation_probe_under_startup_lock;
    assert_eq!(probe(Some(&ep), None), -1);
    let mut lock = startup(&ep);
    assert_eq!(cbm_daemon_ipc_legacy_generation_probe(Some(&ep)), 1);
    assert_eq!(probe(Some(&ep), Some(&lock)), 0);
    assert_eq!(probe(Some(&wrong), Some(&lock)), -1);
    assert!(lock.prepare_handoff());
    assert_eq!(probe(Some(&ep), Some(&lock)), -1);
    drop(lock);
    assert_eq!(cbm_daemon_ipc_legacy_generation_probe(Some(&ep)), 0);
    let listener = listen(Some(&ep)).unwrap();
    assert_eq!(probe(Some(&ep), Some(&startup(&ep))), 1);
    listener.close();
}

fn begin(ep: &Endpoint, expected: i32) -> Handle<LocalTransition<'_>> {
    let mut transition = LocalTransition::try_acquire(ep).unwrap().unwrap();
    assert_eq!(transition.seal(), Ok(Some(())));
    assert_eq!(
        cbm_daemon_ipc_lifetime_reservation_probe(Some(ep)),
        expected
    );
    assert!(transition.begin_work());
    Some(Box::new(transition))
}

fn finish(mut transition: Handle<LocalTransition<'_>>) {
    assert!(release(Some(&mut transition), LocalTransition::is_own));
    assert!(transition.is_none());
}

#[test]
fn active_lifetime() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"5d5d6e6e7f7f8080");
    let mut lock = startup(&ep);
    assert!(lock.prepare_handoff());
    let mut participant =
        Some(Box::new(ParticipantGuard::try_join(&ep).unwrap().unwrap()));
    let lifetime = LifetimeReservation::try_acquire(&ep).unwrap().unwrap();
    drop(lock);
    let local = begin(&ep, 1);
    drop(startup(&ep));
    finish(local);
    assert_eq!(cbm_daemon_ipc_lifetime_reservation_probe(Some(&ep)), 1);
    drop(lifetime);
    assert!(cbm_daemon_ipc_participant_guard_release(Some(
        &mut participant
    )));
    assert!(participant.is_none());
    drop(startup(&ep));
}

#[test]
fn overlapping_participants() {
    let dir = TempDir::new();
    let ep = endpoint(&dir, c"5e5e6f6f70708181");
    let legacy = || cbm_daemon_ipc_legacy_generation_probe(Some(&ep));
    let first = begin(&ep, 0);
    let second = begin(&ep, 0);
    drop(startup(&ep));
    assert_eq!(legacy(), 1);
    finish(first);
    assert_eq!(legacy(), 1);
    finish(second);
    assert_eq!(legacy(), 0);
}
