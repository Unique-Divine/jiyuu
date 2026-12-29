use super::*;

type TestState = State<(), (), ()>;

fn state() -> TestState {
    State::new(4, 100)
}

fn add_session(state: &mut TestState) -> SessionId {
    let id = state.next_id();
    let mut session = Session::new(id, ());
    session.context = Some(Context {
        profile: PROFILE_ALL,
        event: None,
        dialect: None,
    });
    state.sessions.insert(0, session);
    id
}

fn add_job(state: &mut TestState, project: &CStr) -> JobId {
    state.add_job(Arc::new(JobSpec {
        project: project.into(),
        root: c"/r".into(),
        args: c"{}".into(),
    }))
}

fn add_watch(
    state: &mut TestState,
    project: &CStr,
    members: &[SessionId],
) -> WatchId {
    let id = state.next_id();
    state.watches.insert(
        0,
        Watch {
            id,
            project: project.into(),
            root: c"/r".into(),
            options: WatchOptions::default(),
            named: false,
            subscribers: members.len(),
        },
    );
    for &member in members {
        state.session(member).unwrap().watches.push(id);
    }
    id
}

fn subscribers(state: &mut TestState, job: JobId) -> usize {
    state.job(job).unwrap().subscribers
}

#[test]
fn last_subscriber_cancels_only_an_unfinished_job() {
    let mut state = state();
    let job = add_job(&mut state, c"p");
    state.job(job).unwrap().subscribers = 2;
    state.unsubscribe(job);
    assert!(!state.job(job).unwrap().cancel_requested);
    state.unsubscribe(job);
    assert!(state.job(job).unwrap().cancel_requested);
    state.unsubscribe(job);
    assert_eq!(subscribers(&mut state, job), 0);

    let done = add_job(&mut state, c"q");
    state.job(done).unwrap().terminal = true;
    state.unsubscribe(done);
    assert!(!state.job(done).unwrap().cancel_requested);
}

#[test]
fn a_job_is_reaped_after_its_last_holder() {
    let mut state = state();
    let job = add_job(&mut state, c"p");
    let ready = |state: &mut TestState| {
        let taken = state.take_finished_job();
        let ready = taken.is_some();
        if let Some(job) = taken {
            state.jobs.push(job);
        }
        ready
    };
    assert!(!ready(&mut state));
    let held = state.job(job).unwrap();
    held.terminal = true;
    held.thread_done = true;
    held.repair_pending = true;
    held.watcher_waiters = 1;
    assert!(!ready(&mut state));
    state.unsubscribe(job);
    assert!(!ready(&mut state));
    state.job(job).unwrap().watcher_waiters = 0;
    assert!(state.quiescent());
    assert!(!ready(&mut state));
    state.job(job).unwrap().repair_pending = false;
    assert!(ready(&mut state));
}

#[test]
fn the_wildcard_project_conflicts_with_every_project() {
    let mut state = state();
    add_job(&mut state, c"p");
    assert!(state.job_reserves(c"p"));
    assert!(state.job_reserves(c"*"));
    assert!(!state.job_reserves(c"q"));
    let all = state.add_mutation(c"*");
    assert!(state.mutation_conflicts(c"q"));
    state.remove_mutation(all);
    assert!(!state.mutation_conflicts(c"q"));
}

#[test]
fn workers_split_what_the_graph_cache_leaves() {
    let mut state = state();
    assert_eq!(state.memory_slice(0), (100, 1));
    add_job(&mut state, c"p");
    add_job(&mut state, c"q");
    assert_eq!(state.memory_slice(40), (30, 2));
    assert_eq!(state.memory_slice(1000), (1, 2));
    state.memory_budget = 0;
    assert_eq!(state.memory_slice(0), (0, 2));
}

#[test]
fn a_watcher_job_belongs_to_the_live_sessions_of_its_watch() {
    let mut state = state();
    let (first, second, outsider) = (
        add_session(&mut state),
        add_session(&mut state),
        add_session(&mut state),
    );
    let gone = add_session(&mut state);
    state.session(gone).unwrap().cancelled = true;
    let watch = add_watch(&mut state, c"p", &[first, second, gone]);
    let job = add_job(&mut state, c"p");
    assert_eq!(state.join_watch_owners(watch, job), 2);
    assert_eq!(state.join_watch_owners(watch, job), 2);
    assert_eq!(subscribers(&mut state, job), 3);

    // Only a job the watcher waits for takes late owners.
    state.join_running_watch_job(outsider, c"p", c"/r");
    assert_eq!(subscribers(&mut state, job), 3);
    state.job(job).unwrap().watcher_waiters = 1;
    state.join_running_watch_job(outsider, c"p", c"/other");
    assert_eq!(subscribers(&mut state, job), 3);
    state.join_running_watch_job(outsider, c"p", c"/r");
    state.join_running_watch_job(outsider, c"p", c"/r");
    assert_eq!(subscribers(&mut state, job), 4);

    state.leave_watch_jobs(outsider, Some((c"other", c"/r")));
    assert_eq!(subscribers(&mut state, job), 4);
    state.leave_watch_jobs(outsider, None);
    assert_eq!(subscribers(&mut state, job), 3);
    state.unsubscribe(job);
    assert!(!state.job(job).unwrap().cancel_requested);
    state.take_watch(watch).unwrap();
    assert!(state.job(job).unwrap().cancel_requested);
    assert!(state.watch_jobs.is_empty());
    assert!(state.session(first).unwrap().watches.is_empty());
}

