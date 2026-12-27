use super::*;
use std::fs;

unsafe extern "C" {
    fn cbm_daemon_application_background_initializes_for_test() -> c_int;
    fn cbm_log_set_level(level: c_int);
    fn cbm_log_set_format(format: c_int);
    fn cbm_log_set_sink_ex(
        sink: Option<unsafe extern "C" fn(*const c_char)>,
        mode: c_int,
    );
}

static SKIP: Mutex<Option<String>> = Mutex::new(None);
unsafe extern "C" fn skipped(line: *const c_char) {
    // SAFETY: the logger lends a terminated string during this call.
    let Some(line) = (unsafe { borrow(line) }) else {
        return;
    };
    let line = line.to_string_lossy();
    if line.contains("msg=daemon.autoindex.skipped") {
        SKIP.lock()
            .unwrap()
            .get_or_insert_with(|| line.into_owned());
    }
}

fn initialize(session: &Session<'_>) {
    // SAFETY: this reads an atomic counter maintained by the application.
    let count =
        || unsafe { cbm_daemon_application_background_initializes_for_test() };
    let baseline = count();
    let reply = session.text(
        wire::MCP,
        cr#"{"jsonrpc":"2.0","id":4100,"method":"initialize","params":{}}"#,
    );
    assert!(reply.contains(r#""result""#));
    wait(|| count() > baseline);
}

enum Case {
    Tracked,
    Linked,
    Ignored,
}

fn admission(case: Case) {
    let mut settings = vec![
        (c"auto_index", c"true"),
        (
            c"auto_index_limit",
            if matches!(case, Case::Linked) {
                c"1"
            } else {
                c"0"
            },
        ),
        (c"auto_watch", c"false"),
    ];
    if matches!(case, Case::Ignored) {
        settings.push((c"ignore_worktrees", c"true"));
    }
    fixture(false, &settings, |w, app, root| {
        let path = std::path::Path::new(root.to_str().unwrap());
        fs::File::create(path.join("tracked.c")).unwrap();
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .current_dir(path)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            )
        };
        git(&["init", "-q"]);
        git(&["add", "--", "tracked.c"]);
        let linked = path.join("linked");
        let target = if matches!(case, Case::Tracked) {
            root.to_owned()
        } else {
            git(&["config", "user.name", "Mori"]);
            git(&["config", "user.email", "test@example.invalid"]);
            git(&["config", "commit.gpgsign", "false"]);
            git(&["commit", "-qm", "fixture"]);
            git(&["worktree", "add", linked.to_str().unwrap()]);
            path_text(&linked)
        };
        let session = app.session(4190, &target);
        // SAFETY: the isolated child owns the logger. The sink and its
        // storage live for the entire process.
        unsafe {
            cbm_log_set_level(1);
            cbm_log_set_format(0);
            cbm_log_set_sink_ex(Some(skipped), 0);
        }
        initialize(&session);
        if matches!(case, Case::Linked) {
            wait(|| w.count() == 1);
            assert!(SKIP.lock().unwrap().is_none());
        } else {
            assert_eq!(w.count(), 0);
            assert_eq!(app.active(), 0);
            let line = SKIP.lock().unwrap().clone().unwrap();
            let fields = if matches!(case, Case::Ignored) {
                &["reason=linked_worktree"][..]
            } else {
                &["reason=too_many_files", "files=1", "limit=0"][..]
            };
            for field in fields {
                assert!(
                    line.split_ascii_whitespace().any(|part| part == *field),
                    "{line}"
                );
            }
        }
        session.cancel();
    });
}

#[test]
fn tracked_limit() {
    admission(Case::Tracked);
}
#[test]
fn linked_default() {
    admission(Case::Linked);
}
#[test]
fn ignored_worktree() {
    admission(Case::Ignored);
}

fn within(path: &std::path::Path, limit: i32) -> (bool, i32) {
    let mut count = -1;
    // SAFETY: the path and count stay valid through discovery.
    let admitted = unsafe {
        cbm_mcp_auto_index_within_file_limit(
            path_text(path).as_ptr(),
            limit,
            &mut count,
        )
    };
    (admitted, count)
}

#[test]
fn literal_path() {
    let dir = TempDir::new();
    let original = dir.0.join("root");
    let literal = dir.0.join("root&literal");
    fs::create_dir(&original).unwrap();
    fs::File::create(original.join("tracked.c")).unwrap();
    fs::rename(&original, &literal).unwrap();
    assert_eq!(within(&literal, 1), (true, 1));
}

#[test]
fn non_git() {
    let dir = TempDir::new();
    fs::File::create(dir.0.join("source.c")).unwrap();
    assert_eq!(within(&dir.0, 0), (false, 1));
    assert_eq!(within(&dir.0, 1), (true, 1));
}

// The index callback accepts a concurrent programmatic request. The
// scoped thread must finish before the application can shut down.
struct Index<'a>(&'a Application);
unsafe impl Send for Index<'_> {}
impl Index<'_> {
    fn run(self, root: &CStr) -> c_int {
        self.0.index(c"auto-busy-first", root)
    }
}

#[test]
fn deferred_admission() {
    isolated(|cache| {
        let occupied = TempDir::new();
        let automatic = TempDir::new();
        let settings = Settings::new(
            cache,
            &[(c"auto_index", c"true"), (c"auto_watch", c"false")],
        );
        let w = Workers::new(cache);
        w.complete.store(false, Ordering::Release);
        w.run(AppConfig{config:settings.0,physical_job_limit:1,..config()},|app|{
            thread::scope(|scope|{
                let first=Index(app);
                let root=path_text(&occupied.0);
                let job=scope.spawn(move||first.run(&root));
                let release=Release(&w);
                wait(||w.count()==1);
                let session=app.session(4191,&path_text(&automatic.0));
                initialize(&session);
                assert_eq!(w.count(),1);
                drop(release);
                assert_eq!(job.join().unwrap(),0);
                wait(||w.count()==2 && w.destroys.load(Ordering::Acquire)==2 && app.active()==0);
                session.text(wire::MCP,cr#"{"jsonrpc":"2.0","id":41910,"method":"tools/call","params":{"name":"list_projects","arguments":{}}}"#);
                session.cancel();
            });
        });
    });
}
