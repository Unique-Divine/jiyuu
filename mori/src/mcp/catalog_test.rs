use super::*;
const SEARCH: &str = "search_graph";
const LIST: &str = "list_projects";

fn rpc(s: &Server, id: i32, tool: &str, args: Value) -> String {
    let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":args}});
    s.reply(&req.to_string())
}
fn missing(prefix: &str, n: i32, run: impl FnOnce(&str)) {
    isolated(|cache| {
        for i in 0..n {
            let db = Db::open(
                &cache.join(format!("{prefix}_{i:02}_{}.db", "a".repeat(116))),
            );
            upsert(db.0, &format!("{prefix}_{i:02}_{}", "b".repeat(104)), cache);
        }
        let r = rpc(
            &Server::new(),
            1,
            SEARCH,
            json!({"label":"Function","project":"definitely-not-a-real-project-xyz"}),
        );
        assert!(r.contains("not found"));
        run(&r);
    });
}
#[test]
fn many_names() {
    missing("proj", 40, |_| {});
}
#[test]
fn valid_error() {
    missing("vjson", 50, |r| {
        let v: Value = serde_json::from_str(&content(r)).unwrap();
        assert_eq!(
            v["available_projects"].as_array().unwrap().len(),
            v["count"].as_u64().unwrap() as usize
        );
    });
}
fn seed(cache: &Path, file: &str, p: &str, name: &str) {
    let db = Db::open(&cache.join(file));
    upsert(db.0, p, cache);
    let project = c(p);
    let qn = c(&format!("{p}.{name}"));
    let name = c(name);
    let node = Node {
        project: project.as_ptr(),
        label: c"Function".as_ptr(),
        name: name.as_ptr(),
        qualified_name: qn.as_ptr(),
        file_path: c"main.go".as_ptr(),
        start_line: 1,
        end_line: 2,
        ..Node::default()
    };
    // SAFETY: the fixture retains the store and node strings until insertion finishes.
    assert!(unsafe { cbm_store_upsert_node(db.0, &node) } > 0);
}

