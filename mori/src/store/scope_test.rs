use super::Store;
use super::*;
use crate::{
    mcp_impact_graph::*,
    settings::test_dir::TestDir,
    store_api as api,
    store_fixture::*,
    store_node_reads_ffi::cbm_node_free_fields,
    store_rows::{Edge, Node},
};
use std::{
    ffi::{CStr, CString},
    ptr::{self, null},
};

unsafe extern "C" {
    fn cbm_store_insert_edge(s: Store, e: *const Edge) -> i64;
    fn cbm_store_generation_advance(s: Store) -> i32;
    fn cbm_impact_walk_open(
        s: *mut crate::mcp_impact_graph::Store,
        p: *const WalkPolicy,
        w: *mut *mut ImpactWalk,
    ) -> i32;
    fn cbm_impact_walk_open_scoped(
        s: Store,
        p: *const WalkPolicy,
        w: *mut *mut ImpactWalk,
    ) -> i32;
    fn cbm_impact_walk_add_sinks(
        w: *mut ImpactWalk,
        ids: *const i64,
        n: i32,
    ) -> i32;
    fn cbm_impact_walk_hit(w: *const ImpactWalk, id: i64) -> *const Hit;
    fn cbm_impact_walk_reached(w: *const ImpactWalk, id: i64) -> bool;
}

const P: Text = c"scopetests".as_ptr();
const SUM: &str = "WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<10000) SELECT sum(x) FROM n";

#[derive(Default)]
struct Stop {
    calls: Cell<u64>,
    trip: Cell<u64>,
    stop: Cell<bool>,
}

unsafe extern "C" fn cancelled(ctx: Store) -> bool {
    // SAFETY: The test retains this single-threaded state until close.
    let state = unsafe { &*ctx.cast::<Stop>() };
    state.calls.set(state.calls.get().saturating_add(1));
    state.stop.get()
        || state.trip.get() != 0 && state.calls.get() >= state.trip.get()
}

fn node(s: &TestStore, name: &str, line: i32) -> i64 {
    let qn = CString::new(format!("scopetests.{name}")).unwrap();
    let name = CString::new(name).unwrap();
    let row = Node {
        project: P,
        label: c"Function".as_ptr(),
        name: name.as_ptr(),
        qualified_name: qn.as_ptr(),
        file_path: c"unit.c".as_ptr(),
        start_line: line,
        end_line: line,
        properties: c"{}".as_ptr(),
        ..Default::default()
    };
    // SAFETY: All input strings live through upsert.
    let id = unsafe { cbm_store_upsert_node(s.0, &row) };
    assert!(id > 0);
    id
}
fn edge(s: &TestStore, source: i64, target: i64, kind: &CStr) {
    let row = Edge {
        id: 0,
        project: P,
        source,
        target,
        kind: kind.as_ptr(),
        props: c"{}".as_ptr(),
    };
    // SAFETY: The store and row fields remain live.
    assert!(unsafe { cbm_store_insert_edge(s.0, &row) } > 0);
}
#[derive(Clone, Copy)]
struct Ids {
    root: i64,
    a: i64,
    z: i64,
    top: i64,
    island: i64,
    tail: i64,
}
fn seed(s: &TestStore) -> Ids {
    // SAFETY: Project and root are static strings.
    assert_eq!(
        unsafe { cbm_store_upsert_project(s.0, P, c"/scope-fixture".as_ptr()) },
        0
    );
    let id = Ids {
        z: node(s, "z", 30),
        root: node(s, "root", 11),
        top: node(s, "top", 40),
        a: node(s, "a", 20),
        tail: node(s, "tail", 60),
        island: node(s, "island", 50),
    };
    edge(s, id.a, id.root, c"CALLS");
    edge(s, id.z, id.root, c"USAGE");
    edge(s, id.top, id.a, c"CALLS");
    edge(s, id.top, id.z, c"USAGE");
    edge(s, id.tail, id.island, c"CALLS");
    // SAFETY: The seeded connection remains open.
    unsafe {
        assert_eq!(cbm_store_generation_advance(s.0), 0);
        assert_eq!(api::count_nodes(s.0, P), 6);
    }
    id
}
fn line(s: &TestStore, id: i64, expected: i32) {
    let mut row = Node::default();
    // SAFETY: The row is writable and freed after inspection.
    unsafe {
        assert_eq!(api::find_node_by_id(s.0, id, &mut row), 0);
        assert_eq!(row.start_line, expected);
        cbm_node_free_fields(&mut row);
    }
}
fn exec(s: &TestStore, sql: &str) {
    s.sql(|db| db.execute_batch(sql).unwrap());
}
fn integer(s: &TestStore, sql: &str) -> i64 {
    s.sql(|db| db.query_row(sql, [], |r| r.get(0)).unwrap())
}
fn error(s: &TestStore, sql: &str) -> i32 {
    s.sql(|db| {
        db.execute_batch(sql)
            .unwrap_err()
            .sqlite_error()
            .unwrap()
            .extended_code
            & 255
    })
}
fn settings(s: &TestStore, auto: bool, query: i64, timeout: i64) {
    assert_eq!(s.sql(Connection::is_autocommit), auto);
    assert_eq!(integer(s, "PRAGMA query_only"), query);
    assert_eq!(integer(s, "PRAGMA busy_timeout"), timeout);
}

