use super::{index_tools_test::project, *};
#[cfg(unix)]
fn worktree(enabled: bool) {
    use super::{changes_base_test::git, index_tools_test::Settings};
    use crate::{
        mcp_server::hooks::cbm_mcp_server_set_config,
        settings::ffi::{cbm_config_open, cbm_config_set},
    };
    indexing(&[], |cache| {
        let main = cache.join("main");
        let linked = cache.join("wt");
        fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q"]);
        git(&main, &["config", "user.email", "t@example.com"]);
        git(&main, &["config", "user.name", "T"]);
        fs::write(main.join(".keep"), "").unwrap();
        git(&main, &["add", ".keep"]);
        git(&main, &["commit", "-q", "-m", "init"]);
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                linked.to_str().unwrap(),
                "-b",
                "wtb",
            ],
        );
        // SAFETY: the settings own their handle and outlive the server.
        let config = Settings(unsafe { cbm_config_open(path(cache).as_ptr()) });
        assert!(!config.0.is_null());
        if enabled {
            // SAFETY: the setting strings are static and the handle is live.
            assert_eq!(
                unsafe {
                    cbm_config_set(
                        config.0,
                        c"ignore_worktrees".as_ptr(),
                        c"true".as_ptr(),
                    )
                },
                0
            );
        }
        let s = Server::new();
        // SAFETY: this server has no active calls during setup.
        cbm_mcp_server_set_config(
            unsafe { s.0.cast::<crate::mcp_server::Server>().as_mut() },
            config.0.cast(),
        );
        for (args, refused) in [
            (json!({"repo_path":linked}), enabled),
            (json!({"repo_path":main}), false),
            (json!({"repo_path":linked,"index_worktree":true}), false),
        ] {
            let result = s.call("index_repository", args);
            assert_eq!(
                result.contains("ignore_worktrees is enabled"),
                refused,
                "{result}"
            );
            if !refused {
                success(&result);
                assert_eq!(inner(&result)["status"], "indexed", "{result}");
            }
        }
    });
}
#[cfg(unix)]
#[test]
fn enabled() {
    worktree(true);
}
#[cfg(unix)]
#[test]
fn default_off() {
    worktree(false);
}

fn width(committed: bool) {
    unsafe extern "C" {
        fn cbm_pipeline_background_worker_width(
            foreground: i32,
            headroom: i32,
        ) -> i32;
        fn cbm_pipeline_worker_count_test_reset();
        fn cbm_pipeline_worker_count_test_last() -> i32;
        fn cbm_default_worker_count(initial: bool) -> i32;
    }
    indexing(&[], |cache| {
        let repo = cache.join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(
            repo.join("main.py"),
            "def background_index():\n    return True\n",
        )
        .unwrap();
        if committed {
            let name = project(&repo);
            // SAFETY: the store copies the project name and Db closes the handle.
            let db = Db(unsafe {
                crate::store_handle_ffi::cbm_store_open(c(&name).as_ptr())
            });
            assert!(!db.0.is_null());
            upsert(db.0, &name, &repo);
        }
        let s = Server::new();
        // SAFETY: reset the atomic observation in this isolated test process.
        unsafe { cbm_pipeline_worker_count_test_reset() };
        let result = s.call(
            "index_repository",
            json!({"_cbm_background":true,"repo_path":repo}),
        );
        success(&result);
        assert_eq!(inner(&result)["status"], "indexed", "{result}");
        // SAFETY: these functions only read host capacity or combine integer widths.
        let expected = unsafe {
            let foreground = cbm_default_worker_count(true);
            if committed {
                cbm_pipeline_background_worker_width(
                    foreground,
                    cbm_default_worker_count(false),
                )
            } else {
                foreground
            }
        };
        // SAFETY: read the atomic count recorded by the pipeline during indexing.
        assert_eq!(unsafe { cbm_pipeline_worker_count_test_last() }, expected);
    });
}
#[test]
fn fresh() {
    width(false);
}
#[test]
fn existing() {
    width(true);
}
