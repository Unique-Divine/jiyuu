use super::*;
const LIST: &str = "list_projects";

struct Scan {
    server: Handle,
    visits: i32,
    stop: i32,
    accepted: bool,
}
unsafe extern "C" fn visit(ctx: Handle, _: Text) {
    // SAFETY: the scan is synchronous and the caller retains its state and server.
    unsafe {
        let probe = &mut *ctx.cast::<Scan>();
        probe.visits += 1;
        if probe.visits == probe.stop {
            probe.accepted = cbm_mcp_server_cancel_active(probe.server);
        }
    }
}
fn scan(
    s: &Server,
    tool: &str,
    args: &Value,
    stop: i32,
    expected: i32,
) -> String {
    unsafe extern "C" {
        fn cbm_mcp_server_set_project_scan_test_hook(
            s: Handle,
            hook: Option<unsafe extern "C" fn(Handle, Text)>,
            ctx: Handle,
        );
    }
    let mut probe = Scan {
        server: s.0,
        visits: 0,
        stop,
        accepted: false,
    };
    // SAFETY: install only while this request can borrow the local state.
    let reply = unsafe {
        cbm_mcp_server_set_project_scan_test_hook(
            s.0,
            Some(visit),
            std::ptr::from_mut(&mut probe).cast(),
        );
        let r = s.call(tool, args.clone());
        cbm_mcp_server_set_project_scan_test_hook(
            s.0,
            None,
            std::ptr::null_mut(),
        );
        r
    };
    assert_eq!(probe.visits, expected);
    assert_eq!(probe.accepted, stop != 0);
    reply
}
fn scans(run: impl FnOnce(&Server)) {
    isolated(|cache| {
        for i in 0..12 {
            let p = format!("scan-cancel-{i:02}");
            Db::seed(cache, &p, Path::new(&format!("/workspaces/{p}")));
        }
        run(&Server::new());
    });
}
#[test]
fn cancel_list() {
    scans(|s| {
        let args = json!({"metadata_only":true,"format":"json","limit":500});
        let whole = scan(s, LIST, &args, 0, 12);
        success(&whole);
        assert!(whole.contains("scan-cancel-11"));
        let cut = scan(s, LIST, &args, 3, 3);
        error(&cut, "list_projects cancelled for this request");
        assert!(!cut.contains("scan-cancel-"));
        success(&scan(s, LIST, &args, 0, 12));
    });
}
#[test]
fn cancel_miss() {
    scans(|s| {
        let args = json!({"project":"scan-cancel-absent","format":"json"});
        check(
            &scan(s, "index_status", &args, 0, 24),
            &["available_projects", "scan-cancel-11"],
            &[],
        );
        let cut = scan(s, "index_status", &args, 3, 4);
        error(&cut, "project not found or not indexed");
        assert!(!cut.contains("available_projects"));
    });
}

