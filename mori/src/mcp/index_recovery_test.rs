use super::{index_tools_test::project, *};

#[test]
fn service_properties() {
    indexing(&[], |cache| {
        let repo = TempDir::new();
        fs::write(
            repo.0.join("queue.py"),
            "import celery\n\ndef enqueue():\n    celery.Celery(\"tasks\")\n",
        )
        .unwrap();
        let s = Server::new();
        let reply = s.call("index_repository", json!({"repo_path":repo.0}));
        assert!(reply.contains("indexed"), "{reply}");
        let db = rusqlite::Connection::open_with_flags(
            cache.join(format!("{}.db", project(&repo.0))),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let count = |sql: &str| {
            db.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap()
        };
        assert!(
            count("SELECT count(*) FROM edges WHERE type='ASYNC_CALLS'") >= 1
        );
        for table in ["edges", "nodes"] {
            assert_eq!(
                count(&format!(
                    "SELECT count(*) FROM {table} WHERE properties IS NOT NULL AND properties != '' AND json_valid(properties)=0"
                )),
                0
            );
        }
        assert!(
            count(
                "SELECT count(*) FROM edges WHERE type='ASYNC_CALLS' AND json_extract(properties,'$.broker')='celery'"
            ) >= 1
        );
    });
}
#[cfg(unix)]
#[test]
fn second_run() {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |_| {
        let s = Server::new();
        let dirs = [TempDir::new(), TempDir::new()];
        for (variant, files) in [(0, 5), (1, 60)] {
            let root = &dirs[variant].0;
            for i in 0..files {
                fs::write(root.join(format!("mod_{variant}_{i:03}.py")),format!("class Handler{i}:\n    def run(self, x):\n        return self.helper(x) + {i}\n    def helper(self, x):\n        for i in range(10):\n            x += i\n        return x\n\ndef main_{i}(x):\n    return Handler{i}().run(x)\n")).unwrap();
            }
            let reply = s.call(
                "index_repository",
                json!({"repo_path":root,"mode":"full"}),
            );
            assert!(reply.contains("indexed"), "{reply}");
        }
    });
}

// Linked builds omit the C fault injector. Use the same quarantine check and
// start marker in the child and let the real supervisor handle its death.
#[cfg(unix)]
pub(super) fn inject(args: Text) {
    unsafe extern "C" {
        fn cbm_index_is_quarantined(file: Text) -> bool;
        fn cbm_index_mark_start(file: Text);
    }
    let Some((key, pattern)) = ["CBM_TEST_CRASH_ON", "CBM_TEST_EXIT_ON"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok().map(|pattern| (k, pattern)))
    else {
        return;
    };
    // SAFETY: args borrows the worker invocation for the entire call.
    let request: Value =
        serde_json::from_slice(unsafe { CStr::from_ptr(args) }.to_bytes())
            .unwrap();
    for entry in fs::read_dir(request["repo_path"].as_str().unwrap()).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if !name.contains(&pattern) {
            continue;
        }
        let file = c(&name);
        // SAFETY: both calls borrow this live path. Only this child exits.
        unsafe {
            if cbm_index_is_quarantined(file.as_ptr()) {
                continue;
            }
            cbm_index_mark_start(file.as_ptr());
            if key == "CBM_TEST_CRASH_ON" {
                libc::abort();
            }
            libc::_exit(1);
        }
    }
}
#[cfg(unix)]
fn recover(key: &str, pattern: &str, source: Option<&str>) {
    use super::index_host_test::{background_index, search, supervised};
    unsafe extern "C" {
        fn cbm_index_supervisor_spawn_st_count() -> i32;
    }
    supervised(&[("CBM_INDEX_MAX_RESTARTS", "5"), (key, pattern)], |_| {
        let repo = TempDir::new();
        fs::write(
            repo.0.join("idxpar_good_a.py"),
            "def idxpar_good_fn():\n    return 'ok'\n",
        )
        .unwrap();
        fs::write(
            repo.0.join("idxpar_good_b.py"),
            "def idxpar_good_fn_b():\n    return 'ok'\n",
        )
        .unwrap();
        if let Some(src) = source {
            fs::write(repo.0.join(format!("{pattern}.py")), src).unwrap();
        }
        // SAFETY: this isolated child owns all supervisor invocations.
        let single = || unsafe { cbm_index_supervisor_spawn_st_count() };
        let before = single();
        let reply = background_index(&repo.0);
        check(&reply, &[], &["idxpar_good_a.py", "idxpar_good_b.py"]);
        let result = inner(&reply);
        if source.is_none() {
            assert_eq!(result["status"], "error");
            assert_eq!(result["outcome"], "exit_nonzero");
            return;
        }
        assert_eq!(single(), before);
        assert_eq!(result["status"], "indexed");
        assert!(reply.contains(&format!("{pattern}.py")), "{reply}");
        if key == "CBM_TEST_EXIT_ON" {
            assert!(
                content(&reply).contains(r#""phase":"error""#)
                    || reply.contains("quarantined after error"),
                "{reply}"
            );
        }
        search(&Server::new(), &project(&repo.0), "idxpar_good_fn");
    });
}
#[cfg(unix)]
#[test]
fn crash() {
    recover(
        "CBM_TEST_CRASH_ON",
        "idxpar_crasher",
        Some("def idxpar_crash_fn():\n    return 'boom'\n"),
    );
}
#[cfg(unix)]
#[test]
fn exit_nonzero() {
    recover(
        "CBM_TEST_EXIT_ON",
        "idxpar_exit_nonzero",
        Some("def idxpar_bad_fn():\n    return 'exit'\n"),
    );
}
#[cfg(unix)]
#[test]
fn systemic() {
    recover("CBM_TEST_EXIT_ON", "idxpar_", None);
}