#[test]
fn ending_a_watcher_job_releases_every_owner() {
    let mut state = state();
    let sessions = [add_session(&mut state), add_session(&mut state)];
    let watch = add_watch(&mut state, c"p", &sessions);
    let (job, other) = (add_job(&mut state, c"p"), add_job(&mut state, c"q"));
    state.join_watch_owners(watch, job);
    state.watch_jobs.push((sessions[0], other));
    state.end_watch_job(job);
    assert_eq!(subscribers(&mut state, job), 1);
    assert_eq!(state.watch_jobs, [(sessions[0], other)]);
}

#[test]
fn an_async_watch_wish_survives_a_cancelled_join() {
    let mut state = state();
    let session = add_session(&mut state);
    let job = add_job(&mut state, c"p");
    state.want_watch(job, session, false);
    state.drop_watch_wish(session, Some(job));
    assert!(state.job(job).unwrap().watch_owners.is_empty());
    state.want_watch(job, session, true);
    state.want_watch(job, session, false);
    state.drop_watch_wish(session, Some(job));
    assert_eq!(state.job(job).unwrap().watch_owners.len(), 1);
    state.drop_watch_wish(session, None);
    assert!(state.job(job).unwrap().watch_owners.is_empty());
}

#[test]
fn the_last_automatic_owner_waits_for_containment() {
    let mut state = state();
    let (first, second) = (add_session(&mut state), add_session(&mut state));
    let job = add_job(&mut state, c"p");
    state.job(job).unwrap().subscribers = 2;
    for id in [first, second] {
        state.session(id).unwrap().auto_index_job = Some(job);
    }
    assert_eq!(state.release_auto_index(first), None);
    assert_eq!(state.release_auto_index(first), None);
    assert!(!state.job(job).unwrap().cancel_requested);
    assert_eq!(state.release_auto_index(second), Some(job));
    assert!(state.job(job).unwrap().cancel_requested);
    assert_eq!(subscribers(&mut state, job), 1);
}

#[test]
fn cancellation_is_scoped_to_the_active_token() {
    let mut session = Session::new(1, ());
    session.cancel_token = 7;
    assert!(!session.request_cancelled());
    session.request_active = true;
    session.active_token = 8;
    assert!(!session.request_cancelled());
    session.cancel_token = 8;
    assert!(session.request_cancelled());
    session.request_active = false;
    assert!(!session.request_cancelled());
    session.cancelled = true;
    assert!(session.request_cancelled());
}

#[test]
fn records_outlive_jobs_and_keep_the_cut_short_mark() {
    let mut state = state();
    let session = add_session(&mut state);
    let job = add_job(&mut state, c"p");
    state.begin_record(c"p", "t1".into());
    state.session(session).unwrap().active_job = Some(job);
    state.abandon_active_job(session);
    assert!(state.job(job).unwrap().cancel_requested);
    state.begin_record(c"p", "t2".into());
    assert!(state.record(c"p").unwrap().cut_short);

    let failed = state.job(job).unwrap();
    failed.terminal = true;
    failed.response = Some(Arc::new(
        c"{\"content\":[{\"type\":\"text\",\"text\":\"why\"}]}".into(),
    ));
    state.finish_record(job, "t3".into());
    let record = state.record(c"p").unwrap();
    assert_eq!(record.state, "failed");
    assert_eq!(record.error.as_deref(), Some("why"));
    assert_eq!(
        (record.started_at.as_str(), record.finished_at.as_str()),
        ("t2", "t3")
    );
    state.job(job).unwrap().successful = true;
    state.finish_record(job, "t4".into());
    assert_eq!(state.record(c"p").unwrap().error, None);

    // A finished job was not cut short by a caller that leaves late.
    state.record(c"p").unwrap().cut_short = false;
    state.cut_short(job);
    assert!(!state.record(c"p").unwrap().cut_short);
}

#[test]
fn one_drain_serves_all_pending_repairs() {
    let mut state = state();
    let (first, again, other) = (
        add_job(&mut state, c"p"),
        add_job(&mut state, c"p"),
        add_job(&mut state, c"q"),
    );
    assert!(state.queue_repair(first));
    assert!(!state.queue_repair(again));
    assert!(!state.job(again).unwrap().repair_pending);
    assert!(!state.queue_repair(other));
    assert!(state.job(other).unwrap().repair_pending);
}
