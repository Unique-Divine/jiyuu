use super::*;

const TRACES: &str = "guard-traces";
fn traces(run: impl FnOnce(&Server)) {
    isolated(|_| {
        let s = Server::embedded(TRACES, Path::new("/tmp/guard-traces"));
        for name in ["alpha", "beta"] {
            let name = c(name);
            let qualified =
                c(&format!("guard-traces::{}", name.to_str().unwrap()));
            let node = Node {
                project: c"guard-traces".as_ptr(),
                label: c"Function".as_ptr(),
                name: name.as_ptr(),
                qualified_name: qualified.as_ptr(),
                file_path: c"trace.c".as_ptr(),
                start_line: 1,
                end_line: 2,
                ..Node::default()
            };
            // SAFETY: the embedded store copies the row during insertion.
            assert!(unsafe { cbm_store_upsert_node(s.store(), &node) } > 0);
        }
        s.guard(false);
        run(&s);
    });
}
fn ingest(s: &Server) -> String {
    s.call("ingest_traces",json!({"project":TRACES,"label":"guarded","traces":[{"path":["guard-traces::alpha","guard-traces::beta"]}]}))
}
fn observed(s: &Server) -> i64 {
    let mut n = -1;
    // SAFETY: the embedded store and output live through lookup, with no optional buffers.
    assert_eq!(
        unsafe {
            cbm_store_observed_lookup(
                s.store(),
                c"guard-traces".as_ptr(),
                c"guard-traces::alpha".as_ptr(),
                c"guard-traces::beta".as_ptr(),
                &mut n,
                null_mut(),
                0,
                null_mut(),
                0,
            )
        },
        0
    );
    n
}
#[test]
fn trace_denied() {
    traces(|s| {
        s.probe().deny = 1;
        error(&ingest(s), "blocked");
        assert_eq!(observed(s), 0);
        s.events(&[TRACES], &[]);
    });
}
#[test]
fn trace_repeated() {
    traces(|s| {
        for _ in 0..2 {
            let reply = inner(&ingest(s));
            assert_eq!(reply["status"], "stored");
            assert_eq!(reply["pairs_stored"], 1);
            assert_eq!(reply["paths_stored"], 1);
        }
        assert_eq!(observed(s), 2);
        s.events(&[TRACES; 2], &[TRACES; 2]);
    });
}
#[test]
fn trace_cancelled() {
    traces(|s| {
        s.probe().cancel = 1;
        error(&ingest(s), "cancelled");
        assert_eq!(s.probe().cancelled, Some(true));
        assert_eq!(observed(s), 0);
        s.events(&[TRACES], &[TRACES]);
    });
}
#[test]
fn trace_missing() {
    isolated(|cache| {
        let s = Server::new();
        s.guard(false);
        let reply = ingest(&s);
        assert!(reply.contains("not found") || reply.contains("not indexed"));
        error(&reply, "not");
        assert!(!cache.join("guard-traces.db").exists());
        s.events(&[TRACES], &[TRACES]);
    });
}
unsafe extern "C" fn deny_nodes(
    _: Handle,
    action: i32,
    table: Text,
    _: Text,
    _: Text,
    _: Text,
) -> i32 {
    // SAFETY: SQLite lends the table name for this authorizer call.
    if action == ffi::SQLITE_READ
        && !table.is_null()
        && unsafe { CStr::from_ptr(table) } == c"nodes"
    {
        ffi::SQLITE_DENY
    } else {
        ffi::SQLITE_OK
    }
}
#[test]
fn trace_query_failure() {
    traces(|s| {
        // SAFETY: the embedded store keeps the connection live across this call.
        let db = unsafe { store_api::get_db(s.store()) };
        assert!(!db.is_null());
        // SAFETY: SQLite receives a static callback without a context.
        assert_eq!(
            unsafe {
                ffi::sqlite3_set_authorizer(db, Some(deny_nodes), null_mut())
            },
            0
        );
        let reply = ingest(s);
        // SAFETY: remove the callback before the observer reads from this store.
        assert_eq!(
            unsafe { ffi::sqlite3_set_authorizer(db, None, null_mut()) },
            0
        );
        error(&reply, "not queryable");
        assert_eq!(observed(s), 0);
        s.events(&[TRACES], &[TRACES]);
    });
}

#[test]
fn delete_guard() {
    isolated(|cache| {
        let p = "guard-delete-project";
        drop(Db::seed(cache, p, Path::new("/tmp/guard-delete-project")));
        let file = cache.join("guard-delete-project.db");
        assert!(file.exists());
        let s = Server::new();
        s.guard(false);
        s.probe().deny = 1;
        let delete = || s.call("delete_project", json!({"project":p}));
        assert!(delete().contains("blocked"));
        s.events(&[p], &[]);
        assert!(file.exists());
        s.probe().deny = 0;
        assert!(delete().contains("deleted"));
        s.events(&[p, p], &[p]);
        assert!(!file.exists());
    });
}