unsafe fn open_scope(
    s: &TestStore,
    stop: Option<&Stop>,
    expected: i32,
) -> *mut Scope {
    let mut out = ptr::dangling_mut();
    let ctx = stop.map_or(null_mut(), |x| ptr::from_ref(x).cast_mut().cast());
    // SAFETY: The caller keeps s and any callback state alive through close.
    let rc = unsafe {
        cbm_store_read_scope_open(
            s.0,
            stop.map(|_| cancelled as Cancel),
            ctx,
            &mut out,
        )
    };
    assert_eq!(rc, expected);
    assert_eq!(out.is_null(), rc != 0);
    assert_ne!(out, ptr::dangling_mut());
    out
}

unsafe fn walk(
    s: &TestStore,
    scope: *mut Scope,
    rc: &mut i32,
) -> *mut ImpactWalk {
    let types = [c"USAGE".as_ptr(), c"CALLS".as_ptr()];
    let policy = WalkPolicy {
        project: P,
        edge_types: types.as_ptr(),
        edge_type_count: 2,
        follow_routes: false,
        follow_variant_keys: false,
        max_hops: 0,
    };
    let mut out = null_mut();
    // SAFETY: Open copies the policy. Caller keeps the store and optional scope alive.
    *rc = unsafe {
        if scope.is_null() {
            cbm_impact_walk_open(s.0.cast(), &policy, &mut out)
        } else {
            cbm_impact_walk_open_scoped(scope.cast(), &policy, &mut out)
        }
    };
    out
}
unsafe fn golden(w: *mut ImpactWalk, id: Ids, lifted: bool) {
    let expected = [
        (id.root, 0, 0, None, "root"),
        (id.a, 1, id.root, Some(c"CALLS"), "a"),
        (id.z, 1, id.root, Some(c"USAGE"), "z"),
        (id.top, 2, id.z, Some(c"USAGE"), "top"),
        (id.island, 3, 0, None, "island"),
        (id.tail, 4, id.island, Some(c"CALLS"), "tail"),
    ];
    let n = if lifted { 6 } else { 4 };
    // SAFETY: Caller retains the walk. Its hit array and strings are borrowed until the next run.
    unsafe {
        assert_eq!(cbm_impact_walk_count(w), n);
        let hits = cbm_impact_walk_hits(w);
        assert!(!hits.is_null());
        for (i, &(key, hop, parent, via, name)) in
            expected[..n as usize].iter().enumerate()
        {
            let h = &*hits.add(i);
            assert_eq!((h.id, h.hop, h.via_id), (key, hop, parent));
            assert_eq!(
                (!h.via_edge.is_null()).then(|| CStr::from_ptr(h.via_edge)),
                via
            );
            assert!(!h.qualified_name.is_null() && !h.label.is_null());
            assert_eq!(
                CStr::from_ptr(h.qualified_name).to_bytes(),
                format!("scopetests.{name}").as_bytes()
            );
            assert_eq!(CStr::from_ptr(h.label), c"Function");
        }
    }
}

