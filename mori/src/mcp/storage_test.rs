use super::*;

unsafe extern "C" {
    fn cbm_store_observed_evict_oldest_label(
        store: Handle,
        p: Text,
        label: *mut *mut c_char,
    ) -> i32;
    fn cbm_mcp_server_has_cached_store(
        server: *mut crate::hook_augment::HookServer,
    ) -> bool;
    fn cbm_mcp_server_evict_idle(server: Handle, timeout: i32);
}
const INGEST: &str = "ingest_traces";

#[test]
fn observed_calls() {
    isolated(|dir| {
        let p = "traces-test";
        let s = Server::embedded(p, dir);
        for name in ["alpha", "beta", "gamma"] {
            s.node(
                p,
                "Function",
                name,
                &format!("{p}::{name}"),
                "src/t.c",
                1..=3,
            );
        }
        let a = "traces-test::alpha";
        let b = "traces-test::beta";
        let g = "traces-test::gamma";
        let r=s.call(INGEST,json!({"project":p,"label":"run1","traces":[{"path":[a,b,g]},{"caller":a,"callee":g,"count":5},{"path":[a,"traces-test::missing"]},{"path":[a]}]}));
        check(
            &content(&r),
            &[
                r#""status":"stored""#,
                r#""pairs_stored":3"#,
                r#""paths_stored":1"#,
                r#""pairs_unmatched":1"#,
                "traces-test::missing",
                r#""malformed":1"#,
            ],
            &[],
        );
        let lookup =
            |from: &str, to: &str, run: Option<&CStr>, timestamp: bool| {
                let mut count = -1;
                let mut label = [0; 64];
                let mut seen = [0; 64];
                let (name, n) = if run.is_some() {
                    (label.as_mut_ptr(), label.len())
                } else {
                    (null_mut(), 0)
                };
                let (time, t) = if timestamp {
                    (seen.as_mut_ptr(), seen.len())
                } else {
                    (null_mut(), 0)
                };
                // SAFETY: optional outputs have their declared lengths and the store terminates the label.
                unsafe {
                    assert_eq!(
                        cbm_store_observed_lookup(
                            s.store(),
                            c(p).as_ptr(),
                            c(from).as_ptr(),
                            c(to).as_ptr(),
                            &mut count,
                            name,
                            n,
                            time,
                            t
                        ),
                        0
                    );
                    if let Some(expected) = run {
                        assert_eq!(CStr::from_ptr(name), expected);
                    }
                }
                if timestamp {
                    assert_ne!(seen[0], 0);
                }
                count
            };
        assert_eq!(lookup(a, b, Some(c"run1"), true), 1);
        assert_eq!(lookup(a, g, None, false), 5);
        assert_eq!(lookup(b, a, None, false), 0);
        s.call(INGEST,json!({"project":p,"label":"run1","traces":[{"caller":a,"callee":g,"count":2}]}));
        assert_eq!(lookup(a, g, None, false), 7);
        s.call(INGEST,json!({"project":p,"label":"run2","traces":[{"caller":a,"callee":b}]}));
        assert_eq!(lookup(a, b, Some(c"run2"), false), 2);
        let mut evicted = null_mut();
        // SAFETY: eviction transfers the owned label to the caller.
        unsafe {
            assert_eq!(
                cbm_store_observed_evict_oldest_label(
                    s.store(),
                    c(p).as_ptr(),
                    &mut evicted
                ),
                0
            );
            assert_eq!(take(evicted), "run1");
        }
        assert_eq!(lookup(a, g, None, false), 0);
        assert_eq!(lookup(a, b, None, false), 1);
        assert!(
            s.call(INGEST, json!({"project":p,"traces":[]}))
                .contains(r#""isError":true"#)
        );
    });
}

fn reject(id: i32, traces: Value, excluded: &[&str]) {
    isolated(|_| {
        let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":INGEST,"arguments":{"traces":traces}}});
        check(
            &Server::new().reply(&req.to_string()),
            &[r#""isError":true"#],
            excluded,
        );
    });
}
#[test]
fn missing_project() {
    reject(37, json!([{"caller":"a","callee":"b"}]), &["accepted"]);
}
#[test]
fn empty() {
    reject(38, json!([]), &[]);
}

fn idle(accesses: usize, steps: &[(i32, bool)]) {
    isolated(|_| {
        let s = Server::new();
        // SAFETY: the server is live for every call and null eviction is explicitly supported.
        unsafe {
            if accesses == 0 {
                cbm_mcp_server_evict_idle(null_mut(), 0);
            } else {
                cbm_mcp_server_set_project(s.0, c"test-evict".as_ptr());
            }
            for _ in 0..accesses {
                s.call("get_graph_schema", json!({"project":"test-evict"}));
            }
            assert!(cbm_mcp_server_has_cached_store(s.0.cast()));
            for &(timeout, cached) in steps {
                cbm_mcp_server_evict_idle(s.0, timeout);
                assert_eq!(cbm_mcp_server_has_cached_store(s.0.cast()), cached);
            }
        }
    });
}
#[test]
fn evict() {
    idle(1, &[(0, false)]);
}
#[test]
fn within_timeout() {
    idle(1, &[(99999, true)]);
}
#[test]
fn initial_store() {
    idle(0, &[(0, true)]);
}
#[test]
fn reset() {
    idle(2, &[(99999, true), (0, false)]);
}