fn seed(cache: &Path, db: &str, p: &str, root: &str, qn: &str) {
    let db = Db::open(&cache.join(format!("{db}.db")));
    upsert(db.0, p, Path::new(root));
    let project = c(p);
    let qn = c(qn);
    let node = Node {
        project: project.as_ptr(),
        label: c"Function".as_ptr(),
        name: c"entry".as_ptr(),
        qualified_name: qn.as_ptr(),
        file_path: c"src/main.c".as_ptr(),
        start_line: 1,
        end_line: 1,
        ..Node::default()
    };
    // SAFETY: the database and node strings live through insertion.
    assert!(unsafe { cbm_store_upsert_node(db.0, &node) } > 0);
}
fn projects(run: impl FnOnce(&Server)) {
    isolated(|cache| {
        for i in 0..12 {
            let p = format!("lean-project-{i:02}");
            seed(
                cache,
                &p,
                &p,
                &format!("/workspaces/organization/shared/services/{p}"),
                "shared.module.entry",
            );
        }
        run(&Server::new());
    });
}
#[test]
fn list_formats() {
    projects(|s| {
        let identity = content(&s.call(LIST, json!({"limit":50})));
        let stats = s.call(LIST, json!({"limit":50,"detail":"stats"}));
        let tree = content(&stats);
        let direct =
            s.call(LIST, json!({"limit":50,"format":"json","detail":"stats"}));
        let text = content(&direct);
        let page = content(&s.call(LIST, json!({"limit":5})));
        check(
            &tree,
            &[
                "projects_refs:",
                "projects: 12  (cols: name root_path branch nodes edges size_bytes)",
                "lean-project-00",
                "lean-project-11",
                "total: 12",
                "returned: 12",
                "has_more: false",
            ],
            &[r#""name":"#],
        );
        check(
            &identity,
            &[
                "projects_refs:",
                "projects: 12  (cols: name root_path branch)",
            ],
            &["size_bytes", " nodes edges"],
        );
        assert!(tree.len() < text.len());
        assert!(!stats.contains("structuredContent"));
        check(
            &page,
            &[
                "projects: 5",
                "returned: 5",
                "has_more: true",
                "next_offset: 5",
            ],
            &[],
        );
        assert!(direct.contains("structuredContent"));
        assert!(!text.contains("rows_refs"));
        let v: Value = serde_json::from_str(&text).unwrap();
        let rows = v["projects"].as_array().unwrap();
        assert_eq!(rows.len(), 12);
        for key in ["name", "root_path", "nodes", "edges", "size_bytes"] {
            assert!(rows[0].get(key).is_some());
        }
    });
}
#[test]
fn switches() {
    projects(|s| {
        let list = || {
            check(
                &content(&s.call(LIST, json!({"limit":50}))),
                &["total: 12", "lean-project-00", "lean-project-11"],
                &[],
            )
        };
        list();
        for i in (0..12).rev() {
            let p = format!("lean-project-{i:02}");
            assert!(
                content(&s.call("index_status", json!({"project":p})))
                    .contains("ready")
            );
            assert!(
                content(&s.call(
                    "search_graph",
                    json!({"project":p,"name_pattern":"entry"})
                ))
                .contains("entry")
            );
        }
        list();
    });
}
#[test]
fn long_root() {
    isolated(|cache| {
        let mut root = "/tmp".to_owned();
        while root.len() + "/segment".len() + "/lossless-tail".len() + 1 < 1536 {
            root.push_str("/segment");
        }
        root.push_str("/lossless-tail");
        assert!(root.len() > 1024);
        seed(
            cache,
            "long-root-record",
            "long-root-project",
            &root,
            "long.root.entry",
        );
        let s = Server::new();
        let tree = content(&s.call(LIST, json!({"limit":50})));
        assert!(tree.contains(&format!("{root} ")));
        let v = inner(&s.call(LIST, json!({"limit":50,"format":"json"})));
        assert_eq!(v["projects"].as_array().unwrap().len(), 1);
        assert_eq!(v["projects"][0]["root_path"], root);
    });
}

#[test]
fn invalid_name() {
    isolated(|_| {
        let tmp = TempDir::new();
        let cwd = std::env::current_dir().unwrap();
        std::env::set_current_dir(&tmp.0).unwrap();
        let r=Server::new().reply(r#"{"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"search_graph","arguments":{"name_pattern":"x","project":"bad name"}}}"#);
        std::env::set_current_dir(cwd).unwrap();
        assert!(r.contains("not found"));
        for entry in fs::read_dir(&tmp.0).unwrap() {
            assert!(
                !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".corrupt.")
            );
        }
    });
}
#[test]
fn missing_delete() {
    isolated(|_| {
        let r=Server::new().reply(r#"{"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"delete_project","arguments":{"project":"nonexistent"}}}"#);
        assert!(r.contains("not_found"));
    });
}

fn in_process(run: impl FnOnce(&Server, &Path)) {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |_| {
        let parent = TempDir::new();
        run(&Server::new(), &parent.0.canonicalize().unwrap());
    });
}
fn index(s: &Server, repo: &Path, name: Option<&str>) -> String {
    let mut args = json!({"repo_path":repo});
    if let Some(name) = name {
        args["name"] = json!(name);
    }
    s.call("index_repository", args)
}
fn search(s: &Server, p: &str, pattern: &str) -> String {
    s.call("search_graph", json!({"project":p,"name_pattern":pattern}))
}
#[test]
fn owning_project() {
    in_process(|s, base| {
        for (path, body) in [
            ("some_name/app.py", "def named_fn_1690(x):\n    return x\n"),
            (
                "some_name/pkg/entry.py",
                "def sub_fn_1690():\n    return 1\n",
            ),
            (
                "some_name2/app.py",
                "def similar_fn_1690(x):\n    return x\n",
            ),
            (
                "some_name2/pkg/entry.py",
                "def deep_fn_1690():\n    return 2\n",
            ),
            ("some_name_x/app.py", "def stray_fn_1690():\n    return 3\n"),
            ("twin_root/app.py", "def twin_fn_1690():\n    return 4\n"),
        ] {
            let file = base.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, body).unwrap();
        }
        assert!(
            index(s, &base.join("some_name"), Some("repo_name1690"))
                .contains("repo_name1690")
        );
        success(&index(s, &base.join("some_name2"), None));
        for p in ["twin1690a", "twin1690b"] {
            index(s, &base.join("twin_root"), Some(p));
        }
        let find = |path: &str| {
            search(s, base.join(path).to_str().unwrap(), ".*_fn_1690")
        };
        check(
            &find("some_name"),
            &["named_fn_1690"],
            &["project not found", "similar_fn_1690"],
        );
        check(
            &find("some_name/pkg"),
            &["sub_fn_1690"],
            &["project not found"],
        );
        let status = s.call(
            "index_status",
            json!({"project":base.join("some_name/pkg"),"format":"json"}),
        );
        assert_eq!(inner(&status)["project"], "repo_name1690");
        check(
            &find("some_name2"),
            &["similar_fn_1690"],
            &["named_fn_1690"],
        );
        check(
            &find("some_name2/pkg"),
            &["deep_fn_1690"],
            &["project not found", "named_fn_1690"],
        );
        for path in ["some_name_x", "twin_root"] {
            assert!(find(path).contains("project not found"));
        }
        assert!(
            search(s, "repo_name1690", ".*_fn_1690").contains("named_fn_1690")
        );
        check(
            &search(s, "repo_name", ".*_fn_1690"),
            &[
                "project not found",
                "root_path contains your working directory",
            ],
            &[],
        );
    });
}
fn write_repo(dir: &Path, name: &str) {
    fs::write(
        dir.join("mod.py"),
        format!("def {name}(x):\n    return x + 1\n"),
    )
    .unwrap();
}
#[test]
fn unique_tail() {
    in_process(|s, base| {
        for (project, name) in [
            ("E-project-graph-suffix1025", "unique_tail_target"),
            ("F-alpha-amb1025", "amb_one"),
            ("G-beta-amb1025", "amb_two"),
        ] {
            let repo = base.join(name);
            fs::create_dir(&repo).unwrap();
            write_repo(&repo, name);
            index(s, &repo, Some(project));
        }
        check(
            &search(s, "suffix1025", ".*target.*"),
            &["unique_tail_target"],
            &["project not found"],
        );
        assert!(search(s, "amb1025", ".*").contains("project not found"));
        assert!(
            !search(s, "E-project-graph-suffix1025", ".*target.*")
                .contains("project not found")
        );
    });
}
#[test]
fn unicode_folder() {
    in_process(|s, base| {
        let folder = "中文测试仓库";
        let repo = base.join(folder);
        fs::create_dir(&repo).unwrap();
        fs::write(
            repo.join("hello.js"),
            "function greet_1827(){return 'hi';}\n",
        )
        .unwrap();
        index(s, &repo, None);
        // SAFETY: the path lives through name derivation and the returned allocation is owned.
        let name =
            unsafe { take(cbm_project_name_from_path(path(&repo).as_ptr())) };
        assert!(name.contains("-e4b8ade69687e6b58be8af95e4bb93e5ba93"));
        for p in [folder, repo.to_str().unwrap()] {
            check(
                &search(s, p, ".*greet_1827.*"),
                &["greet_1827"],
                &["project not found"],
            );
        }
        assert!(search(s, "不存在", ".*").contains("project not found"));
    });
}
#[test]
fn reuse_root() {
    in_process(|s, repo| {
        write_repo(repo, "root_owner_2134");
        let owners = || {
            let r = s.call(LIST, json!({"format":"json"}));
            r.split_once(r#""structuredContent""#)
                .unwrap()
                .1
                .matches(repo.to_str().unwrap())
                .count()
        };
        for name in [Some("named-2134"), None] {
            assert!(index(s, repo, name).contains("named-2134"));
        }
        assert_eq!(owners(), 1);
        assert!(index(s, repo, Some("other-2134")).contains("other-2134"));
        let r = index(s, repo, None);
        error(&r, "named-2134");
        assert!(r.contains("other-2134"));
        assert_eq!(owners(), 2);
    });
}
