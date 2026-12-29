use super::{
    changes_base_test::{commit, git},
    changes_seed_test::{source, walk},
    *,
};

fn row<'a>(r: &'a Value, name: &str) -> Option<&'a Value> {
    let suffix = format!(".{name}");
    r["impacted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["qn"].as_str().unwrap().ends_with(&suffix))
}

#[test]
fn paused_scope() {
    walk(|w| {
        assert!(w.text(json!({"scope":"tests"})).contains("not available"))
    });
}

#[test]
fn fixpoint() {
    walk(|w| {
        let plain = w.text(json!({"format":"json"}));
        assert_eq!(
            plain,
            w.text(json!({"format":"json","fixpoint":false,"via":false}))
        );
        let r: Value = serde_json::from_str(&plain).unwrap();
        assert_eq!(r["impacted_total"], 2);
        assert!(row(&r, "mid2").is_some());
        assert!(row(&r, "mid3").is_none());
        assert!(r.get("fixpoint").is_none());
        assert!(r.get("edge_types").is_none());
        let fixed = w.data(json!({"fixpoint":true}));
        assert_eq!(fixed["impacted_total"], 4);
        assert_eq!(fixed["impacted_total_relation"], "eq");
        assert_eq!(fixed["fixpoint"], true);
        assert_eq!(fixed["edge_types"], json!(["CALLS"]));
        let top = row(&fixed, "top").unwrap();
        assert_eq!(top["hop"], 4);
        assert!(row(&fixed, "leaf").is_none());
        assert!(row(&fixed, "holder").is_none());
        assert!(top.get("via_qn").is_none());
        assert_eq!(
            w.data(json!({"fixpoint":true,"depth":1}))["impacted_total"],
            4
        );
        let bounded = w.data(json!({"edge_types":["CALLS"],"depth":3}));
        assert_eq!(bounded["impacted_total"], 3);
        assert_ne!(bounded["fixpoint"], true);
        assert!(row(&bounded, "mid3").is_some());
        assert!(row(&bounded, "top").is_none());
    });
}

#[test]
fn references() {
    walk(|w| {
        let calls = w.data(json!({"edge_types":["CALLS"]}));
        let both = w.data(json!({"edge_types":["CALLS","CALL_REFERENCE"]}));
        assert!(row(&calls, "holder").is_none());
        assert_eq!(row(&both, "holder").unwrap()["hop"], 1);
        assert!(row(&both, "mid1").is_some());
        assert_eq!(both["edge_types"].as_array().unwrap().len(), 2);
    });
}

#[test]
fn via() {
    walk(|w| {
        let r=w.data(json!({"via":true,"fixpoint":true,"edge_types":["CALLS","CALL_REFERENCE"]}));
        let mid1 = row(&r, "mid1").unwrap();
        let mid2 = row(&r, "mid2").unwrap();
        let holder = row(&r, "holder").unwrap();
        assert!(mid1["via_qn"].as_str().unwrap().contains(".leaf"));
        assert_eq!(mid1["via_edge"], "CALLS");
        assert_eq!(mid2["via_qn"], mid1["qn"]);
        assert_eq!(mid2["via_edge"], "CALLS");
        assert_eq!(holder["via_qn"], mid1["via_qn"]);
        assert_eq!(holder["via_edge"], "CALL_REFERENCE");
        check(&w.text(json!({"via":true})), &["via_qn", "via_edge"], &[]);
        assert!(!w.text(json!({})).contains("via_qn"));
    });
}

#[test]
fn misuse() {
    walk(|w| {
        for (args, reason) in [
            (json!({"edge_types":["CALL"]}), "unknown edge type \"CALL\""),
            (json!({"edge_types":["CALL"]}), "CALLS"),
            (json!({"edge_types":[]}), "edge_types must be"),
            (json!({"edge_types":"CALLS"}), "edge_types must be"),
            (json!({"edge_types":["CALLS",7]}), "edge_types must be"),
            (json!({"edge_types":["CALLS","CALLS"]}), "listed twice"),
            (json!({"fixpoint":"yes"}), "fixpoint must be true or false"),
            (json!({"via":1}), "via must be true or false"),
            (
                json!({"fixpoint":true,"direction":"outbound"}),
                "direction \"inbound\"",
            ),
            (
                json!({"via":true,"direction":"both"}),
                "direction \"inbound\"",
            ),
            (
                json!({"edge_types":["CALLS"],"direction":"outbound"}),
                "direction \"inbound\"",
            ),
        ] {
            let r = w.reply(args);
            error(&r, "");
            assert!(content(&r).contains(reason), "{r}");
        }
    });
}