unsafe fn first(s: &TestStore, scope: *mut Scope, id: Ids) -> *mut ImpactWalk {
    let mut rc = 0;
    // SAFETY: The caller retains the scope and store and closes the returned walk.
    unsafe {
        let w = walk(s, scope, &mut rc);
        assert_eq!(rc, 0);
        assert_eq!(cbm_impact_walk_run(w, &id.root, 1), 0);
        golden(w, id, false);
        w
    }
}

fn control(s: &TestStore, id: Ids) {
    // SAFETY: Close the unscoped walk before returning.
    unsafe { cbm_impact_walk_close(first(s, null_mut(), id)) }
}

unsafe fn hidden(w: *mut ImpactWalk, root: i64) {
    // SAFETY: The failed walk is live until the caller closes it.
    unsafe {
        assert_eq!(cbm_impact_walk_count(w), 0);
        assert!(cbm_impact_walk_hits(w).is_null());
        assert!(cbm_impact_walk_hit(w, root).is_null());
        assert!(!cbm_impact_walk_reached(w, root));
    }
}
#[test]
fn store_scope_legacy_golden_order_parents_and_lifts_are_preserved() {
    let s = TestStore::memory();
    let id = seed(&s);
    // SAFETY: Both walks close before the scope and store.
    unsafe {
        let legacy = first(&s, null_mut(), id);
        assert_eq!(cbm_impact_walk_run(legacy, &id.island, 1), 0);
        golden(legacy, id, true);
        let scope = open_scope(&s, None, 0);
        let scoped = first(&s, scope, id);
        assert_eq!(cbm_impact_walk_run(scoped, &id.island, 1), 0);
        golden(scoped, id, true);
        cbm_impact_walk_close(scoped);
        cbm_impact_walk_close(legacy);
        assert_eq!(cbm_store_read_scope_close(scope), 0);
    }
}

#[test]
fn store_scope_wal_snapshot_pins_metadata_nodes_and_edges() {
    let dir = TestDir::new("snapshot");
    let path = dir.path().join("db");
    let writer = TestStore::open(&path);
    let id = seed(&writer);
    let reader = TestStore::query(&path);
    control(&reader, id);
    let generation = || {
        let mut buf = [0; 128];
        // SAFETY: The buffer has the supplied capacity.
        assert_eq!(
            unsafe { api::generation(reader.0, buf.as_mut_ptr(), buf.len()) },
            0
        );
        buf
    };
    let before = generation();
    // SAFETY: Walks borrow the active scope, which closes before the reader.
    unsafe {
        let scope = open_scope(&reader, None, 0);
        assert_eq!(cbm_store_read_scope_store(scope), reader.0);
        exec(&writer, "BEGIN");
        assert_eq!(node(&writer, "root", 99), id.root);
        let fresh = node(&writer, "newcaller", 70);
        edge(&writer, fresh, id.root, c"CALLS");
        assert_eq!(cbm_store_generation_advance(writer.0), 0);
        exec(&writer, "COMMIT");
        assert_eq!(generation(), before);
        line(&reader, id.root, 11);
        let old = first(&reader, scope, id);
        assert!(!cbm_impact_walk_reached(old, fresh));
        cbm_impact_walk_close(old);
        assert_eq!(cbm_store_read_scope_close(scope), 0);
        let scope = open_scope(&reader, None, 0);
        assert_ne!(generation(), before);
        line(&reader, id.root, 99);
        let mut rc = 0;
        let new = walk(&reader, scope, &mut rc);
        assert_eq!(rc, 0);
        assert_eq!(cbm_impact_walk_run(new, &id.root, 1), 0);
        assert_eq!(cbm_impact_walk_count(new), 5);
        assert!(cbm_impact_walk_reached(new, fresh));
        cbm_impact_walk_close(new);
        assert_eq!(cbm_store_read_scope_close(scope), 0);
    }
}

