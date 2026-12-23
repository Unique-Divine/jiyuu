//! Recorded replies of the routes that read git and source files.
//!
//! `source_routes_golden.txt` was recorded from the C handlers. To record it
//! again, run the test with `MORI_RECORD_UI_SOURCE` set to any value.

use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::time::{Duration, Instant, SystemTime};

use rusqlite::{Connection, ffi, params};

const GOLDEN: &str = include_str!("source_routes_golden.txt");
const SCRATCH: &str = "MORI_UI_SOURCE_SCRATCH";
const RECORD: &str = "MORI_RECORD_UI_SOURCE";
const DAY: u64 = 24 * 60 * 60;

type Reply = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    *const c_char,
    *const c_void,
    usize,
    c_int,
);

unsafe extern "C" {
    fn cbm_alloc_init();
    fn cbm_store_open_path(path: *const c_char) -> *mut c_void;
    fn cbm_store_upsert_project(
        store: *mut c_void,
        name: *const c_char,
        root: *const c_char,
    ) -> c_int;
    fn cbm_store_generation_advance(store: *mut c_void) -> c_int;
    fn cbm_store_get_db(store: *mut c_void) -> *mut ffi::sqlite3;
    fn cbm_store_close(store: *mut c_void);
    fn cbm_http_server_new(port: c_int) -> *mut c_void;
    fn cbm_http_server_free(server: *mut c_void) -> bool;
    fn cbm_http_server_dispatch(
        server: *mut c_void,
        request: *const c_void,
        reply: Reply,
        context: *mut c_void,
    );
    fn mori_ui_http_parse_head_for_test(
        data: *const c_char,
        len: usize,
        request: *mut c_void,
        body_offset: *mut usize,
        content_length: *mut usize,
    ) -> c_int;
}

/// Room for one `cbm_http_req_t`, which the parser fills in.
type Request = [u64; 1024];

struct Sent {
    status: c_int,
    html: bool,
    body: Vec<u8>,
}

unsafe extern "C" fn record(
    context: *mut c_void,
    status: c_int,
    headers: *const c_char,
    body: *const c_void,
    len: usize,
    _: c_int,
) {
    // SAFETY: get() passes an Option<Sent>. The server passes C headers and
    // a readable body for the duration of the call.
    let (sent, headers, body) = unsafe {
        (
            &mut *context.cast::<Option<Sent>>(),
            CStr::from_ptr(headers).to_str().unwrap(),
            std::slice::from_raw_parts(body.cast::<u8>(), len),
        )
    };
    assert!(sent.is_none(), "one reply per request");
    let html = headers.contains("text/html");
    assert!(html || headers.contains("application/json"), "{headers}");
    *sent = Some(Sent {
        status,
        html,
        body: body.to_vec(),
    });
}

struct Server(*mut c_void);

impl Server {
    fn get(&self, target: &str) -> Sent {
        // HTTP/1.1 would need a Host header.
        let head = format!("GET {target} HTTP/1.0\r\n\r\n");
        let mut request: Request = [0; 1024];
        let (mut offset, mut length) = (0, 0);
        let mut sent: Option<Sent> = None;
        // SAFETY: the request buffer is larger than cbm_http_req_t, and all
        // pointers outlive the synchronous calls.
        unsafe {
            let parsed = mori_ui_http_parse_head_for_test(
                head.as_ptr().cast(),
                head.len(),
                (&raw mut request).cast(),
                &mut offset,
                &mut length,
            );
            if parsed != 0 {
                return Sent {
                    status: parsed,
                    html: false,
                    body: b"(rejected by the HTTP parser)".to_vec(),
                };
            }
            cbm_http_server_dispatch(
                self.0,
                (&raw const request).cast(),
                record,
                (&raw mut sent).cast(),
            );
        }
        sent.unwrap_or_else(|| panic!("no reply to {target}"))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: the server's loop never ran.
        assert!(unsafe { cbm_http_server_free(self.0) });
    }
}

struct Repo {
    root: PathBuf,
    now: u64,
}