#[test]
fn cursor() {
    walk(|w| {
        let first = w.data(json!({"fixpoint":true,"limit":1}));
        let token = first["impacted_next_cursor"].as_str().unwrap();
        let next =
            w.data(json!({"fixpoint":true,"limit":1,"impact_cursor":token}));
        assert_eq!(next["impacted_total"], 4);
        assert_eq!(row(&next, "mid2").unwrap()["hop"], 2);
        for mut args in [
            json!({"limit":1}),
            json!({"limit":1,"fixpoint":true,"via":true}),
            json!({"limit":1,"fixpoint":true,"edge_types":["CALL_REFERENCE"]}),
        ] {
            args["impact_cursor"] = json!(token);
            args["format"] = json!("json");
            assert!(w.text(args).contains("cursor_params_mismatch"));
        }
    });
}

#[test]
fn golden() {
    isolated(|_| {
        let dir = TempDir::new();
        let repo = &dir.0;
        fs::write(repo.join("mod.py"), source(1)).unwrap();
        git(repo, &["-c", "init.defaultBranch=main", "init", "-q"]);
        git(repo, &["add", "-A"]);
        commit(repo);
        fs::write(repo.join("mod.py"), source(11)).unwrap();
        let p = "detect-golden";
        let s = Server::embedded(p, repo);
        let ids = [
            ("leaf", 1, 3),
            ("mid1", 6, 7),
            ("mid2", 10, 11),
            ("mid3", 14, 15),
            ("top", 18, 19),
        ]
        .map(|(name, start, end)| {
            s.node(
                p,
                "Function",
                name,
                &format!("{p}.mod.{name}"),
                "mod.py",
                start..=end,
            )
        });
        for pair in ids.windows(2) {
            s.edge(p, pair[1], pair[0], "CALLS");
        }
        let head = super::status_test::git(repo, &["rev-parse", "HEAD"]);
        assert_eq!(head.len(), 40);
        let render = |args| {
            content(&s.call("detect_changes", args))
                .replace(&head, &"#".repeat(40))
        };
        assert_eq!(render(json!({"project":p,"base_branch":"HEAD"})), TREE);
        assert_eq!(
            render(json!({"project":p,"base_branch":"HEAD","format":"json"})),
            JSON
        );
    });
}

const TREE: &str = r"base: HEAD
merge_base: ########################################
direction: inbound
changed_total: 1
changed_returned: 1
changed_has_more: false
changed_files: 1  (cols: path)
  mod.py
seed_symbols: 1
impacted_total: 2
impacted_total_relation: eq
impacted_shown: 2
impacted: 2  (cols: qn label file hop)
  detect-golden.mod.mid1 Function mod.py 1
  detect-golden.mod.mid2 Function mod.py 2
impacted_has_more: false
module_total: 1
module_total_relation: eq
module_returned: 1
module_has_more: false
impacted_modules: 1  (cols: module count)
  mod.py 2
";

const JSON: &str = "{\"base\":\"HEAD\",\"merge_base\":\"########################################\",\"direction\":\"inbound\",\"changed_total\":1,\"changed_returned\":1,\"changed_has_more\":false,\"changed_files\":[\"mod.py\"],\"seed_symbols\":1,\"impacted_total\":2,\"impacted_total_relation\":\"eq\",\"impacted_shown\":2,\"impacted\":[{\"qn\":\"detect-golden.mod.mid1\",\"label\":\"Function\",\"file\":\"mod.py\",\"hop\":1},{\"qn\":\"detect-golden.mod.mid2\",\"label\":\"Function\",\"file\":\"mod.py\",\"hop\":2}],\"impacted_has_more\":false,\"module_total\":1,\"module_total_relation\":\"eq\",\"module_returned\":1,\"module_has_more\":false,\"impacted_modules\":[{\"module\":\"mod.py\",\"count\":2}],\"truncated\":false}";
