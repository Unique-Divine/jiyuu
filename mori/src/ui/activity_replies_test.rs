//! Replays requests to the log, activity and settings routes and compares
//! every reply, database row and written file with a recording of the C
//! handlers. `MORI_UI_RECORD=1` rewrites the recording.
//!
//! The cache directory comes from the environment, so the test runs its
//! scenarios in a child process.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write as _};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::JoinHandle;

use rusqlite::Connection;
use sha2::{Digest, Sha256};

use crate::settings::runtime::UiConfig;
use crate::settings::test_dir::TestDir;

const CHILD: &str = "MORI_UI_REPLAY_DIR";
const RECORDING: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../src/ui/activity_replies.recorded"
);

unsafe extern "C" {
    fn cbm_alloc_init();
    fn cbm_http_server_new(port: c_int) -> *mut c_void;
    fn cbm_http_server_free(server: *mut c_void) -> bool;
    fn cbm_http_server_schedule_run(server: *mut c_void) -> bool;
    fn cbm_http_server_run(server: *mut c_void);
    fn cbm_http_server_stop(server: *mut c_void);
    fn cbm_http_server_port(server: *const c_void) -> c_int;
    fn cbm_ui_log_append(line: *const c_char);
    fn cbm_ui_log_close();
    fn cbm_ui_config_load(config: *mut UiConfig);
    fn cbm_ui_config_save(config: *const UiConfig) -> bool;
    fn cbm_ui_config_path(buffer: *mut c_char, size: c_int);
}

struct Server {
    handle: usize,
    thread: Option<JoinHandle<()>>,
    port: c_int,
}

impl Server {
    fn start() -> Self {
        // SAFETY: the allocator is ready before the server, and the thread
        // is the server's only event loop.
        unsafe {
            cbm_alloc_init();
            let server = cbm_http_server_new(0);
            assert!(!server.is_null());
            assert!(cbm_http_server_schedule_run(server));
            let handle = server as usize;
            Self {
                handle,
                port: cbm_http_server_port(server),
                thread: Some(std::thread::spawn(move || {
                    cbm_http_server_run(handle as *mut c_void);
                })),
            }
        }
    }

    fn send(&self, request: &[u8]) -> Vec<u8> {
        let mut socket =
            TcpStream::connect(("127.0.0.1", self.port as u16)).unwrap();
        socket.write_all(request).unwrap();
        let mut reply = Vec::new();
        socket.read_to_end(&mut reply).unwrap();
        reply
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: the loop has ended and joined before the server is freed.
        unsafe {
            cbm_http_server_stop(self.handle as *mut c_void);
            self.thread.take().unwrap().join().unwrap();
            assert!(cbm_http_server_free(self.handle as *mut c_void));
        }
    }
}

/// One cache directory with a server on it, and the transcript so far.
struct Replay<'a> {
    out: &'a mut String,
    root: PathBuf,
    cache: PathBuf,
    server: Option<Server>,
}

