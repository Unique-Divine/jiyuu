use super::*;
use crate::{
    store_fixture::*,
    store_rows::{Edge, Node},
};

unsafe extern "C" {
    fn cbm_store_insert_edge(s: Handle, e: *const Edge) -> i64;
}

fn graph() -> TestStore {
    let s = TestStore::memory();
    // SAFETY: Both keys are static.
    assert_eq!(
        unsafe {
            cbm_store_upsert_project(
                s.0,
                c"test".as_ptr(),
                c"/tmp/test".as_ptr(),
            )
        },
        0
    );
    s
}

fn add(s: &TestStore, label: &CStr, name: &str, key: Option<&str>) -> i64 {
    let qn = CString::new(format!("test.{name}")).unwrap();
    let name = CString::new(name).unwrap();
    let props = key.map(|key| {
        CString::new(format!(r#"{{"variant_key":"{key}"}}"#)).unwrap()
    });
    let n = Node {
        project: c"test".as_ptr(),
        label: label.as_ptr(),
        name: name.as_ptr(),
        qualified_name: qn.as_ptr(),
        properties: props.as_ref().map_or(ptr::null(), |p| p.as_ptr()),
        ..Default::default()
    };
    // SAFETY: The row borrows strings that live through this call.
    let id = unsafe { cbm_store_upsert_node(s.0, &n) };
    assert!(id > 0);
    id
}

fn functions<const N: usize>(s: &TestStore, names: [&str; N]) -> [i64; N] {
    names.map(|name| add(s, c"Function", name, None))
}

fn edge(s: &TestStore, source: i64, target: i64, kind: &CStr) {
    let row = Edge {
        id: 0,
        project: c"test".as_ptr(),
        source,
        target,
        kind: kind.as_ptr(),
        props: ptr::null(),
    };
    // SAFETY: All borrowed fields are live through insert.
    assert!(unsafe { cbm_store_insert_edge(s.0, &row) } > 0);
}

fn calls(s: &TestStore, pairs: &[(i64, i64)]) {
    for &(a, b) in pairs {
        edge(s, a, b, c"CALLS");
    }
}

struct Query<'a> {
    raw: *mut Native,
    _store: &'a TestStore,
}

impl Drop for Query<'_> {
    fn drop(&mut self) {
        // SAFETY: The walk has one owner and the store is still live.
        unsafe { cbm_impact_walk_close(self.raw) }
    }
}

fn policy() -> WalkPolicy {
    WalkPolicy {
        project: c"test".as_ptr(),
        edge_types: ptr::null(),
        edge_type_count: 0,
        follow_routes: false,
        follow_variant_keys: false,
        max_hops: 0,
    }
}

fn open<'a>(
    s: &'a TestStore,
    types: &[&CStr],
    mut options: WalkPolicy,
) -> Query<'a> {
    let types: Vec<_> = types.iter().map(|t| t.as_ptr()).collect();
    options.edge_types = types.as_ptr();
    options.edge_type_count = types.len() as i32;
    let mut raw = ptr::null_mut();
    // SAFETY: Open copies policy strings. Query borrows the store through close.
    assert_eq!(unsafe { cbm_impact_walk_open(s.0, &options, &mut raw) }, 0);
    assert!(!raw.is_null());
    Query { raw, _store: s }
}

fn walk(s: &TestStore) -> Query<'_> {
    open(s, &[c"CALLS"], policy())
}

impl Query<'_> {
    fn run(&mut self, ids: &[i64]) {
        // SAFETY: The slice is live and exclusively borrowing the walk prevents stale hits.
        assert_eq!(
            unsafe {
                cbm_impact_walk_run(self.raw, ids.as_ptr(), ids.len() as i32)
            },
            0
        );
    }
    fn hits(&self) -> &[Hit] {
        // SAFETY: The returned slice borrows the walk until the next mutation.
        unsafe {
            let count = cbm_impact_walk_count(self.raw);
            assert!(count > 0);
            let hits = cbm_impact_walk_hits(self.raw);
            assert!(!hits.is_null());
            slice::from_raw_parts(hits, count as usize)
        }
    }
    fn hit(&self, id: i64) -> &Hit {
        self.hits().iter().find(|h| h.id == id).unwrap()
    }
    fn via(&self, id: i64) -> &CStr {
        let edge = self.hit(id).via_edge;
        assert!(!edge.is_null());
        // SAFETY: The walk owns this terminated edge name.
        unsafe { CStr::from_ptr(edge) }
    }
}

