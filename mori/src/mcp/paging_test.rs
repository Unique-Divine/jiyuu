use super::*;
const TOOL: &str = "trace_path";

fn next(text: &str) -> Option<&str> {
    text.split_once("next: ")
        .and_then(|(_, v)| v.lines().next())
}
#[test]
fn exactly_once() {
    isolated(|root| {
        let project = "pageproj";
        let s = Server::embedded(project, root);
        let hub =
            s.node(project, "Function", "hub", "pageproj.h.hub", "h.c", 1..=9);
        for i in 0..12 {
            let id = s.node(
                project,
                "Function",
                &format!("c{i:02}"),
                &format!("pageproj.m.c{i:02}"),
                "m.c",
                1..=3,
            );
            s.edge(project, hub, id, "CALLS");
        }
        let call = |id: i32, args: &Value| {
            content(&s.reply(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"trace_call_path","arguments":args}}).to_string()))
        };
        let mut args = json!({"project":project,"function_name":"hub","direction":"outbound","limit":5});
        let mut pages = Vec::new();
        for i in 0..3 {
            let text = call(80, &args);
            assert!(text.contains("callees_total: 12"));
            if i < 2 {
                let cursor = next(&text).unwrap();
                assert!(cursor.len() < 192);
                args["cursor"] = json!(cursor);
            } else {
                assert!(!text.contains("next: "));
            }
            pages.push(text);
        }
        for i in 0..12 {
            let qn = format!("pageproj.m.c{i:02} 1\n");
            assert_eq!(
                pages.iter().filter(|page| page.contains(&qn)).count(),
                1
            );
        }
        let cursor = next(&pages[0]).unwrap();
        args["cursor"] = json!(cursor);
        let mut changed = args.clone();
        changed["depth"] = json!(2);
        assert!(call(81, &changed).contains("cursor_params_mismatch"));
        let mut wrong_leg = cursor.to_owned();
        assert_eq!(wrong_leg.as_bytes()[3], b'o');
        wrong_leg.replace_range(3..4, "i");
        let prefix = cursor.rsplit_once('.').unwrap().0;
        for (id, invalid) in [
            (83, format!("{cursor}junk")),
            (84, wrong_leg),
            (85, format!("{prefix}.{}", i64::MAX)),
        ] {
            changed = args.clone();
            changed["cursor"] = json!(invalid);
            assert!(call(id, &changed).contains("invalid_cursor"));
        }
        upsert(s.store(), project, root);
        assert!(call(82, &args).contains("stale_cursor"));
    });
}
#[test]
fn filters_before_window() {
    isolated(|root| {
        let project = "trace-visible-page";
        let s = Server::embedded(project, root);
        let [hub, hidden, callee, caller] = [
            ("hub", "src/hub.c"),
            ("hidden_test", "tests/hidden_test.c"),
            ("visible_callee", "src/callee.c"),
            ("visible_caller", "src/caller.c"),
        ]
        .map(|(name, file)| {
            s.node(
                project,
                "Function",
                name,
                &format!("{project}.{name}"),
                file,
                1..=3,
            )
        });
        for (from, to) in [(hub, hidden), (hub, callee), (caller, hub)] {
            s.edge(project, from, to, "CALLS");
        }
        let mut args = json!({"project":project,"function_name":"hub","direction":"both","depth":1000,"limit":1,"edge_types":["CALLS"],"format":"json"});
        let first = content(&s.call(TOOL, args.clone()));
        check(
            &first,
            &["visible_callee"],
            &["hidden_test", "visible_caller"],
        );
        let data: Value = serde_json::from_str(&first).unwrap();
        args["cursor"] = json!(data["next_cursor"].as_str().unwrap());
        let mut changed = args.clone();
        changed["edge_types"] = json!(["IMPORTS"]);
        assert!(
            content(&s.call(TOOL, changed)).contains("cursor_params_mismatch")
        );
        check(
            &content(&s.call(TOOL, args)),
            &["visible_caller"],
            &["visible_callee", "next_cursor"],
        );
    });
}

