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
fn node_id(s: &Server, qn: &str) -> i64 {
    let mut node = Node::default();
    // SAFETY: the store initializes the row, whose fields are freed after copying its ID.
    unsafe {
        assert_eq!(
            store_api::find_node_by_qn(
                s.store(),
                c(P).as_ptr(),
                c(qn).as_ptr(),
                &mut node
            ),
            0
        );
        let id = node.id;
        crate::store_node_reads_ffi::cbm_node_free_fields(&mut node);
        id
    }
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
        let target = node_id(s, CONTRACT);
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

fn inbound(s: &Server, name: &str, mut args: Value) -> String {
    args["project"] = json!(P);
    args["function_name"] = json!(name);
    args["direction"] = json!("inbound");
    content(&s.call("trace_path", args))
}
#[test]
fn callers_through_a_contract() {
    fixture(|s| {
        let data = |name, args| -> Value {
            serde_json::from_str(&inbound(s, name, args)).unwrap()
        };
        let json = json!({"format":"json"});
        // Only the contract has a CALLS edge. GAMMA overrides it over ALPHA.
        for name in [ALPHA, GAMMA] {
            let data = data(name, json.clone());
            assert_eq!(data["callers_total"], 0);
            assert_eq!(
                data["possible_callers"],
                json!([{"implementation":name,"contract":CONTRACT,
                    "callers":["dispatch_fixture.run_local"]}])
            );
        }
        let text = inbound(s, ALPHA, json!({}));
        check(
            &text,
            &["possible_callers: 1  (cols: caller contract implementation)\n"],
            &[],
        );
        // Several rows of a page can share one contract.
        let qn = "dispatch_fixture.helper";
        let helper = s.node(P, "Function", "helper", qn, SOURCE, 1..=3);
        for name in [ALPHA, BETA, GAMMA] {
            s.edge(P, node_id(s, name), helper, "CALLS");
        }
        let all = data("helper", json.clone());
        let groups = all["possible_callers"].as_array().unwrap();
        for name in [ALPHA, BETA, GAMMA] {
            let group = groups
                .iter()
                .find(|group| group["implementation"] == name)
                .unwrap();
            assert_eq!(group["contract"], CONTRACT);
            assert_eq!(group["callers"], json!(["dispatch_fixture.run_local"]));
        }
        // The callers of a contract are certain.
        let contract = data(CONTRACT, json);
        assert_eq!(contract["callers_total"], 1);
        assert!(contract.get("possible_callers").is_none());
    });
}
#[test]
fn callers_that_run_the_contract_itself() {
    fixture(|s| {
        let id = |qn: &str| node_id(s, qn);
        let node = |name: &str, file| {
            let qn = format!("dispatch_fixture.{name}");
            s.node(P, "Function", name, &qn, file, 1..=3)
        };
        let [typed, dispatched] =
            ["lsp_type_dispatch", "lsp_interface_dispatch"];
        for (name, file, callee, strategy) in [
            ("reset_local", SOURCE, "super().process", typed),
            ("class_local", SOURCE, "Local.process", typed),
            ("global_local", SOURCE, "Local.process", dispatched),
            ("step_local", SOURCE, "self.process", typed),
            ("test_step", "tests/test_step.py", "self.process", typed),
        ] {
            let callee =
                json!({"callee":callee,"strategy":strategy}).to_string();
            s.insert_edge(
                P,
                node(name, file),
                id(CONTRACT),
                "CALLS",
                Some(&callee),
            );
        }
        // A row between the traced function and the contract.
        s.edge(P, id(ALPHA), node("helper", SOURCE), "CALLS");
        for name in [ALPHA, "helper"] {
            let text = inbound(s, name, json!({"format":"json"}));
            check(
                &text,
                &["step_local", "run_local", "global_local"],
                &["reset_local", "class_local", "test_step"],
            );
        }
        let args = json!({"format":"json","include_tests":true});
        check(&inbound(s, ALPHA, args), &["test_step"], &["reset_local"]);
    });
}
/// The text of some calls does not tell whether they can run an override.
#[test]
fn unclear_callers() {
    let typed = "lsp_type_dispatch";
    for (callee, strategy, file, incomplete) in [
        ("process", typed, SOURCE, true),
        ("b->process", typed, SOURCE, true),
        ("LOCAL.process", typed, SOURCE, true),
        ("process", typed, "tests/test_step.py", false),
        ("Local.process", "lsp_static_call", SOURCE, false),
        ("super.process", "lsp_super_dispatch", SOURCE, false),
        ("s.Base::process", typed, SOURCE, false),
    ] {
        fixture(|s| {
            let qn = "dispatch_fixture.all_local";
            let caller = s.node(P, "Function", "all_local", qn, file, 1..=3);
            let call = json!({"callee":callee,"strategy":strategy}).to_string();
            let contract = node_id(s, CONTRACT);
            s.insert_edge(P, caller, contract, "CALLS", Some(&call));
            let data: Value = serde_json::from_str(&inbound(
                s,
                ALPHA,
                json!({"format":"json"}),
            ))
            .unwrap();
            let flag = data.get("possible_callers_incomplete");
            assert_eq!(flag.is_some(), incomplete, "{callee} {strategy}");
        });
    }
}
#[test]
fn caller_pages() {
    fixture(|s| {
        for name in ["first", "second"] {
            let qn = format!("dispatch_fixture.{name}");
            let caller = s.node(P, "Function", name, &qn, SOURCE, 1..=3);
            s.edge(P, caller, node_id(s, ALPHA), "CALLS");
        }
        // ALPHA also passes the call on to another implementation.
        s.edge(P, node_id(s, ALPHA), node_id(s, CONTRACT), "CALLS");
        let mut args = json!({"format":"json","limit":1});
        let page = |args: &Value| -> Value {
            serde_json::from_str(&inbound(s, ALPHA, args.clone())).unwrap()
        };
        let first = page(&args);
        assert_eq!(first["callers_total"], 2);
        assert_eq!(
            first["possible_callers"],
            json!([{"implementation":ALPHA,"contract":CONTRACT,
                "callers":["dispatch_fixture.run_local"]}])
        );
        args["cursor"] = first["next_cursor"].clone();
        let second = page(&args);
        assert_eq!(second["callers_total"], 2);
        assert!(second.get("possible_callers").is_none());
        // A variable is no method, and another direction has no callers.
        check(&inbound(s, VAR, json!({})), &[], &["possible_callers"]);
        let outbound =
            json!({"project":P,"function_name":ALPHA,"direction":"outbound"});
        let text = content(&s.call("trace_path", outbound));
        check(&text, &[], &["possible_callers"]);
    });
}
#[test]
fn caller_budget() {
    fixture(|s| {
        for i in 0..60 {
            let name = format!("a_rather_long_name_of_a_caller_{i:02}");
            let qn = format!("dispatch_fixture.{name}");
            let caller = s.node(P, "Function", &name, &qn, SOURCE, 1..=3);
            s.edge(P, caller, node_id(s, CONTRACT), "CALLS");
        }
        let args = json!({"format":"json","max_output_tokens":300});
        let data: Value =
            serde_json::from_str(&inbound(s, ALPHA, args)).unwrap();
        assert!(data.get("possible_callers").is_none());
        assert_eq!(data["possible_callers_omitted"], true);
        assert_eq!(data["possible_callers_total"], 61);
        let text = inbound(s, ALPHA, json!({"max_output_tokens":300}));
        check(&text, &["raise max_output_tokens"], &["5000-edge"]);
        assert!(data.get("possible_callees_omitted").is_none());
        assert_eq!(data["truncation_reason"], "output_budget");
    });
}