impl Repo {
    fn git(&self, args: &[&str], envs: &[(&str, &str)]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .envs(envs.iter().copied())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn append(&self, file: &str) {
        let path = self.root.join(file);
        let mut text = fs::read_to_string(&path).unwrap_or_default();
        text.push_str("\n# touched\n");
        self.write(file, &text);
    }

    fn commit(&self, days_ago: u64, author: &str, subject: &str) {
        let date = format!("{} +0000", self.now - days_ago * DAY);
        let envs = [
            ("GIT_AUTHOR_NAME", author),
            ("GIT_AUTHOR_EMAIL", "a@example.invalid"),
            ("GIT_AUTHOR_DATE", &date),
            ("GIT_COMMITTER_NAME", author),
            ("GIT_COMMITTER_EMAIL", "a@example.invalid"),
            ("GIT_COMMITTER_DATE", &date),
        ];
        self.git(&["add", "-A"], &[]);
        self.git(
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--cleanup=verbatim",
                "-m",
                subject,
            ],
            &envs,
        );
    }
}

/// A call only shows its guards when its block has several lines: C asks for
/// the node that covers the whole line, and one statement does not.
const APP_PY: &str = "\
def main(mode, items):
    if mode > 2:
        start(mode)
        stop()
    elif mode == 1:
        stop()
        stop()
    else:
        while items:
            step(items.pop())
            stop()
    for item in items:
        try:
            step(item)
            stop()
        except (ValueError,
                KeyError):
            stop()
            stop()
    return (start(1)
            if mode
            else stop())


def start(n):
    return n


def stop():
    return 0


def step(item):
    return start(item)
";

/// The condition text is cut at 156 bytes. `spaced` has a space right before
/// the cut, and `accented` a two-byte character across it.
fn core_c() -> String {
    let spaced = format!("{} && tail_{}", "a".repeat(154), "b".repeat(40));
    let accented = format!("strcmp(s, \"{}é{}\")", "x".repeat(144), "y");
    format!(
        "\
int run(int mode, const char *s) {{
    switch (mode) {{
    case 1:
        slow(1);
        return fast(mode);
    default:
        break;
    }}
    if ({spaced}) {{
        return fast(1);
    }} else {{
        slow(mode);
        return slow(mode);
    }}
    do {{
        slow(2);
        slow(2);
    }} while (mode--);
    if ({accented}) {{
        accent(1);
        accent(1);
    }}
    return mode
        ? fast(3)
        : slow(4);
}}
"
    )
}

const UI_TS: &str = "\
export function render(rows: string[]) {
  rows.forEach((row) => {
    paint(row);
    paint(row);
  });
  for (const row of rows) {
    if (row) {
      paint(row);
      paint(row);
    }
  }
  try {
    paint('a');
    paint('a');
  } catch (error) {
    paint('b');
    paint('b');
  }
}
";