fn coverage(s: &Server, project: &str) {
    use crate::store_coverage_ffi::{Meta, Row};
    unsafe extern "C" {
        fn cbm_store_coverage_replace_ex(
            s: Handle,
            p: Text,
            rows: *const Row,
            n: i32,
            meta: *const Meta,
        ) -> i32;
    }
    let meta = Meta {
        fields: [
            null(),
            c"fixture".as_ptr(),
            c"full".as_ptr(),
            c"2026-09-24T00:00:00Z".as_ptr(),
            c"complete".as_ptr(),
        ],
        version: 5,
        hashes: true,
        unresolved: true,
        ..Meta::default()
    };
    // SAFETY: the metadata is borrowed during the call, with zero rows.
    assert_eq!(
        unsafe {
            cbm_store_coverage_replace_ex(
                s.store(),
                c(project).as_ptr(),
                null(),
                0,
                &meta,
            )
        },
        0
    );
}
#[test]
fn whole_identifiers() {
    isolated(|root| {
        let project = "trace-byte-budget";
        let s = Server::embedded(project, root);
        coverage(&s, project);
        let hub = s.node(
            project,
            "Function",
            "hub",
            "trace-byte-budget.hub",
            "src/hub.c",
            1..=3,
        );
        let prefix = "p".repeat(7000);
        let qn = format!("{prefix}.leaf");
        let leaf = s.node(project, "Function", "leaf", &qn, "src/leaf.c", 4..=6);
        s.edge(project, hub, leaf, "CALLS");
        let mut args = json!({"project":project,"function_name":"hub","direction":"outbound","max_output_tokens":10000});
        check(
            &content(&s.call(TOOL, args.clone())),
            &[&qn, "(cols: qn hop)"],
            &["qn = group prefix"],
        );
        args["format"] = json!("json");
        let data = inner(&s.call(TOOL, args.clone()));
        let group = &data["callees"]["groups"][0];
        assert_eq!(
            format!(
                "{}.{}",
                group["qn_prefix"].as_str().unwrap(),
                group["rows"][0][0].as_str().unwrap()
            ),
            qn
        );
        args["max_output_tokens"] = json!(128);
        for format in ["tree", "json"] {
            args["format"] = json!(format);
            let text = content(&s.call(TOOL, args.clone()));
            assert!(text.len() <= 512);
            assert!(!text.contains(&prefix));
            if format == "json" {
                let floor: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(floor["callees_total"], 1);
                assert_eq!(floor["callees_total_relation"], "eq");
                for field in [
                    "has_more",
                    "continuation_requires_higher_budget",
                    "output_budget_floor_exceeded",
                ] {
                    assert_eq!(floor[field], true);
                }
                assert!(floor.get("next_cursor").is_none());
            } else {
                check(
                    &text,
                    &[
                        "callees_total: 1",
                        "callees_total_relation: eq",
                        "has_more: true",
                        "continuation_requires_higher_budget: true",
                        "output_budget_floor_exceeded: true",
                    ],
                    &["next: "],
                );
            }
        }
    });
}
#[test]
fn budget_increase() {
    isolated(|root| {
        let project = "trace-budget-cursor";
        let s = Server::embedded(project, root);
        let hub = super::recursion_test::symbol(
            &s,
            project,
            "hub",
            "trace-budget-cursor.hub",
            "src/hub.c",
            2,
            r#"{"self_recursive":true,"recursive":true}"#,
        );
        let short = s.node(
            project,
            "Function",
            "short_row",
            "trace-budget-cursor.short_row",
            "src/short.c",
            3..=4,
        );
        let qn = format!("{}.long_row", "q".repeat(3000));
        let long =
            s.node(project, "Function", "long_row", &qn, "src/long.c", 5..=6);
        assert!(long > short && short > hub);
        for id in [short, long] {
            s.edge(project, hub, id, "CALLS");
        }
        let page = |budget: i32, cursor: Option<&str>| {
            let mut args = json!({"project":project,"function_name":"hub","direction":"outbound","limit":1,"max_output_tokens":budget,"format":"json"});
            if let Some(c) = cursor {
                args["cursor"] = json!(c);
            }
            let text = content(&s.call(TOOL, args));
            check(
                &text,
                &[
                    r#""self_recursive":true"#,
                    r#""recursive":true"#,
                    r#""self_call_policy":"omitted""#,
                ],
                &["cursor_params_mismatch"],
            );
            serde_json::from_str::<Value>(&text).unwrap()
        };
        let first = page(256, None);
        assert!(first.to_string().contains("short_row"));
        let cursor = Some(first["next_cursor"].as_str().unwrap());
        let floor = page(128, cursor);
        assert!(!floor.to_string().contains(&qn));
        assert_eq!(floor["continuation_requires_higher_budget"], true);
        assert!(floor.get("next_cursor").is_none());
        let last = page(2000, cursor);
        assert!(!last.to_string().contains("short_row"));
        let (prefix, _) = grouped_row(&last["callees"], "long_row");
        assert_eq!(format!("{}.long_row", prefix.as_str().unwrap()), qn);
    });
}
#[test]
fn optional_args() {
    isolated(|root| {
        let project = "trace-args-budget";
        let s = Server::embedded(project, root);
        let caller = s.node(
            project,
            "Function",
            "caller",
            "trace-args-budget.caller",
            "src/caller.c",
            1..=3,
        );
        let callee = s.node(
            project,
            "Function",
            "callee",
            "trace-args-budget.callee",
            "src/callee.c",
            4..=6,
        );
        let properties = json!({"args":["x".repeat(40000)]}).to_string();
        s.insert_edge(project, caller, callee, "CALLS", Some(&properties));
        for i in 0..20 {
            let name = format!("extra_{i}");
            let id = s.node(
                project,
                "Function",
                &name,
                &format!("{project}.{name}"),
                "src/extra.c",
                10 + i..=11 + i,
            );
            s.edge(project, caller, id, "CALLS");
        }
        let text=content(&s.call(TOOL,json!({"project":project,"function_name":"caller","direction":"outbound","mode":"data_flow","risk_labels":true,"include_evidence":true,"max_output_tokens":256,"format":"json"})));
        assert!(text.len() <= 1024);
        check(
            &text,
            &[project, "optional_fields_omitted"],
            &["xxxxxxxxxxxxxxxx"],
        );
        let data: Value = serde_json::from_str(&text).unwrap();
        grouped_row(&data["callees"], "callee");
        assert_eq!(
            data["has_more"].as_bool().unwrap(),
            data.get("next_cursor").is_some()
        );
        assert_eq!(
            data["omitted_optional_fields"],
            json!(["risk", "args", "strategy", "confidence"])
        );
    });
}

