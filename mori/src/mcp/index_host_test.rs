use super::index_tools_test::project;
use super::*;
unsafe extern "C" {
    fn cbm_index_supervisor_mark_host();
    fn cbm_index_supervisor_capture_build_fingerprint() -> bool;
    fn cbm_mcp_index_run_supervised_path(repo: Text) -> *mut c_char;
}
pub(super) fn supervised(env: &[(&str, &str)], run: impl FnOnce(&Path)) {
    let mut vars = vec![
        ("CBM_INDEX_MAX_RESTARTS", "1"),
        ("CBM_INDEX_WORKER_TIMEOUT_S", "30"),
    ];
    vars.extend_from_slice(env);
    indexing(&vars, |cache| {
        // SAFETY: this child owns the process-wide host registration.
        unsafe {
            assert!(cbm_index_supervisor_capture_build_fingerprint());
            cbm_index_supervisor_mark_host();
        }
        run(cache)
    })
}
fn spawns() -> i32 {
    // SAFETY: reads the process-local counter.
    unsafe { cbm_index_supervisor_spawn_count() }
}
fn fixture(src: &str) -> TempDir {
    let repo = TempDir::new();
    fs::write(repo.0.join("main.py"), src).unwrap();
    repo
}
pub(super) fn search(s: &Server, name: &str, function: &str) {
    let result = s.call(
        "search_graph",
        json!({"project":name,"name_pattern":function,"label":"Function"}),
    );
    assert!(result.contains(function), "{result}");
}
#[test]
#[cfg(unix)]
fn custom_name() {
    supervised(&[], |_| {
        let repo = fixture("def idx823_fn():\n    return 823\n");
        let name = "issue823-custom-project";
        let s = Server::new();
        s.guard(false);
        s.probe().deny = 1;
        let reply = s.call(
            "index_repository",
            json!({"repo_path":repo.0,"mode":"fast","name":name}),
        );
        assert!(s.probe().begin.is_empty());
        assert!(s.probe().end.is_empty());
        let record = inner(&reply);
        assert_eq!(record["status"], "indexed");
        assert_eq!(record["project"], name);
        let list = s.call("list_projects", json!({"format":"json","limit":500}));
        assert!(
            content(&list).contains(&format!(r#""name":"{name}""#)),
            "{list}"
        );
        search(&s, name, "idx823_fn");
    });
}
#[test]
fn gate() {
    indexing(&[], |_| {
        let repo = fixture("def main():\n    return 'ok'\n");
        let before = spawns();
        let reply = Server::new().call(
            "index_repository",
            json!({"repo_path":repo.0,"mode":"fast"}),
        );
        assert_eq!(spawns(), before);
        assert_eq!(inner(&reply)["status"], "indexed");
    });
}
#[cfg(unix)]
#[test]
fn start_failure() {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |cache| {
        // SAFETY: this fresh process deliberately lacks a build fingerprint.
        unsafe { cbm_index_supervisor_mark_host() };
        let repo = TempDir::new();
        fs::write(
            repo.0.join("should_not_index.py"),
            "def should_not_index():\n    return True\n",
        )
        .unwrap();
        let s = Server::new();
        s.guard(false);
        let reply = s.call(
            "index_repository",
            json!({"repo_path":repo.0,"mode":"fast"}),
        );
        assert!(s.probe().begin.is_empty());
        assert!(s.probe().end.is_empty());
        let result = inner(&reply);
        assert_eq!(result["status"], "error");
        assert_eq!(result["outcome"], "spawn_failed");
        assert!(!cache.join(format!("{}.db", project(&repo.0))).exists());
    });
}
pub(super) fn background_index(repo: &Path) -> String {
    // SAFETY: the path lives through the call and the worker returns owned JSON.
    unsafe { take(cbm_mcp_index_run_supervised_path(path(repo).as_ptr())) }
}
#[cfg(unix)]
#[test]
fn background() {
    supervised(&[], |_| {
        let repo = fixture("def idx832_fn():\n    return 'ok'\n");
        let before = spawns();
        let reply = background_index(&repo.0);
        assert!(spawns() > before);
        assert_eq!(inner(&reply)["status"], "indexed");
        search(&Server::new(), &project(&repo.0), "idx832_fn");
    });
}
#[cfg(unix)]
#[test]
fn canonical() {
    supervised(&[], |cache| {
        let root = TempDir::new();
        let decoy = TempDir::new();
        for (dir, src) in [
            (&root, "def canonical_target_fn():\n    return 1\n"),
            (&decoy, "def decoy_fn():\n    return 2\n"),
        ] {
            fs::create_dir(dir.0.join("repo")).unwrap();
            fs::write(dir.0.join("repo/main.py"), src).unwrap();
        }
        let cwd = std::env::current_dir().unwrap();
        std::env::set_current_dir(&decoy.0).unwrap();
        let name = project(&root.0.join("repo"));
        let other = project(&decoy.0.join("repo"));
        let s = Server::new();
        let session = path(&root.0);
        // SAFETY: the server copies both session paths.
        assert!(unsafe {
            super::cross_test::cbm_mcp_server_set_session_context(
                s.0.cast(),
                session.as_ptr(),
                session.as_ptr(),
            )
        });
        let before = spawns();
        let reply = s.call(
            "index_repository",
            json!({"repo_path":"repo","mode":"fast"}),
        );
        assert!(spawns() > before);
        let result = inner(&reply);
        assert_eq!(result["status"], "indexed");
        assert_eq!(result["project"], name);
        assert!(!cache.join(format!("{other}.db")).exists());
        search(&s, &name, "canonical_target_fn");
        std::env::set_current_dir(cwd).unwrap();
    });
}
