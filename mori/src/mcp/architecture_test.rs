use super::*;
const TOOL: &str = "get_architecture";

fn rpc(s: &Server, id: i32, args: Value) -> String {
    let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":TOOL,"arguments":args}});
    s.reply(&req.to_string())
}

#[test]
fn cycles() {
    isolated(|dir| {
        let p = "cycproj";
        let s = Server::embedded(p, dir);
        let long = format!("cycproj.m.{}.A", "x".repeat(2500));
        let ids: Vec<_> = ["A", "B", "C", "D", "E"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| {
                let qn = format!("{p}.m.{name}");
                let start = i as i32 + 1;
                s.node(
                    p,
                    "Function",
                    name,
                    if i == 0 { &long } else { &qn },
                    "m.c",
                    start..=start + 1,
                )
            })
            .collect();
        for (from, to) in [(0, 1), (1, 2), (2, 0), (3, 4)] {
            s.edge(p, ids[from], ids[to], "CALLS");
        }
        let tree =
            content(&rpc(&s, 71, json!({"project":p,"aspects":["cycles"]})));
        check(
            &tree,
            &["cycles: 1", &long, "cycproj.m.B", "cycproj.m.C"],
            &["cycproj.m.D"],
        );
        let text = content(&rpc(
            &s,
            711,
            json!({"project":p,"aspects":["cycles"],"format":"json"}),
        ));
        let v: Value = serde_json::from_str(&text).unwrap();
        assert!(
            v["cycles"][0]["members"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m == &long)
        );
        assert!(
            !content(&rpc(&s, 72, json!({"project":p}))).contains("cycles:")
        );
    });
}
#[test]
fn empty() {
    isolated(|_| {
        let r = rpc(&Server::new(), 24, json!({"project":"nonexistent"}));
        assert!(r.contains("not found") || r.contains("not indexed"), "{r}");
    });
}

#[test]
fn evidence_validation() {
    isolated(|dir| {
        let p = "arch-flag";
        let s = Server::embedded(p, dir);
        for mut args in [
            json!({"project":p}),
            json!({"project":p,"aspects":["system_structure"]}),
        ] {
            for flag in [
                json!("true"),
                json!(1),
                json!(0),
                Value::Null,
                json!([]),
                json!({}),
            ] {
                args["include_behavior_evidence"] = flag;
                error(
                    &s.call(TOOL, args.clone()),
                    "include_behavior_evidence must be a boolean",
                );
            }
        }
        error(
            &s.call(TOOL, json!({"project":p,"include_behavior_evidence":true})),
            "requires aspects",
        );
        assert_eq!(
            s.call(TOOL, json!({"project":p})),
            s.call(TOOL, json!({"project":p,"include_behavior_evidence":false}))
        );
    });
}

fn function(
    s: &Server,
    p: &str,
    name: &str,
    qn: &str,
    file: &str,
    end: i32,
    props: &CStr,
) -> i64 {
    let [project, name, qualified, file] = [p, name, qn, file].map(c);
    let node = Node {
        project: project.as_ptr(),
        name: name.as_ptr(),
        qualified_name: qualified.as_ptr(),
        file_path: file.as_ptr(),
        label: c"Function".as_ptr(),
        start_line: 1,
        end_line: end,
        properties: props.as_ptr(),
        ..Node::default()
    };
    // SAFETY: all strings remain valid until the store copies this node.
    let id = unsafe { cbm_store_upsert_node(s.store(), &node) };
    assert!(id > 0);
    id
}