#[test]
fn impact_walk_follows_a_chain_to_its_end() {
    let s = graph();
    let ids: Vec<_> = (0..31)
        .map(|i| add(&s, c"Function", &format!("n{i:02}"), None))
        .collect();
    for pair in ids.windows(2) {
        calls(&s, &[(pair[1], pair[0])]);
    }
    let mut w = walk(&s);
    w.run(&ids[..1]);
    assert_eq!(w.hits().len(), 31);
    for (i, &id) in ids.iter().enumerate() {
        let hit = w.hit(id);
        assert_eq!(hit.hop, i as i32);
        assert_eq!(hit.via_id, if i == 0 { 0 } else { ids[i - 1] });
    }
    assert!(w.hit(ids[0]).via_edge.is_null());
    assert_eq!(w.via(ids[1]), c"CALLS");
    // SAFETY: The walk is open and immutable during both lookups.
    assert!(ptr::eq(
        unsafe { cbm_impact_walk_hit(w.raw, ids[7]) },
        w.hit(ids[7])
    ));
    let mut bounded = open(
        &s,
        &[c"CALLS"],
        WalkPolicy {
            max_hops: 3,
            ..policy()
        },
    );
    bounded.run(&ids[..1]);
    assert_eq!(bounded.hits().len(), 4);
    // SAFETY: The first pointer matches an existing hit, the second must be absent.
    unsafe {
        assert!(ptr::eq(
            cbm_impact_walk_hit(bounded.raw, ids[3]),
            bounded.hit(ids[3])
        ));
        assert_eq!(bounded.hit(ids[3]).hop, 3);
        assert!(cbm_impact_walk_hit(bounded.raw, ids[4]).is_null());
    }
}

#[test]
fn impact_walk_terminates_on_a_cycle() {
    let s = graph();
    let [a, b, c] = functions(&s, ["a", "b", "c"]);
    calls(&s, &[(a, b), (b, c), (c, a), (b, b)]);
    let mut w = walk(&s);
    w.run(&[a]);
    assert_eq!(w.hits().len(), 3);
    assert_eq!([a, c, b].map(|id| w.hit(id).hop), [0, 1, 2]);
}

#[test]
fn impact_walk_via_parent_is_the_smallest_qualified_name() {
    for reversed in [false, true] {
        let s = graph();
        let mut names = ["seed", "parent_a", "parent_b", "x"];
        if reversed {
            names.reverse();
        }
        let mut ids = functions(&s, names);
        if reversed {
            ids.reverse();
        }
        let [seed, a, b, x] = ids;
        let mut pairs = [(a, seed), (b, seed), (x, a), (x, b)];
        if reversed {
            pairs.reverse();
        }
        calls(&s, &pairs);
        let mut w = walk(&s);
        w.run(&[seed]);
        assert_eq!(w.hit(x).hop, 2);
        assert_eq!(w.hit(x).via_id, a);
        assert_eq!(w.hits().iter().map(|h| h.id).collect::<Vec<_>>(), ids);
        let name = w.hits()[1].qualified_name;
        assert!(!name.is_null());
        // SAFETY: The walk owns this terminated qualified name.
        assert_eq!(unsafe { CStr::from_ptr(name) }, c"test.parent_a");
    }
}

#[test]
fn impact_walk_via_edge_rank_beats_the_name() {
    let s = graph();
    let [seed, alpha, zeta, x] = functions(&s, ["seed", "alpha", "zeta", "x"]);
    calls(&s, &[(alpha, seed), (zeta, seed)]);
    edge(&s, x, alpha, c"USAGE");
    calls(&s, &[(x, zeta)]);
    for (types, parent) in
        [([c"CALLS", c"USAGE"], zeta), ([c"USAGE", c"CALLS"], alpha)]
    {
        let mut w = open(&s, &types, policy());
        w.run(&[seed]);
        assert_eq!(w.hit(x).via_id, parent);
        assert_eq!(w.via(x), types[0]);
    }
}

#[test]
fn impact_walk_follows_only_the_requested_edge_types() {
    let s = graph();
    let [seed, caller, reader] = functions(&s, ["seed", "caller", "reader"]);
    let importer = add(&s, c"Module", "importer", None);
    calls(&s, &[(caller, seed)]);
    edge(&s, reader, seed, c"USAGE");
    edge(&s, importer, seed, c"IMPORTS");
    let mut w = walk(&s);
    w.run(&[seed]);
    assert_eq!(w.hits().len(), 2);
    assert!(w.hits().iter().any(|h| h.id == caller));
    assert!(!w.hits().iter().any(|h| h.id == reader));
    let mut both = open(&s, &[c"CALLS", c"USAGE"], policy());
    both.run(&[seed]);
    assert_eq!(both.hits().len(), 3);
    assert!(both.hits().iter().any(|h| h.id == reader));
    assert!(!both.hits().iter().any(|h| h.id == importer));
    // SAFETY: Both checks borrow the same live walk.
    unsafe {
        assert!(cbm_impact_walk_reached(both.raw, reader));
        assert!(!cbm_impact_walk_reached(both.raw, importer));
    }
}

