use super::{
    changes_base_test::{commit, git},
    changes_paths_test::baseline,
    *,
};

fn changes(repo: &Path, count: i32, fill: &str) -> String {
    let name = |i: i32| format!("change-{i:02}-{fill}.c");
    for i in 0..count {
        fs::write(repo.join(name(i)), "int changed;\n").unwrap();
    }
    name(0)
}

#[test]
fn budget_flags() {
    isolated(|_| {
        let repo = TempDir::new();
        git(&repo.0, &["init", "-q"]);
        commit(&repo.0);
        changes(&repo.0, 8, &"x".repeat(180));
        let p = "detect-budget-flag-project";
        let s = Server::embedded(p, &repo.0);
        let mut args = json!({"project":p,"base_branch":"HEAD","scope":"files","max_output_tokens":128});
        check(
            &content(&s.call("detect_changes", args.clone())),
            &["truncation_reason: output_budget", "truncated: true"],
            &[],
        );
        args["format"] = json!("json");
        let r = inner(&s.call("detect_changes", args));
        assert_eq!(r["truncation_reason"], "output_budget");
        assert_eq!(r["truncated"], true);
    });
}

const P: &str = "detect-pages-project";

fn graph(s: &Server, file: &str) -> (String, String) {
    let seed = s.node(
        P,
        "Function",
        "changed_seed",
        "fixture.changed_seed",
        file,
        1..=1,
    );
    let long_name = format!("fixture.{}.caller_00", "q".repeat(3072));
    let mut long_file = String::new();
    for part in 0..24 {
        long_file.push_str(&format!("segment_{part:02}_{part:096}/"));
    }
    long_file.push_str("caller.c");
    for i in 0..25 {
        let name = format!("caller_{i:02}");
        let qn = format!("fixture.pkg{i:02}.sub.{name}");
        let path = format!("pkg{i:02}/sub/caller.c");
        let (qn, path) = if i == 0 {
            (&long_name, &long_file)
        } else {
            (&qn, &path)
        };
        let caller = s.node(P, "Function", &name, qn, path, 1..=1);
        s.edge(P, caller, seed, "CALLS");
    }
    (long_name, long_file)
}

fn fields(r: &Value, expected: Value) {
    for (field, value) in expected.as_object().unwrap() {
        assert_eq!(&r[field], value, "{field}");
    }
}

unsafe extern "C" fn reject(ctx: Handle, file: Text) -> bool {
    // SAFETY: the fixture lends the seed and the handler lends the current path.
    let (seed, path) = unsafe { (&*ctx.cast::<String>(), CStr::from_ptr(file)) };
    !path.to_string_lossy().contains(seed)
}