#[test]
fn store_scope_refuses_existing_transaction_and_busy_statement() {
    let s = TestStore::memory();
    let id = seed(&s);
    exec(&s, "PRAGMA busy_timeout=321; PRAGMA query_only=0; BEGIN");
    // SAFETY: Only the final open returns an owned scope.
    unsafe {
        open_scope(&s, None, -1);
        settings(&s, false, 0, 321);
        assert_eq!(node(&s, "root", 88), id.root);
        exec(&s, "ROLLBACK");
        line(&s, id.root, 11);
        s.sql(|db| {
            let mut stmt =
                db.prepare("SELECT id FROM main.nodes ORDER BY id").unwrap();
            let mut rows = stmt.query([]).unwrap();
            let first: i64 = rows.next().unwrap().unwrap().get(0).unwrap();
            open_scope(&s, None, -1);
            let next: i64 = rows.next().unwrap().unwrap().get(0).unwrap();
            assert!(next > first, "refusal must not reset the active cursor");
            settings(&s, true, 0, 321);
        });
        line(&s, id.root, 11);
        assert_eq!(cbm_store_read_scope_close(open_scope(&s, None, 0)), 0);
    }
}

#[test]
fn store_scope_restores_query_only_timeout_and_cancelled_open() {
    for prior in [0, 1] {
        let stop = Stop::default();
        let s = TestStore::memory();
        let id = seed(&s);
        exec(
            &s,
            &format!("PRAGMA query_only={prior}; PRAGMA busy_timeout=4321"),
        );
        // SAFETY: stop and s outlive all callbacks. Null close is supported.
        unsafe {
            let scope = open_scope(&s, Some(&stop), 0);
            settings(&s, false, 1, 0);
            assert_eq!(
                error(&s, "UPDATE main.nodes SET start_line=98"),
                SQLITE_READONLY
            );
            if prior == 1 {
                assert_eq!(cbm_store_read_scope_fail(scope, -2), -1);
            }
            assert_eq!(cbm_store_read_scope_close(scope), -(prior as i32));
            settings(&s, true, prior, 4321);
            line(&s, id.root, 11);
            stop.stop.set(true);
            open_scope(&s, Some(&stop), -3);
            settings(&s, true, prior, 4321);
            assert_eq!(integer(&s, "SELECT 1"), 1);
            assert_eq!(cbm_store_read_scope_close(null_mut()), 0);
        }
    }
}

#[test]
fn store_scope_sql_progress_cancellation_latches_and_unwinds() {
    let stop = Stop::default();
    let s = TestStore::memory();
    let id = seed(&s);
    assert_eq!(integer(&s, SUM), 50005000);
    // SAFETY: The callback state lives through scope close.
    unsafe {
        let scope = open_scope(&s, Some(&stop), 0);
        stop.calls.set(0);
        assert_eq!(integer(&s, SUM), 50005000);
        let polls = stop.calls.replace(0);
        assert!(polls > 0);
        stop.trip.set(polls.div_ceil(2));
        assert_eq!(error(&s, SUM), SQLITE_INTERRUPT);
        assert!(stop.calls.get() >= stop.trip.get());
        stop.trip.set(0);
        assert_eq!(cbm_store_read_scope_check(scope), -3);
        assert_eq!(cbm_store_read_scope_close(scope), -3);
    }
    assert!(s.sql(Connection::is_autocommit));
    assert_eq!(integer(&s, "SELECT 7"), 7);
    line(&s, id.root, 11);
}

#[test]
fn store_scope_nested_outline_and_compare_preserve_owned_guard() {
    let stop = Stop::default();
    let nested = Stop::default();
    let dir = TestDir::new("nested");
    let path = dir.path().join("db");
    let writer = TestStore::open(&path);
    seed(&writer);
    let reader = TestStore::query(&path);
    let other = TestStore::query(&path);
    // SAFETY: Both readers and cancellation tokens outlive their scopes and all outputs.
    unsafe {
        let compare = || {
            let mut output = std::mem::zeroed();
            api::compare_graphs(
                reader.0,
                P,
                other.0,
                P,
                1000,
                None,
                None,
                None,
                null_mut(),
                &mut output,
            )
        };
        let outline = |callback: Option<Cancel>, expected| {
            let mut rows = null_mut();
            let mut count = 0;
            let mut total = 0;
            let ctx = if callback.is_some() {
                ptr::from_ref(&nested).cast_mut().cast()
            } else {
                null_mut()
            };
            assert_eq!(
                api::get_file_outline(
                    other.0,
                    P,
                    c"unit.c".as_ptr(),
                    null(),
                    0,
                    20,
                    0,
                    callback,
                    ctx,
                    &mut rows,
                    &mut count,
                    &mut total
                ),
                expected
            );
            if expected == 0 {
                assert_eq!((count, total), (6, 6));
            } else {
                assert!(rows.is_null());
                assert_eq!(count, 0);
            }
            api::free_file_outline(rows, count);
        };
        assert_eq!(compare(), 0);
        outline(None, 0);
        let scope = open_scope(&other, Some(&stop), 0);
        outline(None, -1);
        outline(Some(cancelled), -1);
        assert_eq!(compare(), -1);
        assert_eq!(cbm_store_read_scope_close(open_scope(&reader, None, 0)), 0);
        stop.stop.set(true);
        assert_eq!(error(&other, SUM), SQLITE_INTERRUPT);
        assert_eq!(cbm_store_read_scope_check(scope), -3);
        assert_eq!(cbm_store_read_scope_close(scope), -3);
    }
}

