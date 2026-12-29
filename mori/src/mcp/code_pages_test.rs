use super::*;

#[test]
fn default_budget() {
    isolated(|root| {
        let p = "search-budget";
        let mut text = String::new();
        for i in 0..20u8 {
            text.push_str(&format!(
                "RAW_NEEDLE_{i:02}_{}\n",
                char::from(b'a' + i).to_string().repeat(850)
            ));
        }
        fs::write(root.join("raw.txt"), text).unwrap();
        let s = Server::embedded(p, root);
        let r = s.call(
            "search_code",
            json!({"pattern":"RAW_NEEDLE","project":p,"format":"json"}),
        );
        assert!(content(&r).len() <= 3200 * 4);
        let data = inner(&r);
        assert_eq!(data["raw_match_count"], 20);
        assert_eq!(data["raw_returned"], 5);
        assert_eq!(data["raw_has_more"], true);
        let data=inner(&s.call("search_code",json!({"pattern":"RAW_NEEDLE","project":p,"raw_limit":20,"max_output_tokens":20000,"format":"json"})));
        assert_eq!(data["raw_returned"], 20);
        assert_eq!(data["raw_has_more"], false);
    });
}

#[test]
fn independent_pages() {
    isolated(|root| {
        let p = "search-section-pages";
        let s = Server::embedded(p, root);
        for (dir, file, label, name, fill) in [
            ("graph-a", "route.c", "Route", "route_hit", "r"),
            ("graph-b", "function.c", "Function", "function_hit", "f"),
        ] {
            fs::create_dir(root.join(dir)).unwrap();
            let path = format!("{dir}/{file}");
            fs::write(root.join(&path), "int PAGE_NEEDLE_graph = 1;\n").unwrap();
            s.node(p, label, name, &fill.repeat(1199), &path, 1..=1);
        }
        for id in ["a", "b"] {
            let file = format!("raw-{id}.txt");
            let name = format!("raw_{id}_sentinel");
            fs::write(
                root.join(&file),
                "int PAGE_NEEDLE_raw = 1;\nint sentinel = 0;\n",
            )
            .unwrap();
            s.node(
                p,
                "Variable",
                &name,
                &format!("fixture.{name}"),
                &file,
                2..=2,
            );
        }
        let mut args = json!({"pattern":"PAGE_NEEDLE","project":p,"limit":2,"raw_limit":1,"directory_limit":1,"max_output_tokens":10000,"format":"json"});
        let first = inner(&s.call("search_code", args.clone()));
        assert_eq!(first["raw_next_offset"], 1);
        assert_eq!(first["directory_next_offset"], 1);
        assert_eq!(first["raw_matches"]["rows"][0][0], "raw-a.txt");
        assert!(first["directories"].get("graph-a/").is_some());
        assert!(first["directories"].get("graph-b/").is_none());
        args["raw_offset"] = json!(1);
        args["directory_offset"] = json!(1);
        let second = inner(&s.call("search_code", args));
        assert_eq!(second["raw_matches"]["rows"][0][0], "raw-b.txt");
        assert!(second["directories"].get("graph-a/").is_none());
        assert!(second["directories"].get("graph-b/").is_some());
        assert_ne!(second["raw_has_more"], true);
        assert_ne!(second["directories_has_more"], true);
        let mut floor = json!({"pattern":"PAGE_NEEDLE","project":p,"result_limit":1,"raw_limit":1,"directory_limit":1,"max_output_tokens":128});
        let compact = content(&s.call("search_code", floor.clone()));
        assert!(compact.len() <= 512);
        check(
            &compact,
            &[
                "results_returned: 0",
                "has_more: true",
                "raw_returned: 0",
                "raw_has_more: true",
                "directories_returned: 0",
                "directories_has_more: true",
            ],
            &[],
        );
        floor["format"] = json!("json");
        let reply = s.call("search_code", floor);
        assert!(content(&reply).len() <= 512);
        let r = inner(&reply);
        for k in ["total_results", "raw_match_count", "directories_total"] {
            assert_eq!(r[k], 2);
        }
        for k in ["results_returned", "raw_returned", "directories_returned"] {
            assert_eq!(r[k], 0);
        }
        for k in ["has_more", "raw_has_more", "directories_has_more"] {
            assert_eq!(r[k], true);
        }
    });
}

