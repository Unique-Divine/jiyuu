use super::*;
use crate::store_rows::Edge;
unsafe extern "C" {
    pub(super) fn cbm_mcp_server_set_session_context(
        server: *mut crate::hook_augment::HookServer,
        root: Text,
        allowed: Text,
    ) -> bool;
    fn cbm_store_insert_edge(store: Handle, edge: *const Edge) -> i64;
}
fn server(root: &Path) -> Server {
    let s = Server::new();
    // SAFETY: the server copies the session root for subsequent calls.
    assert!(unsafe {
        cbm_mcp_server_set_session_context(
            s.0.cast(),
            path(root).as_ptr(),
            null(),
        )
    });
    s
}
fn project(root: &Path) -> String {
    // SAFETY: the resolver returns one owned string.
    unsafe { take(cbm_project_name_from_path(path(root).as_ptr())) }
}
fn index(
    s: &Server,
    root: &Path,
    name: Option<&str>,
    targets: &[&str],
) -> String {
    let mut args = json!({"repo_path":root,"mode":"cross-repo-intelligence","target_projects":targets});
    if let Some(name) = name {
        args["name"] = json!(name);
    }
    s.call("index_repository", args)
}

#[test]
fn reverse_release() {
    isolated(|_| {
        let dir = TempDir::new();
        let s = server(&dir.0);
        s.guard(false);
        s.probe().deny = 3;
        assert!(
            index(
                &s,
                &dir.0,
                None,
                &["zzz-target", "000-target", "zzz-target"]
            )
            .contains("blocked")
        );
        let p = s.probe();
        assert_eq!(p.begin.len(), 3);
        assert!(p.begin.windows(2).all(|pair| pair[0] < pair[1]));
        for target in ["000-target", "zzz-target"] {
            assert_eq!(
                p.begin.iter().filter(|name| **name == target).count(),
                1
            );
        }
        assert!(p.end.iter().eq(p.begin[..2].iter().rev()));
    });
}
#[test]
fn aliases() {
    isolated(|_| {
        let dir = TempDir::new();
        let s = server(&dir.0);
        for (name, targets, expected) in [
            ("Zulu", ["Foo", "foo", "Alpha"], ["Alpha", "Foo", "Zulu"]),
            ("zULU", ["foo", "ALPHA", "FOO"], ["ALPHA", "FOO", "zULU"]),
        ] {
            s.guard(false);
            index(&s, &dir.0, Some(name), &targets);
            let mut p = s.probe();
            assert_eq!(p.begin, expected);
            assert!(p.end.iter().eq(p.begin.iter().rev()));
            p.begin.clear();
            p.end.clear();
        }
    });
}
#[test]
fn mixed_targets() {
    isolated(|dir| {
        let s = server(dir);
        s.guard(false);
        let reply = index(&s, dir, None, &["*", "named-target"]);
        error(&reply, "target_projects");
        assert!(
            reply.contains('*')
                && (reply.contains("only") || reply.contains("combin"))
        );
        s.events(&[], &[]);
    });
}
#[test]
fn cancel_leases() {
    isolated(|dir| {
        let s = server(dir);
        s.guard(false);
        s.probe().cancel = 3;
        assert!(
            index(&s, dir, None, &["000-cancel-target", "zzz-cancel-target"])
                .contains("cancelled")
        );
        let p = s.probe();
        assert_eq!(p.cancelled, Some(true));
        assert_eq!(p.begin.len(), 3);
        assert!(p.end.iter().eq(p.begin.iter().rev()));
    });
}
#[test]
fn missing_inputs() {
    isolated(|dir| {
        let source = project(dir);
        let existing = "existing-cross-target";
        let missing = "missing-cross-target";
        drop(Db::seed(dir, existing, dir));
        let s = server(dir);
        for (absent, target) in [(source.as_str(), existing), (missing, missing)]
        {
            let db = dir.join(format!("{absent}.db"));
            assert!(!db.exists());
            let reply = index(&s, dir, None, &[target]);
            error(&reply, "");
            assert!(
                ["not indexed", "not found", "missing"]
                    .iter()
                    .any(|msg| reply.contains(msg))
            );
            assert!(!db.exists());
            if target == existing {
                drop(Db::seed(dir, &source, dir));
            }
        }
    });
}