fn sweep(trip: u64) -> u64 {
    let stop = Stop::default();
    let s = TestStore::memory();
    let id = seed(&s);
    for i in (0..32).rev() {
        let fan = node(&s, &format!("fan_{i:02}"), 100 + i);
        edge(&s, fan, id.root, c"CALLS");
    }
    // SAFETY: Each operation borrows live ids and the walk closes before its scope.
    unsafe {
        let scope = open_scope(&s, Some(&stop), 0);
        stop.calls.set(0);
        stop.trip.set(trip);
        let mut rc = 0;
        let w = walk(&s, scope, &mut rc);
        let sinks = [id.z, id.tail, id.z, id.tail];
        if rc == 0 {
            rc = cbm_impact_walk_add_sinks(w, sinks.as_ptr(), 4);
        }
        if rc == 0 {
            rc = cbm_impact_walk_run(w, [id.root; 4].as_ptr(), 4);
        }
        if rc == 0 {
            rc = cbm_impact_walk_run(w, &id.island, 1);
        }
        let calls = stop.calls.get();
        stop.trip.set(0);
        if trip == 0 {
            assert_eq!(rc, 0);
            assert_eq!(cbm_impact_walk_count(w), 38);
            assert!(cbm_impact_walk_reached(w, id.root));
            assert!(cbm_impact_walk_reached(w, id.tail));
        } else {
            assert_eq!(rc, -3);
            assert!(calls >= trip);
            assert_eq!(cbm_store_read_scope_check(scope), -3);
            if !w.is_null() {
                hidden(w, id.root);
            }
        }
        if !w.is_null() {
            cbm_impact_walk_close(w);
        }
        assert_eq!(cbm_store_read_scope_close(scope), rc);
        assert!(s.sql(Connection::is_autocommit));
        assert_eq!(integer(&s, "PRAGMA query_only"), 0);
        assert_eq!(integer(&s, "SELECT 1"), 1);
        calls
    }
}

#[test]
fn store_scope_counter_sweep_never_exposes_a_cancelled_prefix() {
    let calls = sweep(0);
    assert!(calls > 1);
    let mut previous = 0;
    for i in 0..=8 {
        let span = calls - 1;
        let trip = 1 + (span / 8) * i + (span % 8) * i / 8;
        if trip != previous {
            sweep(trip);
        }
        previous = trip;
    }
}

#[test]
fn store_scope_failed_later_lift_hides_previous_hits() {
    for invalid in [false, true] {
        let stop = Stop::default();
        let s = TestStore::memory();
        let id = seed(&s);
        control(&s, id);
        // SAFETY: The walk closes before its scope and the callback state outlives both.
        unsafe {
            let scope = open_scope(&s, Some(&stop), 0);
            let w = first(&s, scope, id);
            stop.stop.set(!invalid);
            let (next, expected, other) = if invalid {
                (i64::MAX, -1, -3)
            } else {
                (id.island, -3, -1)
            };
            assert_eq!(cbm_impact_walk_run(w, &next, 1), expected);
            stop.stop.set(false);
            hidden(w, id.root);
            assert_eq!(cbm_store_read_scope_check(scope), expected);
            assert_eq!(cbm_store_read_scope_fail(scope, other), expected);
            cbm_impact_walk_close(w);
            assert_eq!(cbm_store_read_scope_close(scope), expected);
        }
        control(&s, id);
    }
}

