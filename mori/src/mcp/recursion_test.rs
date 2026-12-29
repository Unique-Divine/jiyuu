use super::*;
const TOOL: &str = "trace_path";
const YES: &str = r#"{"self_recursive":true,"recursive":true}"#;
const NO: &str = r#"{"self_recursive":false,"recursive":false}"#;

pub(super) fn symbol(
    s: &Server,
    project: &str,
    name: &str,
    qn: &str,
    file: &str,
    end: i32,
    props: &str,
) -> i64 {
    let label = if name == "visit" {
        c"Method"
    } else {
        c"Function"
    };
    let [project, name, qn, file, props] =
        [project, name, qn, file, props].map(c);
    let row = Node {
        project: project.as_ptr(),
        label: label.as_ptr(),
        name: name.as_ptr(),
        qualified_name: qn.as_ptr(),
        file_path: file.as_ptr(),
        start_line: 1,
        end_line: end,
        properties: props.as_ptr(),
        ..Node::default()
    };
    // SAFETY: all strings stay live while the store copies the node.
    let id = unsafe { cbm_store_upsert_node(s.store(), &row) };
    assert!(id > 0);
    id
}
fn fields(text: &str, format: &str, expected: &[(&str, &str)]) {
    for (key, value) in expected {
        let item = if format == "tree" {
            format!("{key}: {value}\n")
        } else if *value == "omitted" {
            format!(r#""{key}":"omitted""#)
        } else {
            format!(r#""{key}":{value}"#)
        };
        assert!(text.contains(&item), "missing {item} in {text}");
    }
}
#[test]
fn metadata() {
    isolated(|root| {
        let project = "recursion-proj";
        let s = Server::embedded(project, root);
        for (name, props, direct, any) in [
            ("countdown", YES, "true", "true"),
            ("visit", YES, "true", "true"),
            (
                "mutual",
                r#"{"self_recursive":false,"recursive":true}"#,
                "false",
                "true",
            ),
            ("leaf", NO, "false", "false"),
            ("legacy", "{}", "null", "null"),
            ("partial", r#"{"self_recursive":true}"#, "true", "null"),
            (
                "invalid",
                r#"{"self_recursive":"true","recursive":1}"#,
                "null",
                "null",
            ),
        ] {
            symbol(
                &s,
                project,
                name,
                &format!("{project}.{name}"),
                "recursion.ts",
                5,
                props,
            );
            for format in ["tree", "json"] {
                for (direction, total) in
                    [("outbound", "callees_total"), ("inbound", "callers_total")]
                {
                    let text=content(&s.call(TOOL,json!({"project":project,"function_name":name,"direction":direction,"format":format})));
                    fields(
                        &text,
                        format,
                        &[
                            ("self_recursive", direct),
                            ("recursive", any),
                            ("self_call_policy", "omitted"),
                            (total, "0"),
                        ],
                    );
                }
            }
        }
    });
}
#[test]
fn union() {
    isolated(|root| {
        let project = "recursion-union";
        let s = Server::embedded(project, root);
        let definition = |props| {
            symbol(
                &s,
                project,
                "countdown",
                "recursion-union.impl.countdown",
                "impl.ts",
                10,
                props,
            )
        };
        let stub = |props| {
            symbol(
                &s,
                project,
                "countdown",
                "recursion-union.stub.countdown",
                "stub.d.ts",
                1,
                props,
            )
        };
        let id = definition(NO);
        stub(YES);
        let leaf = symbol(
            &s,
            project,
            "leaf",
            "recursion-union.impl.leaf",
            "impl.ts",
            10,
            YES,
        );
        s.edge(project, id, leaf, "CALLS");
        for (implementation, declaration, expected) in [
            (NO, YES, "true"),
            (NO, "{}", "null"),
            (NO, NO, "false"),
            (YES, "{}", "true"),
        ] {
            definition(implementation);
            stub(declaration);
            for format in ["tree", "json"] {
                let text=content(&s.call(TOOL,json!({"project":project,"function_name":"countdown","direction":"outbound","format":format})));
                fields(
                    &text,
                    format,
                    &[
                        ("callees_total", "1"),
                        ("self_recursive", expected),
                        ("recursive", expected),
                    ],
                );
                assert!(text.contains(if format == "json" {
                    r#""leaf""#
                } else {
                    ".leaf"
                }));
            }
        }
        let text=content(&s.call(TOOL,json!({"project":project,"function_name":"countdown","edge_types":["IMPORTS"],"format":"json"})));
        check(&text, &[r#""self_recursive":true"#], &["self_call_policy"]);
    });
}
#[test]
fn budget_floor() {
    isolated(|root| {
        let project = "recursion-budget";
        let s = Server::embedded(project, root);
        let huge = "x".repeat(4095);
        let id = symbol(
            &s,
            project,
            "countdown",
            "recursion-budget.countdown",
            "recursion.ts",
            10,
            YES,
        );
        let dest = symbol(&s, project, &huge, &huge, "recursion.ts", 10, YES);
        s.edge(project, id, dest, "CALLS");
        for format in ["tree", "json"] {
            let text=content(&s.call(TOOL,json!({"project":project,"function_name":"countdown","direction":"outbound","format":format,"max_output_tokens":128})));
            check(&text, &["output_budget"], &[&huge]);
            fields(
                &text,
                format,
                &[
                    ("self_recursive", "true"),
                    ("recursive", "true"),
                    ("self_call_policy", "omitted"),
                ],
            );
        }
    });
}