fn seed(dir: &Path, source: &str, target: &str) {
    for (project, file, name, qn, kind, props) in [
        (
            source,
            c"client.c",
            c"call_once",
            c"cross.source.call_once",
            c"HTTP_CALLS",
            cr#"{"url_path":"/dedupe","method":"GET"}"#.as_ptr(),
        ),
        (
            target,
            c"server.c",
            c"handle_once",
            c"cross.target.handle_once",
            c"HANDLES",
            null(),
        ),
    ] {
        let db = Db::seed(dir, project, dir);
        let project = c(project);
        let node =
            |label: &CStr, name: &CStr, qn: &CStr, start_line, end_line| {
                let row = Node {
                    project: project.as_ptr(),
                    label: label.as_ptr(),
                    name: name.as_ptr(),
                    qualified_name: qn.as_ptr(),
                    file_path: file.as_ptr(),
                    start_line,
                    end_line,
                    ..Node::default()
                };
                // SAFETY: all row fields outlive insertion into this writer.
                let id = unsafe { cbm_store_upsert_node(db.0, &row) };
                assert!(id > 0);
                id
            };
        let function = || node(c"Function", name, qn, 1, 2);
        let route =
            || node(c"Route", c"GET /dedupe", c"__route__GET__/dedupe", 3, 3);
        let (source, target) = if kind == c"HTTP_CALLS" {
            (function(), route())
        } else {
            let to = route();
            (function(), to)
        };
        let edge = Edge {
            id: 0,
            project: project.as_ptr(),
            source,
            target,
            kind: kind.as_ptr(),
            props,
        };
        // SAFETY: both node IDs and strings belong to this live fixture.
        assert!(unsafe { cbm_store_insert_edge(db.0, &edge) } > 0);
    }
}

#[test]
fn dedupe() {
    isolated(|dir| {
        let source = project(dir);
        let target = "cross-dedupe-target";
        seed(dir, &source, target);
        let s = server(dir);
        let reply = index(&s, dir, None, &[target, target]);
        success(&reply);
        let result = inner(&reply);
        for key in ["projects_scanned", "cross_http_calls", "total_cross_edges"]
        {
            assert_eq!(result[key], 1, "{result}");
        }
        for p in [source.as_str(), target] {
            let file = path(&dir.join(format!("{p}.db")));
            // SAFETY: the query store owns its handle and borrows the project during the count.
            unsafe {
                let db = Db(store_api::open_path_query(file.as_ptr()));
                assert!(!db.0.is_null());
                assert_eq!(
                    store_api::count_edges_by_type(
                        db.0,
                        c(p).as_ptr(),
                        c"CROSS_HTTP_CALLS".as_ptr()
                    ),
                    1
                );
            }
        }
    });
}

#[test]
fn status() {
    isolated(|dir| {
        let source = project(dir);
        seed(dir, &source, "cross-status-target");
        rusqlite::Connection::open(dir.join("cross-status-pre768.db")).unwrap().execute_batch(r#"
CREATE TABLE projects(name TEXT PRIMARY KEY, indexed_at TEXT NOT NULL, root_path TEXT NOT NULL);
CREATE TABLE nodes(id INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL,
 label TEXT NOT NULL, name TEXT NOT NULL, qualified_name TEXT NOT NULL,
 file_path TEXT DEFAULT '', start_line INTEGER DEFAULT 0, end_line INTEGER DEFAULT 0,
 properties TEXT DEFAULT '{}', UNIQUE(project, qualified_name));
CREATE TABLE edges(id INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL,
 source_id INTEGER NOT NULL, target_id INTEGER NOT NULL, type TEXT NOT NULL,
 properties TEXT DEFAULT '{}', UNIQUE(source_id,target_id,type));
INSERT INTO projects VALUES('cross-status-pre768','2026-06-01T00:00:00Z','/pre768');
 "#).unwrap();
        let s = server(dir);
        let status =
            || {
                inner(&s.call(
                    "index_status",
                    json!({"project":source,"format":"json"}),
                ))["cross_repo"]
                    .clone()
            };
        assert_eq!(status(), json!({"status":"never_run"}));
        let reply = index(&s, dir, None, &["*"]);
        success(&reply);
        let result = inner(&reply);
        assert_eq!(result["total_cross_edges"], 1);
        assert_eq!(
            result["skipped_projects"],
            json!([{"name":"cross-status-pre768","reason":"pre_768_schema","hint":"reindex this project"}])
        );
        let after = status();
        assert_eq!(after["status"], "ran");
        assert_eq!(after["total_cross_edges"], 1);
        assert_eq!(after["skipped_projects"], 1);
    });
}
#[test]
fn named_source() {
    isolated(|dir| {
        let source = "cross-custom-source";
        let target = "cross-custom-target";
        seed(dir, source, target);
        let s = server(dir);
        let reply = index(&s, dir, Some(source), &[target]);
        success(&reply);
        assert_eq!(inner(&reply)["cross_http_calls"], 1);
    });
}
