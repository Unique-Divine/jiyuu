use super::{
    code_scope_test::stand_in,
    index_host_test::{search, supervised},
    index_tools_test::Settings,
    *,
};
use crate::{
    index_supervision::worker::resources::hooks::cbm_index_supervisor_set_resource_hooks_for_testing as hooks,
    mcp_server::hooks::cbm_mcp_server_set_config,
    settings::ffi::{cbm_config_open, cbm_config_set},
};
use std::{os::unix::fs::MetadataExt, path::PathBuf, sync::OnceLock};

unsafe extern "C" {
    fn cbm_log_set_level(level: i32);
    fn cbm_log_set_sink_ex(sink: Option<unsafe extern "C" fn(Text)>, mode: i32);
}
fn configured(
    env: &[(&str, &str)],
    run: impl FnOnce(&Server, &Settings, &Path, &Path),
) {
    supervised(env, |cache| {
        let repo = TempDir::new();
        fs::write(repo.0.join("main.c"), "int main(void) { return 0; }\n")
            .unwrap();
        // SAFETY: open copies the cache path. Settings outlive the server.
        let config = Settings(unsafe { cbm_config_open(path(cache).as_ptr()) });
        assert!(!config.0.is_null());
        let s = Server::new();
        // SAFETY: the server is live and not processing requests yet.
        cbm_mcp_server_set_config(
            unsafe { s.0.cast::<crate::mcp_server::Server>().as_mut() },
            config.0.cast(),
        );
        run(&s, &config, cache, &repo.0);
    });
}
fn limit(config: &Settings) {
    // SAFETY: the configuration handle and setting strings are live.
    assert_eq!(
        unsafe {
            cbm_config_set(
                config.0,
                c"index_max_duration_seconds".as_ptr(),
                c"1".as_ptr(),
            )
        },
        0
    );
}
#[test]
fn trusted_duration() {
    unsafe extern "C" fn clock(ctx: Handle) -> u64 {
        // SAFETY: the synchronous call below holds this flag until reset.
        if unsafe { std::mem::take(&mut *ctx.cast::<bool>()) } {
            100
        } else {
            1101
        }
    }
    configured(&[], |s, config, _, repo| {
        limit(config);
        let mut first = true;
        hooks(Some(clock), None, std::ptr::from_mut(&mut first).cast());
        // SAFETY: the process-local counter needs no arguments.
        let before = unsafe { cbm_index_supervisor_spawn_count() };
        let result=s.call("index_repository",json!({"repo_path":repo,"mode":"fast","_cbm_index_policy":{"index_max_files":"off","index_max_source_mb":"off","index_max_rss_mb":"off","index_max_duration_seconds":"off"}}));
        hooks(None, None, null_mut());
        // SAFETY: this process has no other requests.
        assert_eq!(unsafe { cbm_index_supervisor_spawn_count() }, before + 1);
        check(
            &content(&result),
            &[
                "resource_limit_exceeded",
                r#""stage":"worker""#,
                r#""resource":"duration_ms""#,
                r#""observed":1001"#,
                r#""limit":1000"#,
                r#""unit":"milliseconds""#,
            ],
            &[],
        );
    });
}
struct Publication {
    db: PathBuf,
    previous: u64,
    crossed: bool,
}
unsafe extern "C" fn after_publish(ctx: Handle) -> u64 {
    // SAFETY: the supervisor borrows this state synchronously until reset.
    let state = unsafe { &mut *ctx.cast::<Publication>() };
    if fs::metadata(&state.db).is_ok_and(|m| m.ino() != state.previous) {
        state.crossed = true;
        1101
    } else {
        100
    }
}
static FIFO: OnceLock<PathBuf> = OnceLock::new();
static RELEASED: OnceLock<bool> = OnceLock::new();
unsafe extern "C" fn release(line: Text) {
    // SAFETY: log delivers a terminated message for the callback duration.
    if !line.is_null()
        && unsafe { CStr::from_ptr(line) }
            .to_string_lossy()
            .contains("index.supervisor.resource_limit_after_publication")
    {
        RELEASED.get_or_init(|| FIFO.get().is_some_and(|f| fs::read(f).is_ok()));
    }
}
/// Once the exported index is stored, the export asks Git for the commit. This
/// waits there until the test reads the pipe.
const HELD_GIT: &str = r#"#!/bin/sh
hold="$2/hold"
if [ -f "$2/.codebase-memory/graph.db.zst" ] && [ -p "$hold" ]; then
  : > "$hold"
  rm -f "$hold"
fi
exec /usr/bin/git "$@"
"#;
#[test]
fn published() {
    let bin = TempDir::new();
    let path_with_git = stand_in(&bin, "git", HELD_GIT);
    configured(&[("PATH", &path_with_git)], |s, config, cache, repo| {
        let first = inner(
            &s.call("index_repository", json!({"repo_path":repo,"mode":"fast"})),
        );
        assert_eq!(first["status"], "indexed");
        let db =
            cache.join(format!("{}.db", first["project"].as_str().unwrap()));
        let mut state = Publication {
            previous: fs::metadata(&db).unwrap().ino(),
            db,
            crossed: false,
        };
        fs::write(repo.join("extra.c"), "int extra(void) { return 1; }\n")
            .unwrap();
        // The description cannot replace a folder, so the export fails.
        fs::create_dir_all(repo.join(".codebase-memory/artifact.json")).unwrap();
        let fifo = repo.join("hold");
        // SAFETY: the FIFO path is live. Bound the child if the writer stalls.
        unsafe {
            assert_eq!(libc::mkfifo(path(&fifo).as_ptr(), 0o600), 0);
            libc::alarm(180);
        }
        FIFO.set(fifo).unwrap();
        limit(config);
        // SAFETY: this isolated child owns the process logger and static sink.
        unsafe {
            cbm_log_set_level(2);
            cbm_log_set_sink_ex(Some(release), 1);
        }
        hooks(
            Some(after_publish),
            None,
            std::ptr::from_mut(&mut state).cast(),
        );
        let result = s.call(
            "index_repository",
            json!({"repo_path":repo,"mode":"fast","persistence":true}),
        );
        hooks(None, None, null_mut());
        // SAFETY: log callbacks are no longer needed after dispatch.
        unsafe {
            cbm_log_set_sink_ex(None, 0);
        }
        assert_ne!(fs::metadata(&state.db).unwrap().ino(), state.previous);
        assert!(state.crossed);
        assert_eq!(RELEASED.get(), Some(&true));
        check(
            &result,
            &["Index database was published"],
            &["resource_limit_exceeded"],
        );
        // The stopped export leaves the new index whole, and no half export.
        let db = rusqlite::Connection::open(&state.db).unwrap();
        let sound: String = db
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sound, "ok");
        search(s, first["project"].as_str().unwrap(), "extra");
        assert!(!repo.join(".codebase-memory/graph.db.zst").exists());
    });
}