#[test]
fn independent_sections() {
    isolated(|_| {
        let dir = TempDir::new();
        let repo = &dir.0;
        baseline(repo);
        let mut file =
            changes(repo, 25, &"abcdefghijklmnopqrstuvwxyz".repeat(6));
        let s = Server::embedded(P, repo);
        let (name, path) = graph(&s, &file);
        let run = |mut args: Value| {
            args["project"] = json!(P);
            args["base_branch"] = json!("HEAD");
            s.call("detect_changes", args)
        };
        let page = |mut args: Value| {
            args["format"] = json!("json");
            inner(&run(args))
        };
        let files = json!({"scope":"files","format":"json"});
        let first = page(files.clone());
        fields(
            &first,
            json!({"changed_total":25,"changed_returned":20,"changed_has_more":true,"truncated":true,"changed_next_offset":20}),
        );
        assert_eq!(first["changed_files"].as_array().unwrap().len(), 20);
        let cursor = json!({"scope":"files","format":"json","changed_cursor":first["changed_next_cursor"].as_str().unwrap()});
        let impact = json!({"scope":"impact","depth":1,"limit":1,"changed_limit":0,"max_output_tokens":100000});
        let r = page(impact.clone());
        fields(
            &r,
            json!({"changed_continuation_requires_positive_limit":true,"impacted_total":25,"impacted_total_relation":"eq","impacted_shown":1,"impacted_has_more":true,"truncated":true,"impacted_next_offset":1,"module_total":25,"module_total_relation":"eq","module_returned":20,"module_has_more":true,"module_next_offset":20}),
        );
        assert!(
            r.get("changed_continuation_requires_higher_budget")
                .is_none()
        );
        assert!(r["impacted_next_cursor"].is_string());
        assert!(r["module_next_cursor"].is_string());
        assert_eq!(r["impacted"][0]["qn"], name);
        assert_eq!(r["impacted"][0]["file"], path);
        assert_eq!(r["impacted_modules"].as_array().unwrap().len(), 20);
        let mut compact = impact.clone();
        compact["module_limit"] = json!(0);
        check(
            &content(&run(compact.clone())),
            &[
                &name,
                &path,
                "module_continuation_requires_positive_limit: true",
                "truncated: true",
            ],
            &["module_continuation_requires_higher_budget"],
        );
        compact["impact_offset"] = json!(1);
        let r = page(compact);
        fields(
            &r,
            json!({"impacted_shown":1,"impacted_has_more":true,"impacted_next_offset":2}),
        );
        assert_eq!(r["impacted"].as_array().unwrap().len(), 1);
        let mut modules = impact;
        modules["module_offset"] = json!(20);
        let r = page(modules);
        assert_eq!(r["module_returned"], 5);
        assert_ne!(r["module_has_more"], true);
        assert_eq!(r["impacted_modules"].as_array().unwrap().len(), 5);
        for args in
            [json!({"scope":"files","changed_offset":20}), cursor.clone()]
        {
            let r = page(args);
            assert_eq!(r["changed_returned"], 5);
            assert_ne!(r["changed_has_more"], true);
            assert_ne!(r["truncated"], true);
            assert_eq!(r["changed_files"].as_array().unwrap().len(), 5);
        }
        let reply = run(
            json!({"scope":"files","max_output_tokens":128,"format":"json"}),
        );
        assert!(content(&reply).len() <= 512);
        let r = inner(&reply);
        fields(
            &r,
            json!({"truncation_reason":"output_budget","changed_total":25,"changed_returned":0,"changed_has_more":true,"changed_continuation_requires_higher_budget":true}),
        );
        assert!(r.get("changed_next_offset").is_none());
        assert_eq!(r["changed_files"], json!([]));
        let r = page(
            json!({"scope":"impact","depth":1,"changed_limit":0,"max_output_tokens":512}),
        );
        fields(
            &r,
            json!({"impacted_shown":0,"impacted_has_more":true,"impacted_continuation_requires_higher_budget":true,"module_returned":0,"module_has_more":true,"module_continuation_requires_higher_budget":true}),
        );
        assert!(r.get("impacted_next_offset").is_none());
        assert!(r.get("module_next_offset").is_none());

        let unavailable = || {
            let r = page(files.clone());
            assert_eq!(r["snapshot_cursor_unavailable"], true);
            assert!(r.get("changed_next_cursor").is_none());
        };
        let hook =
            crate::mcp_server::hooks::cbm_mcp_server_set_snapshot_read_test_hook;
        // SAFETY: the server is live and file stays in place until the hook is cleared.
        hook(
            unsafe { s.0.cast::<crate::mcp_server::Server>().as_mut() },
            Some(reject),
            std::ptr::from_mut(&mut file).cast(),
        );
        unavailable();
        assert!(content(&run(cursor.clone())).contains("snapshot_unavailable"));
        // SAFETY: this is the same live server, outside dispatch.
        hook(
            unsafe { s.0.cast::<crate::mcp_server::Server>().as_mut() },
            None,
            null_mut(),
        );
        fs::write(repo.join(&file), "int changed_again;\n").unwrap();
        assert!(content(&run(cursor.clone())).contains("snapshot_changed"));
        #[cfg(unix)]
        {
            let link = repo.join("changed-link.c");
            std::os::unix::fs::symlink("first-target", &link).unwrap();
            unavailable();
            fs::remove_file(link).unwrap();
        }
        let deleted = repo.join("deleted.c");
        fs::write(&deleted, "int deleted;\n").unwrap();
        git(repo, &["add", "--", "deleted.c"]);
        commit(repo);
        fs::remove_file(deleted).unwrap();
        let r = page(files.clone());
        assert_eq!(r["changed_total"], 26);
        assert!(r.get("snapshot_cursor_unavailable").is_none());
        assert!(r["changed_next_cursor"].is_string());
        super::bm25_test::execute(
            &s,
            c"UPDATE store_meta SET v='not-a-number' WHERE k='mutation_gen';",
        );
        for a in [files, cursor] {
            error(&run(a), "index_metadata_error");
        }
    });
}