#[test]
fn impact_walk_reaches_a_sink_and_stops_there() {
    let s = graph();
    let [seed, test, runner, helper, other] =
        functions(&s, ["seed", "test_case", "runner", "helper", "other"]);
    calls(
        &s,
        &[
            (test, seed),
            (runner, test),
            (helper, seed),
            (other, helper),
        ],
    );
    for start in [seed, test] {
        let mut w = walk(&s);
        // SAFETY: The single sink id lives through registration.
        assert_eq!(unsafe { cbm_impact_walk_add_sinks(w.raw, &test, 1) }, 0);
        w.run(&[start]);
        if start == seed {
            assert_eq!(w.hits().len(), 4);
            assert!(w.hits().iter().any(|h| h.id == test));
            assert!(!w.hits().iter().any(|h| h.id == runner));
            assert!(w.hits().iter().any(|h| h.id == other));
        } else {
            assert_eq!(w.hits().len(), 1);
        }
    }
}

#[test]
fn impact_walk_second_run_continues_from_the_first() {
    let s = graph();
    let [seed, caller, spawner, user] =
        functions(&s, ["seed", "caller", "spawner", "spawn_user"]);
    calls(&s, &[(caller, seed), (user, spawner), (user, caller)]);
    let mut w = walk(&s);
    w.run(&[seed]);
    assert_eq!(w.hits().len(), 3);
    assert_eq!(w.hit(user).hop, 2);
    w.run(&[spawner, caller]);
    assert_eq!(w.hits().len(), 4);
    assert_eq!(w.hit(spawner).hop, 3);
    assert_eq!(w.hit(spawner).via_id, 0);
    assert_eq!(w.hit(caller).hop, 1);
    assert_eq!(w.hit(user).hop, 2);
}

#[test]
fn impact_walk_crosses_a_route_only_when_asked() {
    let s = graph();
    let [handler] = functions(&s, ["handler"]);
    let route = add(&s, c"Route", "GET_orders", None);
    let [client, caller] = functions(&s, ["client", "client_caller"]);
    edge(&s, handler, route, c"HANDLES");
    edge(&s, client, route, c"HTTP_CALLS");
    calls(&s, &[(caller, client)]);
    let mut w = walk(&s);
    w.run(&[handler]);
    assert_eq!(w.hits().len(), 1);
    let mut routes = open(
        &s,
        &[c"CALLS"],
        WalkPolicy {
            follow_routes: true,
            ..policy()
        },
    );
    routes.run(&[handler]);
    assert_eq!(routes.hits().len(), 4);
    assert_eq!(
        [route, client, caller].map(|id| routes.hit(id).hop),
        [1, 2, 3]
    );
    assert_eq!(routes.via(route), c"HANDLES");
    assert_eq!(routes.via(client), c"HTTP_CALLS");
}

#[test]
fn impact_walk_crosses_platform_variants_only_when_asked() {
    let s = graph();
    let win = add(&s, c"Function", "pick_win", Some("test.pick"));
    let posix = add(&s, c"Function", "pick_posix", Some("test.pick"));
    let lone = add(&s, c"Function", "lone_win", Some("test.lone"));
    let [caller, lone_caller] = functions(&s, ["caller", "lone_caller"]);
    calls(&s, &[(caller, posix), (lone_caller, lone)]);
    let mut w = walk(&s);
    w.run(&[win]);
    assert_eq!(w.hits().len(), 1);
    let variants = || {
        open(
            &s,
            &[c"CALLS"],
            WalkPolicy {
                follow_variant_keys: true,
                ..policy()
            },
        )
    };
    let mut one = variants();
    one.run(&[win]);
    assert_eq!(one.hits().len(), 3);
    assert_eq!(one.hit(posix).hop, 1);
    assert_eq!(one.hit(posix).via_id, win);
    assert_eq!(one.via(posix), c"variant_key");
    assert_eq!(one.hit(caller).hop, 2);
    assert_eq!(one.via(caller), c"CALLS");
    let mut both = variants();
    both.run(&[posix, lone]);
    assert_eq!(both.hits().len(), 5);
    assert_eq!(
        [win, caller, lone_caller].map(|id| both.hit(id).hop),
        [1, 1, 1]
    );
}

#[test]
fn impact_walk_rejects_what_it_cannot_answer() {
    let s = graph();
    let [seed] = functions(&s, ["seed"]);
    let mut raw = ptr::null_mut();
    let unknown = seed + 1000;
    // SAFETY: Invalid handles and policies use supported null inputs. Each id is live.
    unsafe {
        assert_eq!(cbm_impact_walk_open(s.0, &policy(), &mut raw), -1);
        assert!(raw.is_null());
        assert_eq!(
            cbm_impact_walk_open(ptr::null_mut(), &policy(), &mut raw),
            -1
        );
        let w = walk(&s);
        assert_eq!(cbm_impact_walk_run(w.raw, &unknown, 1), -1);
        assert_eq!(cbm_impact_walk_add_sinks(w.raw, &unknown, 1), -1);
        cbm_impact_walk_close(ptr::null_mut());
    }
    let mut w = walk(&s);
    w.run(&[seed, seed]);
    assert_eq!(w.hits().len(), 1);
}
