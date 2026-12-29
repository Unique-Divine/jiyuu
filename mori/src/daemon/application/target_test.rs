use super::*;

struct Target {
    name: &'static CStr,
    root: CString,
}

fn target(
    id: u64,
    auto: bool,
    name: &'static CStr,
    test: impl FnOnce(&Race<'_>, Session<'_>, Target),
) {
    race(id, Some(auto), |r, session| {
        admission_test::initialize(&session);
        r.workers.complete.store(true, Ordering::Release);
        test(r, session, r.target(name));
    });
}

impl Race<'_> {
    fn target(&self, name: &'static CStr) -> Target {
        let dir = std::path::Path::new(self.root.to_str().unwrap())
            .join(name.to_str().unwrap());
        std::fs::create_dir(&dir).unwrap();
        std::fs::File::create(
            self.cache.join(format!("{}.db", name.to_str().unwrap())),
        )
        .unwrap();
        Target {
            name,
            root: path_text(&dir),
        }
    }
    fn observer(&self, id: u64) -> Session<'_> {
        let session = self.app.open(id);
        session.send(&context(self.root, Some(self.root)), OK);
        admission_test::initialize(&session);
        session
    }
    fn finish(&self) {
        self.workers.complete.store(true, Ordering::Release);
        wait(|| self.app.active() == 0);
    }
}
const FAST: &str = r#","mode":"fast","persistence":true"#;
impl Target {
    fn args(&self, extra: &str) -> String {
        format!(
            r#"{{"repo_path":"{}","name":"{}"{extra}}}"#,
            self.root.to_str().unwrap(),
            self.name.to_str().unwrap()
        )
    }
    fn frame(&self, extra: &str) -> Vec<u8> {
        let body=CString::new(format!(r#"{{"jsonrpc":"2.0","id":9300,"method":"tools/call","params":{{"name":"index_repository","arguments":{}}}}}"#,self.args(extra))).unwrap();
        wire::encode_text(wire::MCP, &body).unwrap()
    }
    fn index(&self, session: &Session<'_>, extra: &str) -> String {
        String::from_utf8(session.send(&self.frame(extra), OK).unwrap()).unwrap()
    }
    fn start(&self, r: &Race<'_>, session: &Session<'_>, expected: usize) {
        r.workers.complete.store(false, Ordering::Release);
        assert!(
            self.index(session, r#","async":true"#)
                .contains(r#""async":true"#)
        );
        wait(|| r.workers.count() == expected);
    }
}

#[test]
fn async_disable() {
    target(9320, true, c"disable-target", |r, s, t| {
        assert!(t.index(&s, "").contains("indexed"));
        assert_eq!(r.watch.count(), 2);
        t.start(r, &s, 2);
        r.auto_watch(c"false");
        r.finish();
        assert_eq!(r.watch.count(), 0);
    });
}
#[test]
fn callback_disable() {
    target(9322, true, c"callback-target", |r, s, t| {
        assert!(t.index(&s, "").contains("indexed"));
        assert_eq!(r.watch.count(), 2);
        r.auto_watch(c"false");
        assert_eq!(Index(r.app).watch(t.name, &t.root), 1);
        assert_eq!(r.watch.count(), 0);
        assert_eq!(r.workers.count(), 1);
    });
}
fn options(choice: Option<bool>) {
    target(9321, true, c"options-target", |r, s, t| {
        let default = match choice {
            None => c"auto",
            Some(true) => c"false",
            Some(false) => c"true",
        };
        r.setting(c"doc_candidates", default);
        let extra = choice.map_or_else(
            || FAST.to_owned(),
            |v| format!(r#"{FAST},"doc_candidates":{v}"#),
        );
        assert!(t.index(&s, &extra).contains("indexed"));
        if choice.is_none() {
            r.setting(c"doc_candidates", c"true");
        }
        assert_eq!(Index(r.app).watch(t.name, &t.root), 0);
        let starts = r.workers.starts.lock().unwrap();
        let args = starts[1].to_str().unwrap();
        assert_eq!(args.matches(r#""doc_candidates""#).count(), 1);
        let json: serde_json::Value = serde_json::from_str(args).unwrap();
        assert_eq!(json["mode"], "fast");
        assert_eq!(json["persistence"], true);
        assert_eq!(json["doc_candidates"], choice.unwrap_or(true));
    });
}
#[test]
fn current_default() {
    options(None);
}
#[test]
fn explicit_true() {
    options(Some(true));
}
#[test]
fn explicit_false() {
    options(Some(false));
}

#[test]
fn shared_target() {
    target(9301, true, c"custom-target", |r, s, t| {
        let other = r.target(c"second-target");
        let second = r.observer(9302);
        assert!(t.index(&s, FAST).contains("indexed"));
        assert_eq!(r.watch.count(), 2);
        assert!(other.index(&s, "").contains("indexed"));
        assert_eq!(r.watch.count(), 3);
        assert!(t.index(&second, FAST).contains("indexed"));
        assert_eq!(r.watch.count(), 3);
        thread::scope(|scope| {
            let app = Index(r.app);
            let job = scope.spawn(move || app.watch(t.name, &t.root));
            wait(|| r.workers.count() >= 4 && job.is_finished());
            assert_eq!(job.join().unwrap(), 0);
        });
        {
            let starts = r.workers.starts.lock().unwrap();
            assert!(starts[0].to_str().unwrap().contains("custom-target"));
            let args = starts[3].to_str().unwrap();
            assert!(args.contains(r#""mode":"fast""#));
            assert!(args.contains(r#""persistence":true"#));
        }
        drop(s);
        assert_eq!(r.watch.count(), 2);
        drop(second);
        assert_eq!(r.watch.count(), 0);
    });
}
#[test]
fn failed_target() {
    target(9303, true, c"failed-target", |r, s, t| {
        r.workers
            .script
            .lock()
            .unwrap()
            .extend((0..16).map(|_| Outcome::Crash));
        assert!(!t.index(&s, "").contains("indexed"));
        assert_eq!(r.watch.count(), 1);
    });
}
#[test]
fn disabled_target() {
    target(9304, false, c"no-watch-target", |r, s, t| {
        assert!(t.index(&s, "").contains("indexed"));
        assert_eq!(r.watch.count(), 0);
        drop(s);
        assert_eq!(r.watch.count(), 0);
    });
}
#[test]
fn one_shot() {
    target(9305, true, c"one-shot-target", |r, s, t| {
        let reply = s.send(&tool(t.args("")), OK).unwrap();
        assert!(String::from_utf8(reply).unwrap().contains("indexed"));
        assert_eq!(r.watch.count(), 1);
        drop(s);
        assert_eq!(r.watch.count(), 0);
    });
}
#[test]
fn cancelled_join() {
    target(9306, true, c"async-interest", |r, s, t| {
        t.start(r, &s, 1);
        let frame = t.frame("");
        thread::scope(|scope| {
            let _release = Release(r.workers);
            let job = spawn(scope, &s, 9307, &frame);
            // SAFETY: the fixture and target outlive this query.
            wait(||unsafe{cbm_daemon_application_job_subscribers(r.app.handle,t.name.as_ptr())}==2);
            s.cancel_request(9307);
            wait(|| job.is_finished());
            assert_eq!(job.join().unwrap().0, CANCELLED);
        });
        r.finish();
        assert_eq!(r.watch.count(), 2);
        drop(s);
        assert_eq!(r.watch.count(), 0);
    });
}
#[test]
fn ping_disable() {
    target(9308, true, c"toggle-target", |r, s, t| {
        assert!(t.index(&s, "").contains("indexed"));
        assert_eq!(r.watch.count(), 2);
        r.auto_watch(c"false");
        s.text(wire::MCP, cr#"{"jsonrpc":"2.0","id":9309,"method":"ping"}"#);
        assert_eq!(r.watch.count(), 0);
    });
}
#[test]
fn requester_left() {
    target(9310, true, c"disconnect-target", |r, s, t| {
        let _observer = r.observer(9311);
        t.start(r, &s, 1);
        drop(s);
        assert_eq!(r.watch.count(), 1);
        r.finish();
        assert_eq!(r.watch.count(), 1);
    });
}