#[test]
fn store_scope_held_lock_refuses_without_calling_busy_handler() {
    unsafe extern "C" fn busy(p: Store, _attempt: i32) -> i32 {
        // SAFETY: The reader exclusively borrows the counter for each callback.
        unsafe {
            *p.cast::<i32>() += 1;
        }
        0
    }
    let mut calls = 0i32;
    let dir = TestDir::new("busy");
    let path = dir.path().join("db");
    let writer = TestStore::open(&path);
    let id = seed(&writer);
    drop(TestStore::query(&path));
    exec(&writer, "PRAGMA journal_mode=DELETE");
    let mode: String = writer.sql(|db| {
        db.query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(mode, "delete");
    let reader = TestStore::query(&path);
    line(&reader, id.root, 11);
    // SAFETY: The reader drops before the counter, including on panic.
    unsafe {
        assert_eq!(
            sqlite3_busy_handler(
                cbm_store_get_db(reader.0),
                Some(busy),
                ptr::from_mut(&mut calls).cast()
            ),
            0
        );
        exec(&writer, "BEGIN EXCLUSIVE");
        open_scope(&reader, None, -1);
        assert_eq!(calls, 0);
        exec(&writer, "ROLLBACK");
        assert_eq!(cbm_store_read_scope_close(open_scope(&reader, None, 0)), 0);
    }
}

#[derive(Default)]
struct Auth {
    deny_restore: bool,
    deny_pin: bool,
    seen: bool,
    armed: bool,
    denied: i32,
}
unsafe extern "C" fn authorize(
    ctx: Store,
    action: i32,
    a: Text,
    b: Text,
    db: Text,
    _trigger: Text,
) -> i32 {
    // SAFETY: SQLite lends nullable strings and the test retains auth through connection close.
    unsafe {
        let auth = &mut *ctx.cast::<Auth>();
        if action == SQLITE_READ
            && auth.deny_pin
            && !a.is_null()
            && !db.is_null()
            && CStr::from_ptr(a) == c"nodes"
            && CStr::from_ptr(db) == c"main"
        {
            auth.seen = true;
            auth.armed = true;
            return SQLITE_DENY;
        }
        if action == SQLITE_PRAGMA
            && auth.deny_restore
            && auth.armed
            && !a.is_null()
            && !b.is_null()
            && sqlite3_stricmp(a, c"query_only".as_ptr()) == 0
        {
            auth.denied += 1;
            return SQLITE_DENY;
        }
    }
    SQLITE_OK
}

#[test]
fn store_scope_close_restore_denial_requires_connection_discard() {
    let mut auth = Auth {
        deny_restore: true,
        armed: true,
        ..Default::default()
    };
    let s = TestStore::memory();
    seed(&s);
    exec(&s, "PRAGMA query_only=0; PRAGMA busy_timeout=2468");
    // SAFETY: The authorizer remains live through mandatory disposal.
    unsafe {
        let scope = open_scope(&s, None, 0);
        assert_eq!(
            sqlite3_set_authorizer(
                cbm_store_get_db(s.0),
                Some(authorize),
                ptr::from_mut(&mut auth).cast()
            ),
            0
        );
        assert_eq!(cbm_store_read_scope_fail(scope, -3), -3);
        assert_eq!(cbm_store_read_scope_close(scope), -6);
    }
    drop(s);
    assert!(auth.denied > 0);
}

#[test]
fn store_scope_failed_open_reports_cleanup_discard_without_a_handle() {
    for deny_restore in [false, true] {
        let mut auth = Auth {
            deny_restore,
            deny_pin: true,
            ..Default::default()
        };
        let s = TestStore::memory();
        let id = seed(&s);
        exec(&s, "PRAGMA query_only=0; PRAGMA busy_timeout=2468");
        // SAFETY: The authorizer outlives the connection. Never reuse a discarded handle.
        unsafe {
            let db = cbm_store_get_db(s.0);
            assert_eq!(
                sqlite3_set_authorizer(
                    db,
                    Some(authorize),
                    ptr::from_mut(&mut auth).cast()
                ),
                0
            );
            open_scope(&s, None, if deny_restore { -6 } else { -1 });
            if deny_restore {
                drop(s);
                assert!(auth.denied > 0);
            } else {
                assert_eq!(sqlite3_set_authorizer(db, None, null_mut()), 0);
                settings(&s, true, 0, 2468);
                control(&s, id);
            }
            assert!(auth.seen);
        }
    }
}