impl<'a> Replay<'a> {
    fn new(out: &'a mut String, root: &Path, name: &str) -> Self {
        let cache = root.join(name);
        fs::create_dir(&cache).unwrap();
        // Without a file, a build with UI assets reports the UI as enabled.
        fs::write(cache.join("config.json"), r#"{"ui_enabled":false}"#).unwrap();
        // SAFETY: no server thread runs between scenarios.
        unsafe {
            std::env::set_var("CBM_CACHE_DIR", &cache);
            std::env::remove_var("CBM_UI_LOG_ROTATE_BYTES");
        }
        writeln!(out, "# {name}").unwrap();
        Self {
            out,
            root: root.to_owned(),
            cache,
            server: None,
        }
    }

    fn note(&mut self, label: &str, bytes: &[u8]) {
        let text = bytes.escape_ascii().to_string();
        let text = text
            .replace(self.cache.to_str().unwrap(), "{CACHE}")
            .replace(self.root.to_str().unwrap(), "{ROOT}");
        let text = shorten(mask(&text));
        writeln!(self.out, "{label}\n    {text}").unwrap();
    }

    fn request(&mut self, label: &str, request: &[u8]) -> Vec<u8> {
        let server = self.server.get_or_insert_with(Server::start);
        let reply = server.send(request);
        let port = format!("127.0.0.1:{}", server.port);
        let split = reply
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("reply has a head");
        let (head, body) = (&reply[..split], reply[split + 4..].to_vec());
        let head = String::from_utf8(head.to_vec()).unwrap();
        let head = head
            .replace(
                &format!("Content-Length: {}", body.len()),
                "Content-Length: {BODY}",
            )
            .replace(&port, "{HOST}");
        self.note(label, &[head.as_bytes(), b"\r\n\r\n", &body].concat());
        body
    }

    fn get(&mut self, target: &str) -> Vec<u8> {
        self.get_with(target, "")
    }

    fn get_with(&mut self, target: &str, headers: &str) -> Vec<u8> {
        let port = self.server.get_or_insert_with(Server::start).port;
        self.request(
            &format!("GET {target} {}", headers.trim_end()),
            format!(
                "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}\r\n"
            )
            .as_bytes(),
        )
    }

    fn post(&mut self, label: &str, path: &str, body: &[u8]) -> Vec<u8> {
        let port = self.server.get_or_insert_with(Server::start).port;
        let mut request = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(body);
        self.request(&format!("POST {path} {label}"), &request)
    }

    fn append(&self, line: &[u8]) {
        let line = CString::new(line).unwrap();
        // SAFETY: the line is a C string.
        unsafe { cbm_ui_log_append(line.as_ptr()) };
    }

    /// Run SQL on the journal from another connection.
    fn sql(&self, sql: &str) {
        Connection::open(self.cache.join("activity.db"))
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    fn table(&mut self, name: &str, order: &str) {
        let db = Connection::open(self.cache.join("activity.db")).unwrap();
        let mut statement = db
            .prepare(&format!("SELECT * FROM {name} ORDER BY {order}"))
            .unwrap();
        let columns = statement.column_count();
        let mut rows = statement.query([]).unwrap();
        let mut lines = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            let cells: Vec<String> = (0..columns)
                .map(|column| {
                    use rusqlite::types::ValueRef;
                    match row.get_ref(column).unwrap() {
                        ValueRef::Text(text) => {
                            format!("'{}'", text.escape_ascii())
                        }
                        other => format!("{other:?}"),
                    }
                })
                .collect();
            lines.push(cells.join(" | "));
        }
        for (index, line) in lines.iter().enumerate() {
            self.note(&format!("{name}[{index}]"), line.as_bytes());
        }
    }

    fn file(&mut self, name: &str) {
        match fs::read(self.cache.join(name)) {
            Ok(bytes) => self.note(&format!("file {name}"), &bytes),
            Err(error) => self.note(
                &format!("file {name}"),
                error.kind().to_string().as_bytes(),
            ),
        }
    }

    fn stop(&mut self) {
        self.server = None;
    }
}

impl Drop for Replay<'_> {
    fn drop(&mut self) {
        self.server = None;
        // SAFETY: no server or log producer uses the journal now.
        unsafe { cbm_ui_log_close() };
    }
}

/// Keep the start and a digest of a long reply, so the recording stays small.
fn shorten(text: String) -> String {
    if text.len() <= 2048 {
        return text;
    }
    let digest = Sha256::digest(&text);
    format!(
        "{}... {} bytes, sha256 {digest:x}",
        &text[..512],
        text.len()
    )
}

/// Hide values that differ between runs: the journal generation, the
/// settings revision and the current time. Fixture times start in 2001.
fn mask(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let shaped = |shape: &str| {
            rest.len() >= shape.len()
                && rest
                    .bytes()
                    .zip(shape.bytes())
                    .all(|(byte, kind)| match kind {
                        b'0' => byte.is_ascii_digit(),
                        b'x' => byte.is_ascii_hexdigit(),
                        _ => byte == kind,
                    })
        };
        let (skip, name) = if rest.starts_with("2001-") {
            (0, "")
        } else if shaped("0000-00-00T00:00:00.000Z") {
            (24, "{NOW.MS}")
        } else if shaped("0000-00-00T00:00:00Z") {
            (20, "{NOW}")
        } else if shaped(&"x".repeat(64)) {
            (64, "{HEX64}")
        } else if shaped(&"x".repeat(32)) && !shaped(&"0".repeat(32)) {
            (32, "{HEX32}")
        } else {
            (0, "")
        };
        if skip > 0 {
            out.push_str(name);
            rest = &rest[skip..];
        } else {
            out.push_str(&rest[..1]);
            rest = &rest[1..];
        }
    }
    out
}