fn build_repo(root: PathBuf, now: u64) -> Repo {
    let repo = Repo { root, now };
    fs::create_dir_all(&repo.root).unwrap();
    repo.git(&["init", "-q", "-b", "main"], &[]);
    repo.git(
        &[
            "remote",
            "add",
            "origin",
            "https://user:token@github.com/acme/demo.git",
        ],
        &[],
    );
    repo.write("src/app.py", APP_PY);
    repo.write("src/core.c", &core_c());
    repo.write("web/ui.ts", UI_TS);
    repo.commit(700, "Old Hand", "older than both windows");
    repo.append("src/app.py");
    repo.commit(400, "Old Hand", "older than one year");
    repo.append("src/app.py");
    repo.append("src/util.py");
    repo.append("tests/test_app.py");
    repo.commit(300, "Alice", "Add util for #42: \"quoted\" \\ back/slash");
    repo.append("src/app.py");
    repo.append("web/ui.ts");
    repo.commit(200, "Bob: the builder", "colon: in author");
    // Equal counts come back in hash-table order, and only eight are shown.
    for (index, author) in [
        "Carol", "Dave", "Erin", "Frank", "Grace", "Heidi", "Ivan", "Judy",
        "Mallory", "Zoë",
    ]
    .iter()
    .enumerate()
    {
        repo.append("src/crowd.py");
        repo.commit(150 - index as u64, author, "crowd");
    }
    repo.append("src/crowd.py");
    repo.commit(120, "Judy", "crowd again");
    repo.append("src/naïve.py");
    repo.append("src/util.py");
    repo.commit(100, "Alice", "control \u{1b}[1m and \ttab");
    repo.append("src/util.py");
    repo.append("web/ui.ts");
    repo.commit(90, &"L".repeat(80), &"long subject ".repeat(30));
    // Both the 160 and the 240 byte cut fall inside a character.
    repo.append("src/wide.py");
    repo.commit(80, "Alice", &format!("x{}", "é".repeat(200)));
    for index in 0..35 {
        repo.append(&format!("gen/file{index:02}.txt"));
    }
    repo.append("src/app.py");
    repo.commit(70, "Bot", "mass change");
    repo.git(&["checkout", "-q", "-b", "side"], &[]);
    repo.append("src/side.py");
    repo.commit(60, "Bob: the builder", "side work");
    repo.git(&["checkout", "-q", "main"], &[]);
    repo.append("src/app.py");
    repo.append("src/core.c");
    repo.commit(50, "Alice", "main work");
    let date = format!("{} +0000", now - 40 * DAY);
    repo.git(
        &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
        &[
            ("GIT_AUTHOR_NAME", "Alice"),
            ("GIT_AUTHOR_EMAIL", "a@example.invalid"),
            ("GIT_AUTHOR_DATE", &date),
            ("GIT_COMMITTER_NAME", "Alice"),
            ("GIT_COMMITTER_EMAIL", "a@example.invalid"),
            ("GIT_COMMITTER_DATE", &date),
        ],
    );
    repo.append("src/util.py");
    repo
}

fn open_store(
    cache: &Path,
    project: &str,
    root: &Path,
    fill: impl FnOnce(&Connection),
) {
    let path =
        CString::new(cache.join(format!("{project}.db")).to_str().unwrap())
            .unwrap();
    let name = CString::new(project).unwrap();
    let root = CString::new(root.to_str().unwrap()).unwrap();
    // SAFETY: the store stays open for the non-owning connection.
    unsafe {
        let store = cbm_store_open_path(path.as_ptr());
        assert!(!store.is_null());
        assert_eq!(
            cbm_store_upsert_project(store, name.as_ptr(), root.as_ptr()),
            0
        );
        assert_eq!(cbm_store_generation_advance(store), 0);
        let db = Connection::from_handle(cbm_store_get_db(store)).unwrap();
        db.execute(
            "UPDATE projects SET indexed_at = '2026-01-02T03:04:05Z'",
            [],
        )
        .unwrap();
        fill(&db);
        drop(db);
        cbm_store_close(store);
    }
}