unsafe extern "C" {
    pub(super) fn cbm_store_begin_bulk(s: Handle) -> i32;
    pub(super) fn cbm_store_end_bulk(s: Handle) -> i32;
    pub(super) fn cbm_store_begin(s: Handle) -> i32;
    pub(super) fn cbm_store_commit(s: Handle) -> i32;
}
#[test]
fn saturation() {
    isolated(|root| {
        let project = "trace-engine-cap";
        let s = Server::embedded(project, root);
        coverage(&s, project);
        let hub = s.node(
            project,
            "Function",
            "hub",
            "trace-engine-cap.hub",
            "src/hub.c",
            1..=3,
        );
        // SAFETY: all inserts use the same fixture-owned connection.
        unsafe {
            assert_eq!(cbm_store_begin_bulk(s.store()), 0);
            assert_eq!(cbm_store_begin(s.store()), 0);
        }
        for i in 0..5001 {
            let name = format!("callee_{i:04}");
            let qn = if i == 0 {
                format!("{}.{name}", "q".repeat(7000))
            } else {
                format!("{project}.{name}")
            };
            let id = s.node(
                project,
                "Function",
                &name,
                &qn,
                "src/callees.c",
                i + 1..=i + 2,
            );
            s.edge(project, hub, id, "CALLS");
        }
        // SAFETY: finish the bulk transaction before querying the same store.
        unsafe {
            assert_eq!(cbm_store_commit(s.store()), 0);
            assert_eq!(cbm_store_end_bulk(s.store()), 0);
        }
        for budget in [100000, 128] {
            let text=content(&s.call(TOOL,json!({"project":project,"function_name":"hub","direction":"outbound","depth":1,"limit":5000,"max_output_tokens":budget,"format":"json"})));
            let data: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(data["callees_total"], 5000);
            assert_eq!(data["callees_total_relation"], "gte");
            assert!(data.get("next_cursor").is_none());
            if budget == 128 {
                assert!(text.len() <= 512);
                for field in [
                    "has_more",
                    "continuation_requires_higher_budget",
                    "output_budget_floor_exceeded",
                ] {
                    assert_eq!(data[field], true);
                }
            } else {
                assert_eq!(data["engine_saturated"], true);
                assert_eq!(data["truncated"], true);
                assert_eq!(data["truncation_reason"], "engine_limit");
                assert_eq!(data["has_more"], false);
            }
        }
    });
}
#[test]
fn truncated_cursor() {
    isolated(|root| {
        let p = "cursor-leg";
        let s = Server::embedded(p, root);
        let hub = s.node(p, "Function", "hub", "cursor-leg.h.hub", "h.c", 1..=9);
        let leaf =
            s.node(p, "Function", "leaf", "cursor-leg.m.leaf", "m.c", 1..=3);
        s.edge(p, hub, leaf, "CALLS");
        for token in ["c1.o", "c1.i"] {
            let reply=s.call("trace_call_path",json!({"project":p,"function_name":"hub","direction":"outbound","limit":5,"cursor":token}));
            assert!(content(&reply).contains("invalid_cursor"));
        }
    });
}
