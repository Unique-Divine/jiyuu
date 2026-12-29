use super::*;
const P: &str = "dispatch-fixture";
const SOURCE: &str = "src/fixture.py";
const CONTRACT: &str = "dispatch_fixture.LocalProcessor.process";
const SINK: &str = "dispatch_fixture.Sink.write";
const FILE: &str = "dispatch_fixture.FileSink.write";
const ALPHA: &str = "dispatch_fixture.LocalAlphaProcessor.process";
const BETA: &str = "dispatch_fixture.LocalBetaProcessor.process";
const GAMMA: &str = "dispatch_fixture.LocalGammaProcessor.process";
const MOCK: &str = "dispatch_fixture.tests.MockProcessor.process";
const VAR: &str = "dispatch_fixture.env.process";

fn fixture(run: impl FnOnce(&Server)) {
    isolated(|root| {
        let s = Server::embedded(P, root);
        let node =
            |label, name, qn, file| s.node(P, label, name, qn, file, 1..=3);
        let caller = node(
            "Function",
            "run_local",
            "dispatch_fixture.run_local",
            SOURCE,
        );
        let contract = node("Method", "process", CONTRACT, SOURCE);
        let sink = node("Method", "write", SINK, SOURCE);
        let [alpha, beta, gamma] =
            [ALPHA, BETA, GAMMA].map(|qn| node("Method", "process", qn, SOURCE));
        let mock = node("Method", "process", MOCK, "tests/test_fixture.py");
        let var = node("Variable", "process", VAR, "env/prod.tfvars");
        let file = node("Method", "write", FILE, SOURCE);
        let other = node(
            "Method",
            "process",
            "dispatch_fixture.Other.process",
            SOURCE,
        );
        let other_impl = node(
            "Method",
            "process",
            "dispatch_fixture.OtherImpl.process",
            SOURCE,
        );
        for target in [contract, sink] {
            s.edge(P, caller, target, "CALLS");
        }
        for (source, target) in [
            (alpha, contract),
            (beta, contract),
            (gamma, alpha),
            (mock, contract),
            (var, contract),
            (file, sink),
            (other_impl, other),
        ] {
            s.edge(P, source, target, "OVERRIDE");
        }
        run(&s);
    });
}
fn trace(s: &Server, mut args: Value) -> String {
    args["project"] = json!(P);
    args["function_name"] = json!("run_local");
    args["direction"] = json!("outbound");
    args["depth"] = json!(1);
    content(&s.call("trace_path", args))
}
fn implementations<'a>(data: &'a Value, name: &str) -> &'a [Value] {
    let possible = data["possible_callees"].as_array().unwrap();
    possible.iter().find(|v| v["contract"] == name).unwrap()["implementations"]
        .as_array()
        .unwrap()
}
fn parsed(s: &Server, args: Value) -> Value {
    serde_json::from_str(&trace(s, args)).unwrap()
}
#[test]
fn separate_calls() {
    fixture(|s| {
        let raw = trace(s, json!({"include_overrides":true,"format":"json"}));
        let data: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(data["callees_total"], 2);
        assert_eq!(data["possible_callees"].as_array().unwrap().len(), 2);
        let processors = implementations(&data, CONTRACT);
        for qn in [ALPHA, BETA] {
            assert!(processors.contains(&json!(qn)));
        }
        assert_eq!(implementations(&data, SINK), [json!(FILE)]);
        assert!(!raw.contains("dispatch_fixture.OtherImpl.process"));
        // SAFETY: the fixture owns the store and borrows only static names.
        unsafe {
            for (kind, count) in [(c"CALLS", 2), (c"OVERRIDE", 7)] {
                assert_eq!(
                    store_api::count_edges_by_type(
                        s.store(),
                        c"dispatch-fixture".as_ptr(),
                        kind.as_ptr()
                    ),
                    count
                );
            }
        }
        let default = trace(s, json!({"format":"json"}));
        assert!(!default.contains("possible_callees"));
        assert_eq!(
            default,
            trace(s, json!({"include_overrides":false,"format":"json"}))
        );
        assert!(!trace(s, json!({})).contains("possible_callees"));
    });
}
#[test]
fn hierarchy() {
    fixture(|s| {
        let data = parsed(s, json!({"include_overrides":true,"format":"json"}));
        let processors = implementations(&data, CONTRACT);
        assert!(processors.contains(&json!(GAMMA)));
        assert_eq!(processors.len(), 3);
    });
}
#[test]
fn filters() {
    fixture(|s| {
        let raw = trace(s, json!({"include_overrides":true,"format":"json"}));
        check(&raw, &[], &[MOCK, VAR]);
        let data = parsed(
            s,
            json!({"include_overrides":true,"include_tests":true,"format":"json"}),
        );
        let processors = implementations(&data, CONTRACT);
        assert!(processors.contains(&json!(MOCK)));
        assert!(!processors.contains(&json!(VAR)));
        assert_eq!(processors.len(), 4);
    });
}
#[test]
fn table() {
    fixture(|s| {
        let text = trace(s, json!({"include_overrides":true}));
        check(
            &text,
            &[
                "possible_callees: 4  (cols: contract implementation)\n",
                GAMMA,
                FILE,
            ],
            &["possible_callees: ["],
        );
    });
}
#[test]
fn page() {
    fixture(|s| {
        let mut args =
            json!({"include_overrides":true,"limit":1,"format":"json"});
        let first = parsed(s, args.clone());
        assert_eq!(first["possible_callees"].as_array().unwrap().len(), 1);
        implementations(&first, CONTRACT);
        assert!(!first.to_string().contains(FILE));
        args["cursor"] = json!(first["next_cursor"].as_str().unwrap());
        let second = parsed(s, args);
        assert_eq!(second["possible_callees"].as_array().unwrap().len(), 1);
        assert!(implementations(&second, SINK).contains(&json!(FILE)));
        assert!(!second.to_string().contains(ALPHA));
    });
}
#[test]
fn dispatch() {
    fixture(|s| {
        let mut contract = Node::default();
        // SAFETY: the store initializes the row, whose fields are freed after copying its ID.
        let target = unsafe {
            assert_eq!(
                store_api::find_node_by_qn(
                    s.store(),
                    c(P).as_ptr(),
                    c(CONTRACT).as_ptr(),
                    &mut contract
                ),
                0
            );
            let id = contract.id;
            crate::store_node_reads_ffi::cbm_node_free_fields(&mut contract);
            id
        };
        for (name, callee, lists) in [
            ("reset_local", "super().process", 0),
            ("build_local", "ProcessorFactory().process", 0),
            ("step_local", "self.process", 1),
        ] {
            let caller = s.node(
                P,
                "Function",
                name,
                &format!("dispatch_fixture.{name}"),
                SOURCE,
                1..=3,
            );
            s.insert_edge(
                P,
                caller,
                target,
                "CALLS",
                Some(&json!({"callee":callee}).to_string()),
            );
            let data=inner(&s.call("trace_path",json!({"project":P,"function_name":name,"direction":"outbound","depth":1,"include_overrides":true,"format":"json"})));
            assert_eq!(data["callees_total"], 1);
            assert_eq!(
                data["possible_callees"].as_array().unwrap().len(),
                lists
            );
        }
    });
}
#[test]
fn cursor_identity() {
    fixture(|s| {
        for value in [None, Some(false), Some(true)] {
            let mut args = json!({"limit":1,"format":"json"});
            if let Some(flag) = value {
                args["include_overrides"] = json!(flag);
            }
            let data = parsed(s, args);
            assert_eq!(
                data["next_cursor"]
                    .as_str()
                    .unwrap()
                    .contains(".6965863f18fa7040."),
                value != Some(true)
            );
        }
    });
}
#[test]
fn budget() {
    isolated(|root| {
        let p = "override-budget";
        let s = Server::embedded(p, root);
        let hub = s.node(
            p,
            "Function",
            "hub",
            "override_budget.hub",
            "src/hub.py",
            1..=3,
        );
        let base = s.node(
            p,
            "Method",
            "run",
            "override_budget.Base.run",
            "src/hub.py",
            1..=3,
        );
        s.edge(p, hub, base, "CALLS");
        for i in 0..60 {
            let qn = format!(
                "override_budget.implementations.with.a.rather.long.package.path.Impl{i:02}.run"
            );
            let id = s.node(p, "Method", "run", &qn, "src/impls.py", 1..=3);
            s.edge(p, id, base, "OVERRIDE");
        }
        for format in ["json", "tree"] {
            let text=content(&s.call("trace_path",json!({"project":p,"function_name":"hub","direction":"outbound","depth":1,"include_overrides":true,"max_output_tokens":300,"format":format})));
            check(&text, &[], &["Impl00.run", "output_budget_floor_exceeded"]);
            if format == "json" {
                let data: Value = serde_json::from_str(&text).unwrap();
                assert!(data.get("possible_callees").is_none());
                assert_eq!(data["possible_callees_omitted"], true);
                assert_eq!(data["has_more"], false);
                assert_eq!(data["truncation_reason"], "output_budget");
                grouped_row(&data["callees"], "run");
            } else {
                check(
                    &text,
                    &[
                        "possible_callees_omitted: true",
                        "has_more: false",
                        "override_budget.Base",
                    ],
                    &[],
                );
            }
        }
    });
}