fn fill_demo(db: &Connection) {
    let node = |id: i64,
                label: &str,
                name: &str,
                file: &str,
                line: i64,
                props: &str| {
        db.execute(
            "INSERT INTO nodes(id, project, label, name, qualified_name,
             file_path, start_line, end_line, properties)
             VALUES (?1, 'demo', ?2, ?3, 'demo.' || ?3, ?4, ?5, ?5 + 3, ?6)",
            params![id, label, name, file, line, props],
        )
        .unwrap();
    };
    let app = "src/app.py";
    node(1, "File", "app_file", app, 0, "{}");
    node(
        2,
        "Function",
        "main",
        app,
        1,
        r#"{"complexity":12,"cognitive":21,"lines":16,"docstring":"d","is_exported":true,"is_entry_point":true}"#,
    );
    node(
        3,
        "Function",
        "start",
        app,
        18,
        r#"{"complexity":1,"cognitive":0,"lines":2,"is_exported":1}"#,
    );
    node(
        4,
        "Function",
        "stop",
        app,
        22,
        r#"{"complexity":2,"lines":2}"#,
    );
    node(5, "Function", "step", app, 26, "{}");
    node(
        6,
        "Function",
        "run",
        "src/core.c",
        1,
        r#"{"complexity":60,"cognitive":3.9,"lines":130}"#,
    );
    node(
        7,
        "Function",
        "fast",
        "src/core.c",
        30,
        r#"{"complexity":6}"#,
    );
    node(
        8,
        "Method",
        "slow",
        "src/core.c",
        40,
        r#"{"complexity":11}"#,
    );
    node(
        9,
        "Function",
        "render",
        "web/ui.ts",
        1,
        r#"{"complexity":10}"#,
    );
    node(10, "Function", "paint", "web/ui.ts", 9, r#"{"lines":31}"#);
    node(
        11,
        "Function",
        "test_main",
        "tests/test_app.py",
        1,
        r#"{"is_test":true,"complexity":2}"#,
    );
    node(
        12,
        "Function",
        "dead<&\">",
        "src/util.py",
        1,
        r#"{"lines":61}"#,
    );
    node(13, "Class", "Widget", "src/util.py", 9, "{}");
    node(14, "Function", "accent", "src/core.c", 50, "{}");
    for id in 20..32 {
        let file = format!("gen/file{id}.txt");
        let props = format!(r#"{{"complexity":{},"cognitive":5}}"#, id % 4 + 2);
        node(id, "Function", &format!("gen{id}"), &file, 1, &props);
    }
    let edge = |source: i64, target: i64, kind: &str, props: &str| {
        db.execute(
            "INSERT INTO edges(project, source_id, target_id, type, properties)
             VALUES ('demo', ?1, ?2, ?3, ?4)",
            params![source, target, kind, props],
        )
        .unwrap();
    };
    edge(2, 3, "CALLS", r#"{"line":3}"#);
    edge(2, 4, "CALLS", r#"{"line":6,"candidates":3}"#);
    edge(2, 5, "CALLS", r#"{"line":10,"candidates":1}"#);
    edge(5, 3, "CALLS", r#"{"line":20}"#);
    edge(5, 5, "CALLS", r#"{"line":14}"#);
    edge(4, 4, "CALLS", r#"{"line":18}"#);
    edge(4, 3, "CALLS", r#"{"line":22}"#);
    edge(6, 7, "CALLS", r#"{"line":5}"#);
    edge(6, 8, "CALLS", r#"{"line":12}"#);
    edge(7, 8, "CALLS", r#"{"line":16}"#);
    edge(8, 7, "CALLS", r#"{"line":25}"#);
    edge(6, 14, "CALLS", r#"{"line":20}"#);
    edge(9, 10, "CALLS", r#"{"line":8}"#);
    edge(10, 10, "CALLS", r#"{"line":16}"#);
    edge(10, 9, "CALLS", r#"{"line":3}"#);
    edge(11, 2, "CALLS", "{}");
    edge(11, 9, "CALLS", r#"{"line":999}"#);
    edge(11, 2, "TESTS", "{}");
    edge(13, 1, "IMPORTS", "{}");
    edge(3, 4, "SIMILAR_TO", "{}");
    edge(13, 3, "USAGE", "{}");
    edge(13, 4, "CALL_REFERENCE", "{}");
    db.execute_batch(
        "INSERT INTO projects VALUES('demo::missed', 'x', '/');
         INSERT INTO nodes(id, project, label, name, qualified_name)
         VALUES (90, 'demo::missed', 'File', 'a', 'a'),
                (91, 'demo::missed', 'File', 'b', 'b');
         INSERT INTO index_coverage VALUES
             ('demo', 'src/util.py', 'parse_partial', '1-2'),
             ('demo', 'src/wide.py', 'parse_partial', '3-4'),
             ('demo', 'big.bin', 'oversized', 'size');
         INSERT INTO index_coverage_meta(project, generation, index_mode,
             recorded_at, recording_status)
         VALUES ('demo', 'g', 'full', 'now', 'complete');",
    )
    .unwrap();
}

/// Every line the sidecar reader keeps, drops or prints another way.
fn old_history() -> String {
    let mut lines = String::new();
    for index in 0..58 {
        writeln!(lines, "{{\"indexed_at\":\"old{index}\"}}").unwrap();
    }
    lines.push_str(
        "not json\n\
         {\"z\":2.50,\"a\":[1,-2,null,true,\"\\u001b\\/\"],\"a\":{\"b\":1e3}}\n\
         {\"a\":1} trailing\n\
         [0.1000, 12345678901234567890]\n",
    );
    lines
}

const TARGETS: &[&str] = &[
    "/api/metrics?project=demo",
    "/api/metrics?project=demo",
    "/api/metrics/alias?x=1&project=demo",
    "/api/metrics?project=nogit",
    // Another project replaced the one cached reply, so this one is built
    // again and reads the line the first one wrote.
    "/api/metrics?project=demo",
    "/api/metrics?project=empty",
    "/api/metrics",
    "/api/metrics?project",
    "/api/metrics?project=",
    "/api/metrics?project=demo%zz",
    "/api/metrics?project=absent",
    "/api/metrics?project=..%2Fdemo",
    "/api/metrics?project=notadb",
    "/api/who?project=demo&file=src/app.py",
    "/api/who?project=demo&file=src/crowd.py",
    "/api/who?project=demo&file=src/util.py",
    "/api/who?project=demo&file=src/never.py",
    "/api/who?project=demo&file=src/app.py%zz",
    "/api/who?project=demo&file=src/app.py%",
    "/api/who?project=demo&file=src/app.py%00x",
    "/api/who?project=demo&file=%ff",
    "/api/who?project=demo",
    "/api/who?project=demo&file=",
    "/api/who?project=demo&file&file=src/app.py",
    "/api/who?project=demo&file={long}",
    "/api/who?project=nogit&file=src/app.py",
    "/api/who?file=src/app.py",
    "/api/who?project=absent&file=src/app.py",
    "/api/who?project=notadb&file=src/app.py",
    "/api/symbol-history?project=demo&file=src/app.py&start=1&end=4",
    "/api/symbol-history?project=demo&file=src/util.py&start=1x&end=2%zz",
    "/api/symbol-history?project=demo&file=src/crowd.py&start=1&end=40",
    "/api/symbol-history?project=demo&file=src/wide.py&start=1&end=2",
    "/api/symbol-history?project=demo&file=src/app.py&start=0&end=4",
    "/api/symbol-history?project=demo&file=src/app.py&start=5&end=4",
    "/api/symbol-history?project=demo&file=src/app.py&start=1&end=10000001",
    "/api/symbol-history?project=demo&file=src/app.py&start=90000&end=90001",
    "/api/symbol-history?project=demo&file=src/app.py",
    "/api/symbol-history?project=demo&start=1&end=2",
    "/api/symbol-history?project=demo&file=../x&start=1&end=2",
    "/api/symbol-history?project=demo&file=a%22b&start=1&end=2",
    "/api/symbol-history?project=demo&file=gone.py&start=1&end=2",
    "/api/symbol-history?project=nogit&file=src/app.py&start=1&end=2",
    "/api/symbol-history?project=empty&file=src/app.py&start=1&end=2",
    "/api/symbol-history?project=notadb&file=src/app.py&start=1&end=2",
    "/api/symbol-history",
    "/api/why?project=demo&id=3",
    "/api/why?project=demo&id=2",
    "/api/why?project=demo&id=2&dir=down",
    "/api/why?project=demo&id=4&dir=down%zz",
    "/api/why?project=demo&id=5&dir=downstream",
    "/api/why?project=demo&id=5&dir=up",
    "/api/why?project=demo&id=6&dir=down",
    "/api/why?project=demo&id=7&dir=up",
    "/api/why?project=demo&id=8&dir=down",
    "/api/why?project=demo&id=9",
    "/api/why?project=demo&id=9&dir=down",
    "/api/why?project=demo&id=10&dir=down",
    "/api/why?project=demo&id=10&dir=up",
    "/api/why?project=demo&id=14&dir=up",
    "/api/why?project=demo&id=1",
    "/api/why?project=demo&qn=demo.stop",
    "/api/why?project=demo&id=-1&qn=demo.stop",
    "/api/why?project=demo&id=3&qn=demo.stop",
    "/api/why?project=demo&qn=demo.none",
    "/api/why?project=demo&id=-1",
    "/api/why?project=demo&id=abc",
    "/api/why?project=demo&id=999",
    "/api/why?project=demo&id=%zz",
    "/api/why?project=demo",
    "/api/why?project=nogit&id=2&dir=down",
    "/api/why?project=empty&id=1",
    "/api/why?project=absent&id=1",
    "/api/why?project=notadb&id=1",
    "/api/handout?project=demo",
    "/api/handout?project=nogit",
    "/api/handout?project=empty",
    "/api/handout",
    "/api/handout?project=absent",
    "/api/handout?project=notadb",
    "/api/impact-analysis?project=demo&file=src/app.py",
    "/api/impact-analysis?project=demo&file=src/app.py&node=%23999",
    "/api/impact-analysis?project=demo&file=src/app.py&node=%233",
    "/api/impact-analysis?project=demo&file=src/app.py&node=demo.stop",
    "/api/impact-analysis?project=demo&file=src/app.py&node=%23x&refresh=1",
    "/api/impact-analysis?project=demo&file=src/core.c&refresh=10",
    "/api/impact-analysis?project=demo&file=src/util.py%zz",
    "/api/impact-analysis?project=demo&file=src/na%C3%AFve.py",
    "/api/impact-analysis?project=demo&file=src/wide.py",
    "/api/impact-analysis?project=demo&file=gen/file03.txt",
    "/api/impact-analysis?project=demo&file=%ff.py",
    "/api/impact-analysis?project=demo&file=..",
    "/api/impact-analysis?project=demo&file=a/../b",
    "/api/impact-analysis?project=demo&file=a..b",
    "/api/impact-analysis?project=demo&file=/etc/passwd",
    "/api/impact-analysis?project=demo&file=c:x",
    "/api/impact-analysis?project=demo&file=a%0Ab",
    "/api/impact-analysis?project=demo&file={long}",
    "/api/impact-analysis?project=demo",
    "/api/impact-analysis?project=nogit&file=src/app.py",
    "/api/impact-analysis?project=empty&file=src/app.py",
    "/api/impact-analysis?project=notadb&file=src/app.py",
    "/api/impact-analysis",
];

/// Replace what differs between two runs: commit ids and dates, the store
/// generation, and the clock.
fn normalize(body: &str, repo: &Repo) -> String {
    let mut text = body.to_owned();
    let log = repo.git(&["log", "--all", "--format=%H %h %ct %s"], &[]);
    for line in log.lines() {
        let mut fields = line.splitn(4, ' ');
        let mut field = || fields.next().unwrap();
        let (full, short, time) = (field(), field(), field());
        let days = (repo.now - time.parse::<u64>().unwrap()) / DAY;
        text = text
            .replace(full, &format!("<commit-{days}>"))
            .replace(&format!("\"{short}\""), &format!("\"<short-{days}>\""))
            .replace(time, &format!("<time-{days}>"));
    }
    let cut = |text: String, before: &str, keep: fn(char) -> bool| {
        let Some(at) = text.find(before).map(|at| at + before.len()) else {
            return text;
        };
        let end = text[at..].find(keep).map_or(text.len(), |len| at + len);
        assert!(end > at, "{before} has a value");
        format!("{}<run>{}", &text[..at], &text[end..])
    };
    let text = cut(text, "\"computed_at\":", |c| !c.is_ascii_digit());
    let text = cut(text, "\"generation\":\"", |c| c == '"');
    cut(text, "Generated ", |c| c.is_ascii_alphabetic())
}

fn replies(scratch: &Path) -> String {
    let cache = scratch.join("cache");
    let repo = scratch.join("repo");
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let repo = build_repo(repo, now);
    let gone = scratch.join("gone");
    fs::write(cache.join("notadb.db"), "not a database").unwrap();
    fs::write(cache.join("atlas-metrics-nogit.jsonl"), old_history()).unwrap();
    // SAFETY: this process runs only this test.
    unsafe { cbm_alloc_init() };
    open_store(&cache, "demo", &repo.root, fill_demo);
    open_store(&cache, "nogit", &gone, |db| {
        db.execute_batch(
            r#"INSERT INTO nodes(id, project, label, name, qualified_name,
                 file_path, properties)
               VALUES (1, 'nogit', 'Function', 'a', 'a', 'src/app.py',
                       '{"complexity":1}'),
                      (2, 'nogit', 'Function', 'b', 'b', NULL,
                       '{"complexity":"3x"}'),
                      (3, 'nogit', 'Function', 'c', 'c', 'x.py', '{bad');
               INSERT INTO edges(project, source_id, target_id, type,
                 properties)
               VALUES ('nogit', 2, 1, 'CALLS', '{"line":2}');"#,
        )
        .unwrap();
    });
    open_store(&cache, "empty", Path::new(""), |_| {});

    // SAFETY: the server only binds a free port. Its loop never runs.
    let server = Server(unsafe { cbm_http_server_new(0) });
    assert_ne!(server.0, ptr::null_mut());
    let long = "l".repeat(1024);
    let mut out = String::new();
    for target in TARGETS {
        let request = target.replace("{long}", &long);
        let mut sent = server.get(&request);
        if sent.body == br#"{"status":"pending"}"# {
            writeln!(out, "GET {target}\n200 json\n(pending)").unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            // A poll that asks for a refresh would start over.
            let poll = request.replace("&refresh=1", "&refresh=0");
            while sent.body == br#"{"status":"pending"}"# {
                assert!(Instant::now() < deadline, "{target} stays pending");
                std::thread::sleep(Duration::from_millis(5));
                sent = server.get(&poll);
            }
        } else {
            writeln!(out, "GET {target}").unwrap();
        }
        let kind = if sent.html { "html" } else { "json" };
        let body = std::str::from_utf8(&sent.body).unwrap();
        writeln!(out, "{} {kind}\n{}\n", sent.status, normalize(body, &repo))
            .unwrap();
    }
    for project in ["demo", "nogit", "empty"] {
        let file = format!("atlas-metrics-{project}.jsonl");
        let text = fs::read_to_string(cache.join(&file)).unwrap();
        let last = text.lines().last().unwrap();
        let count = text.lines().count();
        writeln!(out, "{file}: {count} lines, last\n{last}\n").unwrap();
    }
    out
}

#[test]
fn source_routes_reply_as_recorded() {
    if let Some(scratch) = std::env::var_os(SCRATCH) {
        let scratch = Path::new(&scratch);
        fs::write(scratch.join("replies"), replies(scratch)).unwrap();
        return;
    }
    // The cache directory and git settings come from the environment, which
    // other tests share, so the requests run in a process of their own.
    let scratch = std::env::temp_dir()
        .join(format!("mori-ui-source-{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(scratch.join("cache")).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([std::thread::current().name().unwrap(), "--exact"])
        // A project without a root path asks git about the working directory.
        .current_dir(&scratch)
        .env_clear()
        .env("HOME", &scratch)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("TMPDIR", std::env::temp_dir())
        .env("CBM_CACHE_DIR", scratch.join("cache"))
        .env("GIT_CONFIG_NOSYSTEM", OsStr::new("1"))
        .env(SCRATCH, &scratch)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let actual = fs::read_to_string(scratch.join("replies")).unwrap();
    fs::remove_dir_all(&scratch).unwrap();
    if std::env::var_os(RECORD).is_some() {
        let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../src/ui/source_routes_golden.txt");
        fs::write(golden, actual).unwrap();
        return;
    }
    for (actual, expected) in actual.split("\nGET ").zip(GOLDEN.split("\nGET "))
    {
        assert_eq!(actual, expected);
    }
    assert_eq!(actual.len(), GOLDEN.len());
}