#[test]
fn ranked_page() {
    isolated(|root| {
        let p = "search-result-pages";
        let s = Server::embedded(p, root);
        for name in ["alpha", "beta", "gamma"] {
            let file = format!("{name}.c");
            let qn = format!("fixture.{name}");
            fs::write(root.join(&file), "int RESULT_PAGE_NEEDLE = 1;\n")
                .unwrap();
            s.node(p, "Function", &qn, &qn, &file, 1..=1);
        }
        let mut args = json!({"pattern":"RESULT_PAGE_NEEDLE","project":p,"result_limit":1,"result_offset":1,"raw_limit":0,"directory_limit":0,"max_output_tokens":10000});
        check(
            &content(&s.call("search_code", args.clone())),
            &[
                "fixture.beta",
                "total_results: 3",
                "total_relation: eq",
                "results_returned: 1",
                "has_more: true",
                "next_offset: 2",
            ],
            &["fixture.alpha", "fixture.gamma"],
        );
        args["format"] = json!("json");
        let page = inner(&s.call("search_code", args.clone()));
        assert_eq!(page["rows"].as_array().unwrap().len(), 1);
        assert_eq!(page["rows"][0][0], "fixture.beta");
        assert_eq!(page["total_results"], 3);
        assert_eq!(page["total_relation"], "eq");
        assert_eq!(page["results_returned"], 1);
        assert_eq!(page["has_more"], true);
        assert_eq!(page["next_offset"], 2);
        args["result_offset"] = json!(2);
        let last = inner(&s.call("search_code", args));
        assert_eq!(last["rows"][0][0], "fixture.gamma");
        assert_ne!(last["has_more"], true);
        assert!(last.get("next_offset").is_none());
    });
}

fn identity(fill: u8, path: bool) -> String {
    let mut bytes = vec![fill; 2304];
    let (start, step, separator, suffix) = if path {
        (200, 73, b'/', "/needle.c")
    } else {
        (61, 61, b'.', ".Needle")
    };
    for i in (start..2304 - 16).step_by(step) {
        bytes[i] = separator;
    }
    bytes[2304 - suffix.len()..].copy_from_slice(suffix.as_bytes());
    String::from_utf8(bytes).unwrap()
}

#[test]
fn budget_continuation() {
    isolated(|root| {
        let p = "search-result-budget";
        let s = Server::embedded(p, root);
        let names = (*b"xyz").map(|ch| identity(ch, false));
        for (file, name) in ["one.c", "two.c", "three.c"].into_iter().zip(&names)
        {
            fs::write(root.join(file), "int RESULT_BUDGET_NEEDLE = 1;\n")
                .unwrap();
            s.node(p, "Function", "budget_hit", name, file, 1..=1);
        }
        let page = |limit: usize, offset: usize, budget: usize| {
            s.call("search_code",json!({"pattern":"RESULT_BUDGET_NEEDLE","project":p,"result_limit":limit,"result_offset":offset,"raw_limit":0,"directory_limit":0,"max_output_tokens":budget,"format":"json"}))
        };
        for (offset, name) in names.iter().take(2).enumerate() {
            let r = inner(&page(3, offset, 800));
            assert_eq!(r["rows"].as_array().unwrap().len(), 1);
            assert_eq!(r["rows"][0][0], *name);
            assert_eq!(r["next_offset"], offset + 1);
            if offset == 0 {
                assert_eq!(r["total_results"], 3);
                assert_eq!(r["results_returned"], 1);
                assert_eq!(r["has_more"], true);
                assert_eq!(r["truncation_reason"], "output_budget");
            }
        }
        let reply = page(1, 0, 128);
        assert!(content(&reply).len() <= 512);
        let r = inner(&reply);
        assert_eq!(r["total_results"], 3);
        assert_eq!(r["results_returned"], 0);
        assert_eq!(r["has_more"], true);
        assert!(r.get("next_offset").is_none());
        assert_eq!(r["result_continuation_requires_higher_budget"], true);
    });
}

#[test]
fn long_identities() {
    use crate::search_code_request::fixtures::rows;
    let names = [identity(b'x', false), identity(b'y', false)];
    let files = [identity(b'a', true), identity(b'z', true)];
    let tree = rows(&names, &files, false);
    check(
        &tree,
        &[
            &names[0],
            &names[1],
            &files[0],
            &files[1],
            "directories_total: 2",
        ],
        &[],
    );
    let r: Value = serde_json::from_str(&rows(&names, &files, true)).unwrap();
    assert_eq!(r["rows"].as_array().unwrap().len(), 2);
    assert_eq!(r["directories"].as_object().unwrap().len(), 2);
    for i in 0..2 {
        assert_eq!(r["rows"][i][0], names[i]);
        assert_eq!(r["rows"][i][2], files[i]);
        assert_eq!(r["directories"][&files[i][..201]], 1);
    }
}