#[test]
fn delete_sidecar() {
    isolated(|cache| {
        let p = "adr-delete-project";
        let db = Db::seed(cache, p, Path::new("/tmp/adr-delete-project"));
        write_adr(db.0, p, "# Decision\nkeep it");
        drop(db);
        let file = cache.join("adr-delete-project.db");
        let sidecar = cache.join("adr-delete-project.db.adr.db");
        assert!(sidecar.exists());
        let s = Server::new();
        assert!(
            s.call("delete_project", json!({"project":p}))
                .contains("deleted")
        );
        assert!(!file.exists() && !sidecar.exists());
        let fresh = Db::open(&file);
        assert_eq!(read_adr(fresh.0, p), None);
    });
}
#[test]
fn deny_local_worker() {
    isolated(|_| {
        let root = TempDir::new();
        let s = Server::new();
        s.guard(false);
        s.probe().deny = 1;
        // SAFETY: read the process-local counter before and after dispatch.
        let count = || unsafe { cbm_index_supervisor_spawn_count() };
        let before = count();
        let reply = s.call(
            "index_repository",
            json!({"repo_path":root.0,"name":"GuardedIndex","mode":"fast"}),
        );
        assert!(reply.contains("blocked"), "{reply}");
        s.events(&["GuardedIndex"], &[]);
        assert_eq!(count(), before);
    });
}
pub(super) fn update(s: &Server, p: &str, text: &str) -> String {
    s.call(
        "manage_adr",
        json!({"project":p,"mode":"update","content":text}),
    )
}
pub(super) fn read(s: &Server, p: &str) -> String {
    s.call("manage_adr", json!({"project":p,"mode":"get"}))
}
#[test]
fn adr_update() {
    isolated(|_| {
        let p = "guard-adr-success";
        let s = Server::embedded(p, Path::new("/tmp/guard-adr-success"));
        s.guard(false);
        assert!(update(&s, p, "## PURPOSE\nGuarded ADR.\n").contains("updated"));
        s.events(&[p], &[p]);
    });
}
#[test]
fn adr_reads() {
    isolated(|_| {
        let p = "guard-adr-read";
        let s = Server::embedded(p, Path::new("/tmp/guard-adr-read"));
        write_adr(
            s.store(),
            p,
            "## PURPOSE\nNonblocking read.\n\n## STACK\nC.\n",
        );
        s.guard(false);
        s.probe().deny = 1;
        let reply = read(&s, p);
        success(&reply);
        assert!(reply.contains("Nonblocking read."));
        let sections =
            s.call("manage_adr", json!({"project":p,"mode":"sections"}));
        success(&sections);
        assert!(
            sections.contains("## PURPOSE") && sections.contains("## STACK")
        );
        s.events(&[], &[]);
    });
}
#[test]
fn adr_missing() {
    isolated(|_| {
        let s = Server::new();
        s.guard(false);
        let reply = read(&s, "guard-adr-missing");
        assert!(reply.contains("not found") || reply.contains("not indexed"));
        s.events(&[], &[]);
    });
}
#[test]
fn legacy_adr() {
    isolated(|cache| {
        let p = "guard-adr-legacy";
        let root = TempDir::new();
        let dir = root.0.join(".codebase-memory");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("adr.md"), "## PURPOSE\nLegacy ADR.\n").unwrap();
        drop(Db::seed(cache, p, &root.0));
        let s = Server::new();
        s.guard(true);
        s.probe().deny_try = 1;
        for _ in 0..3 {
            let reply = read(&s, p);
            success(&reply);
            assert!(reply.contains("Legacy ADR."));
        }
        s.events(&[], &[p]);
        assert_eq!(s.probe().tries, [p, p]);
    });
}

#[test]
fn cancel_adr() {
    isolated(|_| {
        let p = "raw-cancel-adr";
        let root = TempDir::new();
        let s = Server::embedded(p, &root.0);
        s.guard(false);
        s.probe().cancel = 1;
        error(
            &update(&s, p, "## PURPOSE\nMUST NOT COMMIT.\n"),
            "cancelled",
        );
        assert_eq!(s.probe().cancelled, Some(true));
        assert_eq!(read_adr(s.store(), p), None);
        let reply = update(&s, p, "## PURPOSE\nClean next request.\n");
        success(&reply);
        assert!(reply.contains("updated") && !reply.contains("cancelled"));
        let content = read_adr(s.store(), p).unwrap();
        assert!(
            content.contains("Clean next request")
                && !content.contains("MUST NOT COMMIT")
        );
        s.events(&[p, p], &[p, p]);
    });
}
#[test]
fn cancel_outer() {
    isolated(|_| {
        let p = "outer-scope-cancel-adr";
        let root = TempDir::new();
        let s = Server::embedded(p, &root.0);
        // SAFETY: one request owns the live server scope through dispatch.
        unsafe {
            assert!(cbm_mcp_server_request_scope_begin(s.0));
            assert!(cbm_mcp_server_cancel_active(s.0));
        }
        let reply = update(&s, p, "MUST NOT COMMIT");
        // SAFETY: balance this server's active request.
        unsafe {
            cbm_mcp_server_request_scope_end(s.0);
        }
        error(&reply, "cancelled");
        let next=s.call("ingest_traces",json!({"project":p,"traces":[{"caller":"never-indexed-a","callee":"never-indexed-b"}]}));
        success(&next);
        assert!(
            next.contains(r#""status":"stored""#) && !next.contains("cancelled")
        );
    });
}
#[test]
fn cancel_index() {
    isolated(|cache| {
        let root = TempDir::new();
        // SAFETY: the resolver returns an owned project name.
        let name =
            unsafe { take(cbm_project_name_from_path(path(&root.0).as_ptr())) };
        let s = Server::new();
        s.guard(false);
        s.probe().cancel = 1;
        let reply = s.call(
            "index_repository",
            json!({"repo_path":root.0,"mode":"fast"}),
        );
        error(&reply, "cancelled");
        assert_eq!(s.probe().cancelled, Some(true));
        assert_eq!(s.probe().begin.len(), 1);
        assert_eq!(s.probe().end.len(), 1);
        assert!(!cache.join(format!("{name}.db")).exists());
        let next = s.call("list_projects", json!({}));
        success(&next);
        assert!(!next.contains("cancelled"));
    });
}