#[test]
fn underscores() {
    isolated(|cache| {
        for (file, p, name) in [
            (
                "__w-org-uscorerepo.db",
                "__w-org-uscorerepo",
                "uscore_target_fn",
            ),
            ("_renamed.db", "uscore-drift", "uscore_drift_fn"),
            ("_config-extra.db", "_config-extra", "uscore_extra_fn"),
            ("_config.db", "hidden-config", "hidden_fn"),
            ("_cross_repo.db", "hidden-cross", "hidden_fn"),
        ] {
            seed(cache, file, p, name);
        }
        let s = Server::new();
        let v = inner(&s.call(LIST, json!({"format":"json"})));
        assert_eq!(v["total"], 3);
        let rows = v["projects"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        for p in ["__w-org-uscorerepo", "uscore-drift", "_config-extra"] {
            assert!(rows.iter().any(|row| row["name"] == p));
        }
        let query = |p: &str, name: &str| {
            s.call(SEARCH, json!({"project":p,"name_pattern":name}))
        };
        for (p, name) in [
            ("__w-org-uscorerepo", "uscore_target_fn"),
            ("uscorerepo", "uscore_target_fn"),
            ("uscore-drift", "uscore_drift_fn"),
        ] {
            let r = query(p, name);
            success(&r);
            check(&r, &[name], &["project not found"]);
        }
        check(
            &query("unknown-uscore-project", ".*"),
            &[
                "project not found",
                "__w-org-uscorerepo",
                "uscore-drift",
                "_config-extra",
            ],
            &["hidden-config", "hidden-cross"],
        );
        assert!(
            query("hidden-config", "hidden_fn").contains("project not found")
        );
    });
}
#[test]
fn underscore_owner() {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |cache| {
        let tmp = TempDir::new();
        let repo = tmp.0.canonicalize().unwrap();
        fs::write(
            repo.join("mod.py"),
            "def underscore_root_target():\n    return 1\n",
        )
        .unwrap();
        Db::seed(cache, "_root-owner", &repo);
        let s = Server::new();
        let root = path(&repo);
        // SAFETY: both session paths remain live through indexing and querying.
        assert!(unsafe {
            super::cross_test::cbm_mcp_server_set_session_context(
                s.0.cast(),
                root.as_ptr(),
                root.as_ptr(),
            )
        });
        let index = s.call("index_repository", json!({"repo_path":repo}));
        success(&index);
        assert!(index.contains("_root-owner"));
        let r=s.call(SEARCH,json!({"project":"_root-owner","name_pattern":"underscore_root_target"}));
        success(&r);
        check(&r, &["underscore_root_target"], &["project not found"]);
        // SAFETY: the project name is owned and the canonical path lives through derivation.
        let derived = unsafe { take(cbm_project_name_from_path(root.as_ptr())) };
        assert_ne!(derived, "_root-owner");
        assert!(!cache.join(format!("{derived}.db")).exists());
    });
}
#[test]
fn internal_name() {
    isolated(|cache| {
        seed(cache, "alpha704.db", "alpha704", "alphaFunc704");
        seed(cache, "beta704.db", "beta704", "betaFunc704");
        fs::rename(cache.join("beta704.db"), cache.join("gamma704.db")).unwrap();
        fs::write(cache.join("ghost704.db"), "").unwrap();
        let s = Server::new();
        check(
            &rpc(&s, 1, LIST, json!({})),
            &["alpha704", "beta704"],
            &["gamma704", "ghost704"],
        );
        let page =
            rpc(&s, 11, LIST, json!({"offset":0,"limit":1,"format":"json"}));
        check(
            &content(&page),
            &[
                r#""total":2"#,
                r#""limit":1"#,
                r#""returned":1"#,
                r#""has_more":true"#,
                "alpha704",
            ],
            &["beta704", r#""nodes""#],
        );
        let next = rpc(
            &s,
            12,
            LIST,
            json!({"offset":1,"limit":1,"metadata_only":true}),
        );
        check(&next, &["beta704"], &["alpha704", r#"\"nodes\""#]);
        let details = rpc(
            &s,
            13,
            LIST,
            json!({"offset":0,"limit":1,"include_details":true,"format":"json"}),
        );
        assert!(content(&details).contains(r#""nodes""#));
        let search = |id, p: &str, pattern: &str| {
            rpc(
                &s,
                id,
                SEARCH,
                json!({"project":p,"name_pattern":pattern,"limit":5}),
            )
        };
        check(
            &search(2, "beta704", "betaFunc704"),
            &["betaFunc704"],
            &["not found"],
        );
        assert!(search(3, "alpha704", "alphaFunc704").contains("alphaFunc704"));
        assert!(search(4, "ghost704", ".*").contains("corrupt"));
        assert!(search(5, "gamma704", ".*").contains("not found"));
    });
}
#[test]
fn shadow() {
    isolated(|cache| {
        seed(cache, "delta1044.db", "delta1044", "deltaFunc1044");
        let db = Db::open(&cache.join("delta1044.db"));
        upsert(db.0, "delta1044::missed", Path::new(""));
        drop(db);
        let s = Server::new();
        check(&rpc(&s, 1, LIST, json!({})), &["delta1044"], &["::missed"]);
        let q = rpc(
            &s,
            2,
            SEARCH,
            json!({"project":"delta1044","name_pattern":"deltaFunc1044","limit":5}),
        );
        check(&q, &["deltaFunc1044"], &["not found"]);
    });
}
#[test]
fn replacement() {
    isolated(|cache| {
        let p = "cbm-store-generation-refresh";
        let active = "cbm-store-generation-refresh.db";
        let staged = "cbm-store-generation-next.db";
        seed(cache, active, p, "GenerationA");
        let s = Server::new();
        let query = || {
            s.call(
                SEARCH,
                json!({"project":p,"name_pattern":".*Generation.*","limit":10}),
            )
        };
        assert!(query().contains("GenerationA"));
        seed(cache, staged, p, "GenerationB");
        fs::rename(cache.join(staged), cache.join(active)).unwrap();
        check(&query(), &["GenerationB"], &["GenerationA"]);
    });
}

const ROQ: &str = "cbm-roq-test";
fn probe_db(cache: &Path) -> Db {
    let db = Db::seed(cache, ROQ, Path::new("/tmp/roq"));
    let node = Node {
        project: c"cbm-roq-test".as_ptr(),
        label: c"Function".as_ptr(),
        name: c"ReadOnlyProbe".as_ptr(),
        qualified_name: c"roq.mod.ReadOnlyProbe".as_ptr(),
        file_path: c"mod.c".as_ptr(),
        ..Node::default()
    };
    // SAFETY: all strings are static and the fixture owns the open store.
    assert!(unsafe { cbm_store_upsert_node(db.0, &node) } > 0);
    db
}
fn query(s: &Server) {
    let r = s.call(
        SEARCH,
        json!({"project":ROQ,"name_pattern":".*ReadOnlyProbe.*"}),
    );
    check(&r, &["ReadOnlyProbe"], &["not found", "not indexed"]);
}
#[test]
fn unchanged() {
    isolated(|cache| {
        let file = cache.join(format!("{ROQ}.db"));
        let db = probe_db(cache);
        // SAFETY: return the borrowed handle before closing the owning store.
        let conn = unsafe {
            rusqlite::Connection::from_handle(store_api::get_db(db.0))
        }
        .unwrap();
        conn.execute_batch("PRAGMA journal_mode=DELETE;").unwrap();
        drop(conn);
        drop(db);
        let before = fs::read(&file).unwrap();
        let s = Server::new();
        query(&s);
        assert!(!cache.join(format!("{ROQ}.db-wal")).exists());
        drop(s);
        assert!(fs::read(&file).unwrap() == before);
    });
}
#[test]
fn readonly() {
    use std::os::unix::fs::PermissionsExt;
    isolated(|cache| {
        drop(probe_db(cache));
        let mut perms = fs::metadata(cache).unwrap().permissions();
        let saved = perms.clone();
        perms.set_mode(0o555);
        fs::set_permissions(cache, perms).unwrap();
        let result = std::panic::catch_unwind(|| query(&Server::new()));
        fs::set_permissions(cache, saved).unwrap();
        result.unwrap();
    });
}