fn ui_config(out: &mut String, root: &Path) {
    let mut replay = Replay::new(out, root, "ui-config");
    replay.get("/api/ui-config");
    for language in ["zh-CN,zh;q=0.9", "en-US,zh;q=0.5", "ZH", "fr", ""] {
        replay.get_with(
            "/api/ui-config",
            &format!("Accept-Language: {language}\r\n"),
        );
    }
    replay.get("/api/ui-config/");
    replay.get("/api/ui-config?lang=zh");
    for pinned in ["zh", "en", "auto"] {
        set(&mut replay, &format!(r#"{{"ui-lang":"{pinned}"}}"#));
        replay.get_with("/api/ui-config", "Accept-Language: zh\r\n");
        replay.get("/api/ui-config");
    }
}

/// Save settings against the current revision.
fn set(replay: &mut Replay<'_>, changes: &str) {
    let snapshot = replay.get("/api/config");
    let snapshot: serde_json::Value = serde_json::from_slice(&snapshot).unwrap();
    let body = format!(
        r#"{{"revision":{},"changes":{changes}}}"#,
        snapshot["revision"]
    );
    replay.post(changes, "/api/config", body.as_bytes());
}

fn config(out: &mut String, root: &Path) {
    let mut replay = Replay::new(out, root, "config");
    replay.get("/api/config");
    replay.get("/api/config?x=1");
    replay.get("/api/config-extra");
    set(&mut replay, r#"{"auto_index":"true"}"#);
    set(&mut replay, r#"{"no_such_key":"true"}"#);
    set(&mut replay, r#"{"ui_port":"70000"}"#);
    for body in [
        &b""[..],
        b"{",
        b"{}",
        br#"{"revision":"stale","changes":{"auto_index":"false"}}"#,
        b"{}\0",
    ] {
        replay.post(&body.escape_ascii().to_string(), "/api/config", body);
    }
    let port = replay.server.as_ref().unwrap().port;
    let request = format!(
        "POST /api/config HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Content-Type: text/plain\r\nContent-Length: 2\r\n\r\n{{}}"
    );
    replay.request("POST /api/config as text/plain", request.as_bytes());
}

fn logs(out: &mut String, root: &Path) {
    let mut replay = Replay::new(out, root, "logs");
    replay.get("/api/logs");
    let long_atom = format!(
        "level=info msg={} project={}",
        "m".repeat(300),
        "p".repeat(256)
    );
    let long_line = format!("level=warn msg=long {}", "x".repeat(9000));
    let edge = format!("level=info msg=edge project={}", "q".repeat(255));
    let deep = format!("{}1{}", "[".repeat(200), "]".repeat(200));
    let lines: &[&[u8]] = &[
        b"level=error msg=index.failed project=alpha path=src/a.c",
        b"level=warn msg=slow project=alpha",
        b"level=debug msg=trace project=beta",
        b"level=info msg=http.request path=/api project=",
        b"level=error",
        b"level=errors msg=none",
        b"ui.error console: broken project=alpha",
        b"ui.warn console: careful",
        b"daemon says [ui/ something",
        b"plain text project=alpha",
        b"",
        b"123",
        br#""level=error msg=x""#,
        br#"{"level":"error","msg":"json.msg","source":"s","project":"alpha"}"#,
        br#"{"level":"warn","source":"json.source","project":""}"#,
        br#"{"level":"debug","event":"msg=inner tail"}"#,
        br#"{"level":"loud","msg":5,"project":7}"#,
        br#"{"level":"error","level":"info","msg":"first wins"}"#,
        br#"{"level":"info","msg":"a\u0000b","project":"al\u0000pha"}"#,
        br#"{"level":"info","session":"s1","seq":1,"source":"rpc","message":"via json"}"#,
        br#"{"level":"info","session":"s1","seq":1,"source":"rpc","message":"again"}"#,
        br#"{"level":"info","session":"s1","seq":18446744073709551615,"message":"m"}"#,
        br#"{"level":"info","session":"s1","seq":1.0,"message":"real seq"}"#,
        br#"{"level":"info","trailing":1,}"#,
        b"level=info msg=ctl \x1b[31mred\x01\x7f \"quoted\" back\\slash tab\tnl\nend",
        "level=info msg=caf\u{e9} \u{4e2d}\u{6587} project=\u{e9}t\u{e9}".as_bytes(),
        b"level=info\tmsg=tabbed\tproject=gamma\r\n",
        b"level=info msg= project=delta",
        long_atom.as_bytes(),
        long_line.as_bytes(),
        edge.as_bytes(),
        deep.as_bytes(),
    ];
    for line in lines {
        replay.append(line);
    }
    // SAFETY: a null line is ignored.
    unsafe { cbm_ui_log_append(std::ptr::null()) };
    replay.table("daemon_logs", "id");
    let long_query = format!("/api/logs?q={}", "a".repeat(257));
    let widest_query = format!("/api/logs?q={}", "a".repeat(256));
    let long_project = format!("/api/logs?project={}", "a".repeat(256));
    for target in [
        "/api/logs",
        "/api/logs?lines=2",
        "/api/logs?lines=0",
        "/api/logs?lines=-1",
        "/api/logs?lines=501",
        "/api/logs?lines=3x",
        "/api/logs?lines=x",
        "/api/logs?lines=%zz",
        "/api/logs?lines=2%zz",
        "/api/logs?lines=4294967298",
        "/api/logs?lines=0000000000000002",
        "/api/logs?lines=1&lines=2",
        "/api/logs?after=0&lines=2",
        "/api/logs?after=30",
        "/api/logs?after=-5&lines=1",
        "/api/logs?after=999",
        "/api/logs?after=30x",
        "/api/logs?after=30%zz&lines=1",
        "/api/logs?after=99999999999999999999",
        "/api/logs?min_level=error",
        "/api/logs?min_level=warn",
        "/api/logs?min_level=info&lines=3",
        "/api/logs?min_level=debug&lines=3",
        "/api/logs?level=error",
        "/api/logs?min_level=%zz&level=error",
        "/api/logs?min_level=bogus&level=error&lines=1",
        "/api/logs?project=alpha",
        "/api/logs?project=alpha&min_level=error&lines=1",
        "/api/logs?project=alpha&after=1&lines=1",
        "/api/logs?project=missing",
        "/api/logs?project=%C3%A9t%C3%A9",
        "/api/logs?project=",
        "/api/logs?project",
        "/api/logs?project=a%zz",
        "/api/logs?project=%FF",
        "/api/logs?scope=daemon&lines=1",
        "/api/logs?scope=unattributed&lines=2",
        "/api/logs?scope=other",
        "/api/logs?scope=",
        "/api/logs?scope=daemon&project=alpha",
        "/api/logs?q=INDEX",
        "/api/logs?q=index+failed",
        "/api/logs?q=%25",
        "/api/logs?q=alpha&lines=2",
        "/api/logs?q=%22quoted%22",
        "/api/logs?q=",
        "/api/logs?q",
        "/api/logs?qq=1&lines=1",
        "/api/logs?q=%zz",
        "/api/logs?q=%FF",
        "/api/logs?&&lines=1",
        "/api/logsother?lines=1",
        "/api/logs/x?lines=1",
        "/api/log",
        &long_query,
        &widest_query,
        &long_project,
    ] {
        replay.get(target);
    }
    replay.stop();
    replay.get("/api/logs?lines=1");
}

/// A stored line the JSON writer refuses sends readers to the memory ring.
fn undecodable(out: &mut String, root: &Path) {
    let mut replay = Replay::new(out, root, "undecodable");
    replay.append(b"level=error msg=before");
    replay.append(b"level=error msg=bad \xff \"q\" \\ \n\t\x01");
    replay.append(format!("level=info {}", "y".repeat(600)).as_bytes());
    replay.table("daemon_logs", "id");
    for target in [
        "/api/logs?lines=3",
        "/api/logs?lines=1",
        "/api/logs?after=2",
        "/api/logs?min_level=error&lines=3",
        "/api/logs?q=bad",
        "/api/logs?q=before",
        "/api/logs?scope=unattributed",
        "/api/logs?scope=daemon&lines=3",
    ] {
        replay.get(target);
    }
    // 48 and 400 byte cuts can split a character in the legacy line.
    let message = format!("x{}", "\u{e9}".repeat(300));
    let body = format!(
        r#"{{"session":"cut","entries":[{{"seq":1,"message":"{message}"}}]}}"#
    );
    replay.post("split character", "/api/ui-log", body.as_bytes());
    replay.get("/api/logs?after=3");
    replay.get("/api/logs?lines=1");
    replay.get("/api/ui-log");
}

fn agents(out: &mut String, root: &Path) {
    let mut replay = Replay::new(out, root, "agents");
    replay.get("/api/agent-events");
    let event = |seq: &str| {
        format!(
            r#"{{"ts":1000,"agent":"a","run":"r","seq":{seq},"phase":"end","tool":"Read"}}"#
        )
    };
    let batch =
        |events: &str| format!(r#"{{"project":"demo","events":[{events}]}}"#);
    let full = r#"{"tool":"Edit","extra":"dropped","ts":1000.5,"agent":"a","run":"r","seq":1,
        "phase":"start","path":"src/\u0001\/a.rs","lines":[1,-2,3.25,1e30,1E-7,18446744073709551615],
        "detail":{"b":1,"a":{"z":null,"y":[true,false]},"b":2,"nul":"x\u0000y"},"intent":"\u4e2d \ud83d\ude00",
        "source":"\b\f\n\r\t\u001f\u007f","replay":true,"ts_recorded":-0.0}"#;
    let valid = [
        ("full", batch(full)),
        ("again", batch(full)),
        ("empty batch", batch("")),
        (
            "two",
            batch(&[event("2"), event("9007199254740991")].join(",")),
        ),
        ("half duplicate", batch(&[event("2"), event("3")].join(","))),
        ("no project", format!(r#"{{"events":[{}]}}"#, event("4"))),
        (
            "numeric project",
            format!(r#"{{"project":5,"events":[{}]}}"#, event("5")),
        ),
        (
            "NUL in project",
            format!(r#"{{"project":"de\u0000mo","events":[{}]}}"#, event("6")),
        ),
        (
            "widest project",
            format!(
                r#"{{"project":"{}","events":[{}]}}"#,
                "p".repeat(255),
                event("7")
            ),
        ),
        ("hundred", batch(&vec![event("50"); 100].join(","))),
        ("negative zero", batch(&event("-0"))),
        (
            "deep",
            batch(&event("8").replace(
                "}",
                &format!(
                    r#","detail":{}{}}}"#,
                    "[".repeat(500),
                    "]".repeat(500)
                ),
            )),
        ),
    ];
    for (label, body) in &valid {
        replay.post(label, "/api/agent-events", body.as_bytes());
    }
    let long = "x".repeat(256);
    let mut invalid = vec![
        ("empty", String::new()),
        ("not JSON", "{".into()),
        ("array", "[]".into()),
        ("no events", r#"{"project":"demo"}"#.into()),
        ("events object", r#"{"events":{}}"#.into()),
        ("scalar event", batch("1")),
        (
            "long project",
            format!(r#"{{"project":"{long}","events":[]}}"#),
        ),
        ("101 events", batch(&vec![event("60"); 101].join(","))),
        (
            "one bad event",
            batch(&[event("61"), "{}".into()].join(",")),
        ),
        (
            "large payload",
            batch(&event("62").replace(
                "}",
                &format!(r#","detail":"{}"}}"#, "d".repeat(16300)),
            )),
        ),
        (
            "payload over the limit",
            batch(
                &[
                    event("63"),
                    event("64").replace(
                        "}",
                        &format!(r#","detail":"{}"}}"#, "d".repeat(17000)),
                    ),
                ]
                .join(","),
            ),
        ),
        ("text after a NUL", format!("{}\0junk", batch(&event("65")))),
    ];
    for (from, to) in [
        (r#""seq":70"#, r#""seq":-1"#),
        (r#""seq":70"#, r#""seq":1.0"#),
        (r#""seq":70"#, r#""seq":"1""#),
        (r#""seq":70"#, r#""seq":9007199254740992"#),
        (r#""seq":70"#, r#""seq":18446744073709551615"#),
        (r#""ts":1000"#, r#""ts":-1"#),
        (r#""ts":1000"#, r#""ts":"1""#),
        (r#""ts":1000"#, r#""ts":8640000000000001"#),
        (r#""end""#, r#""End""#),
        (r#""run":"r""#, r#""run":"""#),
        (r#""run":"r""#, r#""run":"\u0000r""#),
        (r#""agent":"a","#, ""),
        (r#""Read""#, "null"),
    ] {
        invalid.push((to, batch(&event("70").replace(from, to))));
    }
    let wide =
        event("71").replace(r#""run":"r""#, &format!(r#""run":"{long}""#));
    invalid.push(("long run", batch(&wide)));
    for (label, body) in &invalid {
        replay.post(label, "/api/agent-events", body.as_bytes());
    }
    replay.table("agent_events", "id");
    for target in [
        "/api/agent-events?project=demo",
        "/api/agent-events?project=demo&limit=1",
        "/api/agent-events?project=demo&limit=2&after=1",
        "/api/agent-events?project=demo&limit=0",
        "/api/agent-events?project=demo&limit=501",
        "/api/agent-events?project=demo&limit=1x",
        "/api/agent-events?project=demo&limit=1%zz",
        "/api/agent-events?project=demo&after=2%zz",
        "/api/agent-events?project=demo&after=2%00",
        "/api/agent-events?project=demo&after=99999",
        "/api/agent-events?project=demo&after=-1&limit=1",
        "/api/agent-events?project=demo%zz&limit=1",
        "/api/agent-events?project=demo%4&limit=1",
        "/api/agent-events?project=de",
        "/api/agent-events?project=other&after=5",
        "/api/agent-events?project=",
        "/api/agent-events?project=%FF",
        "/api/agent-events?project=5",
        "/api/agent-events/x",
    ] {
        replay.get(target);
    }
    replay.sql(
        "WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v+1 FROM n WHERE v<9999)
         INSERT INTO agent_events(project,run,seq,payload)
         SELECT 'filler','f',v,'{}' FROM n;
         INSERT INTO agent_events(project,run,seq,payload) VALUES('demo','bad',1,'{');",
    );
    replay.post(
        "retention",
        "/api/agent-events",
        batch(&event("80")).as_bytes(),
    );
    replay.table("agent_retention", "project");
    replay.table("agent_retired", "project,run");
    replay.post(
        "retired",
        "/api/agent-events",
        batch(&event("3")).as_bytes(),
    );
    replay.get("/api/agent-events?project=demo");
    replay.get("/api/agent-events?project=filler&limit=1");
}

fn ui_log(out: &mut String, root: &Path) {
    let mut replay = Replay::new(out, root, "ui-log");
    replay.get("/api/ui-log");
    let wide = format!("{}\u{e9}tail", "w".repeat(4095));
    let exact = "e".repeat(4096);
    let escaped = r"\b".repeat(4096);
    let oversize = format!(
        r#"{{"session":"over","entries":[{{"seq":1,"message":"{escaped}","detail":"{escaped}","stack":"{escaped}","url":"{escaped}"}},{{"seq":2,"message":"{escaped}","detail":"{escaped}","stack":"{escaped}"}}]}}"#
    );
    assert!(oversize.len() < 65536);
    let many: Vec<String> = (0..103)
        .map(|seq| format!(r#"{{"seq":{seq},"message":"m{seq}"}}"#))
        .collect();
    let sized = |length: usize| {
        let empty = r#"{"entries":[{"message":""}]}"#.len();
        format!(
            r#"{{"entries":[{{"message":"{}"}}]}}"#,
            "a".repeat(length - empty)
        )
    };
    let bodies = [
        ("empty", String::new()),
        ("not JSON", "nope".into()),
        ("array", "[]".into()),
        ("no entries", r#"{"page":"/"}"#.into()),
        ("entries object", r#"{"entries":{}}"#.into()),
        ("NUL after JSON", "{\"entries\":[]}\0".into()),
        ("over 64 KiB", sized(65537)),
        ("no entry", r#"{"entries":[]}"#.into()),
        ("not objects", r#"{"entries":[42,null,"x",[],{"message":"kept"}]}"#.into()),
        ("levels", r#"{"page":"/?p=1","session":"levels","project":"alpha","entries":[
            {"seq":1,"level":"debug"},{"seq":2,"level":"log"},{"seq":3,"level":"info"},
            {"seq":4,"level":"warn"},{"seq":5,"level":"error"},{"seq":6,"level":"fatal"},
            {"seq":7,"level":3},{"seq":8}]}"#.into()),
        ("every field", r#"{"page":"/p\"\\","session":"s\u0001\n","project":"alpha","entries":[
            {"project":"beta","col":7,"line":-3,"url":"u\t","stack":"a\r\n","detail":"d\u001b\u007f/",
             "message":"\u4e2d \ud83d\ude00","source":"console","level":"error","ts":"2001-02-03T04:05:06Z","seq":9},
            {"project":null,"seq":10},{"project":"","seq":11},{"project":5,"seq":12},
            {"project":"\u0000x","seq":13},{"message":"cut\u0000here","source":1,"detail":null,"seq":14}]}"#.into()),
        ("numbers", r#"{"session":"numbers","entries":[{"seq":1.5,"line":2.9,"col":1e3},{"seq":-1},
            {"seq":18446744073709551615},{"seq":"5"},{"seq":0}]}"#.into()),
        ("numbers again", r#"{"session":"numbers","entries":[{"seq":0},{"seq":-1},{"seq":5}]}"#.into()),
        ("no session", r#"{"entries":[{"seq":1},{"seq":1}]}"#.into()),
        ("typed page", r#"{"page":1,"session":{},"entries":[{"seq":1}]}"#.into()),
        ("long fields", format!(r#"{{"page":"{wide}","session":"{wide}","entries":[
            {{"seq":1,"message":"{wide}","source":"{exact}"}}]}}"#)),
        ("long project", format!(r#"{{"session":"lp","entries":[{{"seq":1,"project":"{}"}},{{"seq":2,"project":"{}"}}]}}"#, "p".repeat(255), "p".repeat(256))),
        ("line over the cap", oversize),
        ("103 entries", format!(r#"{{"session":"many","entries":[{}]}}"#, many.join(","))),
    ];
    for (label, body) in &bodies {
        replay.post(label, "/api/ui-log", body.as_bytes());
    }
    replay.file("logs/ui.log");
    replay.table("daemon_logs", "id");
    for target in [
        "/api/ui-log?lines=1",
        "/api/ui-log?lines=0",
        "/api/ui-log?lines=1000",
        "/api/ui-log?lines=1001",
        "/api/ui-log?lines=2x",
        "/api/ui-log?lines=2%zz",
        "/api/ui-logx?lines=1",
        "/api/logs?project=alpha",
        "/api/logs?scope=unattributed&lines=3",
        "/api/logs?min_level=warn",
    ] {
        replay.get(target);
    }
    replay.post("exactly 64 KiB", "/api/ui-log", sized(65536).as_bytes());
    let file = format!(
        r#"{{"session":"big","entries":[{}]}}"#,
        vec![format!(r#"{{"message":"{exact}"}}"#); 15].join(",")
    );
    for _ in 0..5 {
        replay.post("bytes for the reply cap", "/api/ui-log", file.as_bytes());
    }
    let tail = replay.get("/api/ui-log?lines=1000");
    let tail: serde_json::Value = serde_json::from_slice(&tail).unwrap();
    let count = tail["lines"].as_array().unwrap().len().to_string();
    replay.note("lines under 256 KiB", count.as_bytes());

    // Expired rows retire their sequence numbers.
    replay.sql(
        "WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v+1 FROM n WHERE v<3000)
         INSERT INTO daemon_logs(ts,level,source,message)
         SELECT '2001-01-01T00:00:00Z',1,'filler','filler' FROM n;
         WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v+1 FROM n WHERE v<2000)
         INSERT INTO daemon_logs(ts,level,source,message)
         SELECT '2001-01-01T00:00:00Z',3,'filler','filler' FROM n;",
    );
    replay.append(b"level=info msg=prune.routine");
    replay.append(b"level=error msg=prune.priority");
    replay.table("ui_log_retired", "session");
    let retry = r#"{"session":"many","entries":[{"seq":99},{"seq":100}]}"#;
    replay.post("retry after expiry", "/api/ui-log", retry.as_bytes());
    replay.get("/api/ui-log");
    replay.get("/api/logs?lines=1");
}

fn rotation(out: &mut String, root: &Path) {
    let mut replay = Replay::new(out, root, "rotation");
    for (limit, name) in [
        ("300", "first"),
        ("300", "second"),
        ("0", "third"),
        ("x", "fourth"),
    ] {
        // SAFETY: the server is stopped, so no thread reads the environment.
        replay.stop();
        unsafe { std::env::set_var("CBM_UI_LOG_ROTATE_BYTES", limit) };
        let body = format!(
            r#"{{"entries":[{{"message":"{name} {}"}}]}}"#,
            "p".repeat(300)
        );
        replay.post(name, "/api/ui-log", body.as_bytes());
        replay.file("logs/ui.log");
        replay.file("logs/ui.log.1");
    }
    replay.get("/api/ui-log?lines=1");
}

fn legacy_import(out: &mut String, root: &Path) {
    let line = |session: &str, seq: u32, message: &str| {
        format!(
            r#"{{"received":"2001-01-01T00:00:00Z","page":"/","session":"{session}","seq":{seq},"level":"warn","source":"old","project":"alpha","message":"{message}"}}"#
        )
    };
    for (name, archive, current) in [
        ("import-none", None, None),
        (
            "import-complete",
            Some(format!("{}\n", line("a", 1, "oldest"))),
            Some(format!(
                "{}\n{}\n",
                line("a", 1, "same key"),
                line("", 1, "no session")
            )),
        ),
        (
            "import-torn",
            None,
            Some(format!(
                "not json\n{}\n{{\"received\":\"x\"}}\n\n{}",
                line("a", 1, "whole"),
                line("a", 2, "torn")
            )),
        ),
        (
            "import-large",
            Some(format!("{}\n", line(&"s".repeat(600), 1, "long session"))),
            Some(
                (1..=80)
                    .map(|seq| {
                        format!("{}\n", line("big", seq, &"b".repeat(4000)))
                    })
                    .collect(),
            ),
        ),
        ("import-empty", Some(String::new()), Some("\n".into())),
    ] {
        let mut replay = Replay::new(out, root, name);
        fs::create_dir(replay.cache.join("logs")).unwrap();
        for (file, text) in
            [("logs/ui.log.1", archive), ("logs/ui.log", current)]
        {
            if let Some(text) = text {
                fs::write(replay.cache.join(file), text).unwrap();
            }
        }
        replay.get("/api/ui-log?lines=2");
        replay.get("/api/logs?lines=2");
        replay.sql("DELETE FROM activity_meta WHERE key='generation'");
        replay.table("activity_meta", "key");
        replay.get("/api/logs");
        replay.get("/api/agent-events?project=x");
        replay.get("/api/ui-log?lines=1");
        let mode = fs::metadata(replay.cache.join("activity.db"))
            .unwrap()
            .permissions()
            .mode();
        replay.note("activity.db mode", format!("{mode:o}").as_bytes());
    }
}

/// A journal from a newer build, and a cache directory that cannot be used.
fn unavailable(out: &mut String, root: &Path) {
    let entry = br#"{"session":"s","entries":[{"seq":1,"message":"m"}]}"#;
    let events = br#"{"project":"demo","events":[]}"#;
    for name in ["newer-journal", "long-cache-path", "blocked-export"] {
        let mut replay = Replay::new(out, root, name);
        match name {
            "newer-journal" => replay.sql("PRAGMA user_version=5"),
            "long-cache-path" => {
                // SAFETY: no server thread reads the environment yet.
                unsafe {
                    std::env::set_var("CBM_CACHE_DIR", "/x".repeat(2500));
                }
            }
            _ => fs::write(replay.cache.join("logs"), "a file").unwrap(),
        }
        replay.append(b"level=error msg=ring \"q\" back\\slash");
        replay.append(b"two\nlines\tand a tab");
        replay.post("entry", "/api/ui-log", entry);
        replay.post("no JSON", "/api/ui-log", b"{");
        replay.post("events", "/api/agent-events", events);
        replay.post("no JSON", "/api/agent-events", b"{");
        for target in [
            "/api/logs?lines=2",
            "/api/logs?lines=1",
            "/api/logs?min_level=error",
            "/api/logs?min_level=debug&lines=1",
            "/api/logs?project=demo",
            "/api/logs?scope=daemon&lines=1",
            "/api/logs?scope=unattributed",
            "/api/logs?q=x",
            "/api/ui-log",
            "/api/agent-events?project=demo",
        ] {
            replay.get(target);
        }
        if name == "long-cache-path" {
            replay.get("/api/config");
            replay.post("{}", "/api/config", b"{}");
        }
    }
}

fn saved_config(out: &mut String, root: &Path) {
    let mut replay = Replay::new(out, root, "saved-config");
    let path = replay.cache.join("config.json");
    let load = || {
        let mut config = UiConfig {
            enabled: true,
            port: -1,
        };
        // SAFETY: the loader fills the config.
        unsafe { cbm_ui_config_load(&mut config) };
        format!("{} {}", config.enabled, config.port)
    };
    let large = format!("{{\"ui_port\":8080}}{}", " ".repeat(4096));
    let widest = format!("{{\"ui_port\":8081}}{}", " ".repeat(4080));
    for text in [
        &b""[..],
        b"{",
        b"[]",
        b"{}",
        br#"{"ui_enabled":true}"#,
        br#"{"ui_enabled":1,"ui_port":"8080"}"#,
        br#"{"ui_enabled":true,"ui_port":8080,"ui_port":9}"#,
        br#"{"ui_port":0}"#,
        br#"{"ui_port":-5}"#,
        br#"{"ui_port":65535}"#,
        br#"{"ui_port":65536}"#,
        br#"{"ui_port":8080.0}"#,
        br#"{"ui_port":4294975376}"#,
        br#"{"ui_port":8080,}"#,
        b"{\"ui_port\":8080}\0",
        b"\xef\xbb\xbf{\"ui_port\":8080}",
        large.as_bytes(),
        widest.as_bytes(),
    ] {
        fs::write(&path, text).unwrap();
        let label = text.escape_ascii().to_string();
        replay.note(&format!("load {}", label.trim_end()), load().as_bytes());
    }
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    replay.note("load a directory", load().as_bytes());
    let save = |enabled, port| {
        // SAFETY: save only reads the config.
        unsafe { cbm_ui_config_save(&UiConfig { enabled, port }) }.to_string()
    };
    replay.note("save over a directory", save(true, 8080).as_bytes());
    fs::remove_dir(&path).unwrap();
    for port in [0, -1, 65536] {
        replay.note(&format!("save port {port}"), save(true, port).as_bytes());
    }
    replay.file("config.json");
    // SAFETY: save refuses a null config.
    let null = unsafe { cbm_ui_config_save(std::ptr::null()) };
    replay.note("save null", null.to_string().as_bytes());
    for (enabled, port) in [(true, 8080), (false, 65535)] {
        replay.note("save", save(enabled, port).as_bytes());
        replay.file("config.json");
        replay.note("load", load().as_bytes());
    }
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    replay.note("config.json mode", format!("{mode:o}").as_bytes());
    let mut names: Vec<String> = fs::read_dir(&replay.cache)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    replay.note("files left", names.join(" ").as_bytes());

    let nested = replay.cache.join("a/b");
    // SAFETY: no server runs in this scenario.
    unsafe { std::env::set_var("CBM_CACHE_DIR", &nested) };
    replay.note("save makes directories", save(true, 8082).as_bytes());
    replay.file("a/b/config.json");
    let mut buffer = [1 as c_char; 16];
    // SAFETY: the buffer has the size given and receives a C string.
    let cut = unsafe {
        cbm_ui_config_path(buffer.as_mut_ptr(), buffer.len() as c_int);
        CStr::from_ptr(buffer.as_ptr()).to_bytes().len()
    };
    replay.note("path cut to its buffer", cut.to_string().as_bytes());
}

fn transcript(root: &Path) -> String {
    let mut out = String::new();
    ui_config(&mut out, root);
    config(&mut out, root);
    logs(&mut out, root);
    undecodable(&mut out, root);
    agents(&mut out, root);
    ui_log(&mut out, root);
    rotation(&mut out, root);
    legacy_import(&mut out, root);
    unavailable(&mut out, root);
    saved_config(&mut out, root);
    out
}

#[test]
fn replies_match_the_recorded_c_handlers() {
    if let Some(root) = std::env::var_os(CHILD) {
        let root = PathBuf::from(root);
        fs::write(root.join("transcript"), transcript(&root)).unwrap();
        return;
    }
    let dir = TestDir::new("ui-replies");
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg(
            concat!(module_path!(), "::replies_match_the_recorded_c_handlers")
                .split_once("::")
                .unwrap()
                .1,
        )
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", dir.path())
        .env("CBM_RUNTIME_DIR", dir.path())
        .env("CBM_WORKERS", "1")
        .env(CHILD, dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let actual = fs::read_to_string(dir.path().join("transcript"))
        .expect("the child wrote its transcript");
    if std::env::var_os("MORI_UI_RECORD").is_some() {
        fs::write(RECORDING, &actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(RECORDING).unwrap();
    let mut label = "";
    for (number, (actual, expected)) in
        actual.lines().zip(expected.lines()).enumerate()
    {
        if !expected.starts_with("    ") {
            label = expected;
        }
        assert_eq!(actual, expected, "line {}, {label}", number + 1);
    }
    assert_eq!(actual.lines().count(), expected.lines().count());
}