#[test]
fn evidence_cache() {
    isolated(|cache| {
        let p = "arch-evidence-cache";
        // SAFETY: the project name lives through construction. Server owns the returned handle.
        let raw = unsafe { cbm_mcp_server_new(c(p).as_ptr()) };
        assert!(!raw.is_null());
        let s = Server(raw, Box::default());
        upsert(s.store(), p, cache);
        let props = cr#"{"return_type":"EvidenceCacheSentinel"}"#;
        let entry = function(
            &s,
            p,
            "entry",
            "arch-evidence-cache.entry",
            "src/entry.c",
            5,
            props,
        );
        let target = function(
            &s,
            p,
            "target",
            "arch-evidence-cache.target",
            "src/target.c",
            3,
            props,
        );
        s.insert_edge(p, entry, target, "CALLS", Some(r#"{"line":2}"#));
        let mut results = Vec::new();
        for flag in [None, Some(true), Some(false), Some(true)] {
            let mut args = json!({"project":p,"aspects":["system_structure"],"entry_node_id":entry});
            if let Some(enabled) = flag {
                args["include_behavior_evidence"] = json!(enabled);
            }
            let deadline =
                std::time::Instant::now() + std::time::Duration::from_secs(10);
            let text = loop {
                let text = content(&s.call(TOOL, args.clone()));
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["status"] != "pending" {
                    assert_eq!(v["status"], "ready");
                    break text;
                }
                assert!(std::time::Instant::now() < deadline, "{text}");
                std::thread::yield_now();
            };
            for key in ["EvidenceCacheSentinel", r#""return_type""#] {
                assert_eq!(text.contains(key), flag == Some(true), "{text}");
            }
            results.push(text);
        }
        assert_eq!(results[0], results[2]);
        assert_eq!(results[1], results[3]);
    });
}

fn main_node(s: &Server, p: &str) {
    function(
        s,
        p,
        "main",
        &format!("{p}.cmd.main"),
        "cmd/main.go",
        3,
        cr#"{"is_entry_point":true}"#,
    );
}
#[test]
fn sections() {
    isolated(|dir| {
        let p = "arch-test";
        let s = Server::embedded(p, dir);
        main_node(&s, p);
        check(
            &content(&rpc(&s, 91, json!({"project":p,"aspects":["all"]}))),
            &["entry_points:", "main"],
            &[],
        );
    });
}
#[test]
fn overview() {
    isolated(|dir| {
        let p = "arch560";
        let s = Server::embedded(p, dir);
        main_node(&s, p);
        s.node(
            p,
            "File",
            "main.go",
            "arch560.cmd.main.go",
            "cmd/main.go",
            0..=0,
        );
        check(
            &content(&rpc(&s, 560, json!({"project":p,"aspects":["all"]}))),
            &["entry_points:", "file_tree:"],
            &[],
        );
        check(
            &content(&rpc(&s, 561, json!({"project":p,"aspects":["overview"]}))),
            &["entry_points:", "node_labels:"],
            &["file_tree:"],
        );
    });
}
#[test]
fn unknown_aspect() {
    isolated(|dir| {
        let p = "arch560v";
        let s = Server::embedded(p, dir);
        let r = rpc(&s, 562, json!({"project":p,"aspects":["bogus_aspect"]}));
        error(&r, "Unknown aspect 'bogus_aspect'");
        check(&r, &["overview", "file_tree"], &[]);
    });
}
#[test]
fn alias() {
    isolated(|dir| {
        let p = "alias640";
        let s = Server::embedded(p, dir);
        main_node(&s, p);
        check(
            &content(&rpc(&s, 640, json!({"project_name":p,"aspects":["all"]}))),
            &["entry_points:"],
            &["project not found"],
        );
    });
}
#[test]
fn scope() {
    isolated(|dir| {
        let p = "arch-path";
        let s = Server::embedded(p, dir);
        for (label, name, qn, file) in [
            (
                "Package",
                "Django",
                "arch-path.Django",
                "vendor/django/__init__.py",
            ),
            ("Package", "hoa", "arch-path.hoa", "apps/hoa/main.go"),
            (
                "File",
                "main.go",
                "arch-path.apps.hoa.main.go",
                "apps/hoa/main.go",
            ),
            ("File", "other.go", "arch-path.other.go", "lib/other.go"),
        ] {
            s.node(p, label, name, qn, file, 0..=0);
        }
        let root =
            content(&rpc(&s, 92, json!({"project":p,"aspects":["packages"]})));
        assert!(root.contains("Django"));
        let scoped = content(&rpc(
            &s,
            93,
            json!({"project":p,"path":"apps/hoa","aspects":["packages"]}),
        ));
        check(
            &scoped,
            &["root_total_nodes", "scoped_total_nodes", "path: ", "hoa"],
            &["Django"],
        );
        let count = |key: &str| {
            scoped
                .split_once(key)
                .unwrap()
                .1
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<usize>()
                .unwrap()
        };
        let local = count("scoped_total_nodes: ");
        assert!(count("root_total_nodes: ") > local && local > 0);
    });
}
