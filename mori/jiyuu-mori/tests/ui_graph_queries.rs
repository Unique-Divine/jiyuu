//! The UI graph query routes (/api/tree, symbol, scent, bridges, blast,
//! flows, flow, trace, impact and repository-map) answer like the C
//! reference over one indexed fixture, through each binary's daemon UI.
#![cfg(feature = "c-backend")]

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::Value;

mod support;

const MORI: &str = env!("CARGO_BIN_EXE_mori");

/// A scratch home with a cache and a short runtime directory.
struct Scratch(PathBuf);

impl Scratch {
    fn new(side: &str) -> Self {
        let dir = std::env::temp_dir()
            .join(format!("mori-uq{}-{side}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["cache", "rt", "home"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
            fs::set_permissions(
                dir.join(sub),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        Scratch(dir)
    }

    fn run(&self, bin: &Path, args: &[&str]) -> Output {
        Command::new(bin)
            .current_dir("/")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.0.join("home"))
            .env("TMPDIR", &self.0)
            .env("CBM_CACHE_DIR", self.0.join("cache"))
            .env("CBM_RUNTIME_DIR", self.0.join("rt"))
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A daemon serving the UI on a free port; stopped on drop.
struct Daemon<'a> {
    bin: &'a Path,
    scratch: &'a Scratch,
    port: u16,
}

impl<'a> Daemon<'a> {
    fn start(bin: &'a Path, scratch: &'a Scratch) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let daemon = Daemon { bin, scratch, port };
        let started =
            scratch.run(bin, &["daemon", "start", &format!("--port={port}")]);
        assert!(started.status.success(), "{started:?}");
        let deadline = Instant::now() + Duration::from_secs(20);
        while TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            assert!(Instant::now() < deadline, "the UI did not start on {port}");
            sleep(Duration::from_millis(20));
        }
        daemon
    }

    /// The status and body of one GET.
    fn get(&self, target: &str) -> (u16, String) {
        let mut stream =
            TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        write!(
            stream,
            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            self.port
        )
        .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        let response = String::from_utf8(response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, body.to_owned())
    }
}

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        let stopped = self.scratch.run(self.bin, &["daemon", "stop"]);
        assert!(
            stopped.status.success() || std::thread::panicking(),
            "{stopped:?}"
        );
    }
}

const FILES: &[(&str, &str)] = &[
    (
        "app/main.py",
        "from app.handlers import handle_request\n\n\ndef main():\n    return handle_request(1)\n",
    ),
    (
        "app/handlers.py",
        "from core.service import process\nfrom util.log import log\n\n\n\
         def handle_request(value):\n    log(value)\n    if value > 0:\n        return process(value)\n    return None\n\n\n\
         def _private():\n    return handle_request(0)\n",
    ),
    (
        "core/service.py",
        "from core.store import save\nfrom util.log import log\n\n\n\
         def helper(x):\n    return x + 1\n\n\n\
         def process(value):\n    log(value)\n    return save(helper(value))\n",
    ),
    (
        "core/store.py",
        "def save(item):\n    return [item]\n\n\ndef load_all():\n    return save(None)\n",
    ),
    ("util/log.py", "def log(message):\n    print(message)\n"),
    (
        "tests/test_service.py",
        "from core.service import process\n\n\ndef test_process():\n    assert process(1)\n",
    ),
    (
        "go/calc.go",
        "package calc\n\nfunc Add(a, b int) int {\n\treturn a + b\n}\n\n\
         func Twice(a int) int {\n\treturn Add(a, a)\n}\n",
    ),
    ("go/go.mod", "module example.com/calc\n\ngo 1.22\n"),
];

fn ids_by_name(map: &Value) -> impl Fn(&str) -> (i64, String) + '_ {
    move |name| {
        let node = map["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["name"] == name && node["label"] != "File")
            .unwrap_or_else(|| panic!("no node {name} in {map}"));
        (
            node["id"].as_i64().unwrap(),
            node["qualified_name"].as_str().unwrap().to_owned(),
        )
    }
}

/// Run with both binaries built with `MORI_WITH_UI=1`: a daemon without
/// embedded assets serves no UI. Point MORI_C_REFERENCE_BIN at a C build
/// made with `scripts/build.sh --with-ui`.
#[test]
#[ignore = "requires embedded UI builds with MORI_WITH_UI=1"]
fn graph_query_routes_match_c() {
    let c_bin = support::c_reference_bin()
        .expect("set MORI_C_REFERENCE_BIN or run just check-linked");
    let indexer = Scratch::new("index");
    let repo = indexer.0.join("repo");
    for (path, text) in FILES {
        let path = repo.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let index = indexer.run(
        &c_bin,
        &[
            "cli",
            "--quiet",
            "index_repository",
            "--repo_path",
            repo.to_str().unwrap(),
        ],
    );
    assert!(index.status.success(), "{index:?}");
    let index: Value = serde_json::from_slice(&index.stdout).unwrap();
    let project = index["project"].as_str().unwrap().to_owned();
    let stopped = indexer.run(&c_bin, &["daemon", "stop"]);
    assert!(stopped.status.success(), "{stopped:?}");
    let db = format!("{project}.db");

    let sides =
        [("c", c_bin.as_path()), ("rs", Path::new(MORI))].map(|(side, bin)| {
            let scratch = Scratch::new(side);
            fs::copy(
                indexer.0.join("cache").join(&db),
                scratch.0.join("cache").join(&db),
            )
            .unwrap();
            (scratch, bin)
        });
    let c = Daemon::start(sides[0].1, &sides[0].0);
    let rust = Daemon::start(sides[1].1, &sides[1].0);

    let map_target = format!("/api/repository-map?project={project}");
    let (status, map) = c.get(&map_target);
    assert_eq!(status, 200, "{map}");
    let map: Value = serde_json::from_str(&map).unwrap();
    let node = ids_by_name(&map);
    let (main_id, main_qn) = node("main");
    let (save_id, save_qn) = node("save");
    let (process_id, process_qn) = node("process");
    let (_, log_qn) = node("log");
    let (_, add_qn) = node("Add");

    let p = &project;
    let mut targets = vec![
        // The repository map, and the project errors every route shares.
        map_target.clone(),
        "/api/tree".into(),
        "/api/tree?project=".into(),
        "/api/tree?project=no-such-project".into(),
        "/api/tree?project=..%2Fescape".into(),
        "/api/blast?project&files=x".into(),
        // The Modules tree, its folders and partly decoded paths.
        format!("/api/tree?project={p}"),
        format!("/api/tree?project={p}&path=app"),
        format!("/api/tree?project={p}&path=app/"),
        format!("/api/tree?project={p}&path=."),
        format!("/api/tree?project={p}&path=core%zz"),
        format!("/api/tree?project={p}&path=nope"),
        format!("/api/tree-alias?project={p}&path=go"),
        // The symbol bundle by id and by name, with paging.
        format!("/api/symbol?project={p}&id={process_id}"),
        format!("/api/symbol?project={p}&qn={log_qn}"),
        format!("/api/symbol?project={p}&id={log_qn}&qn={save_qn}"),
        format!("/api/symbol?project={p}&qn={log_qn}&limit=1&offset=1"),
        format!("/api/symbol?project={p}&qn={log_qn}&limit=1&offset=-4"),
        format!("/api/symbol?project={p}&qn={log_qn}&limit=900"),
        format!("/api/symbol?project={p}&id=999999999"),
        format!("/api/symbol?project={p}&qn=a%zz"),
        format!("/api/symbol?project={p}"),
        // Scent, bridges and blast.
        format!("/api/scent?project={p}&q=pro"),
        format!("/api/scent?project={p}&q=_P"),
        format!("/api/scent?project={p}&q=%25"),
        format!("/api/scent?project={p}&q=x"),
        format!("/api/bridges?project={p}"),
        format!(
            "/api/blast?project={p}&files=app/main.py,core/service.py,,nope.py,core/store.py"
        ),
        format!("/api/blast?project={p}&files="),
        // Flows, one flow with guards, and missing flows.
        format!("/api/flows?project={p}"),
        format!("/api/flow?project={p}&id=0"),
        format!("/api/flow?project={p}&id=0&guards=1"),
        format!("/api/flow?project={p}&id=1&guards=1%zz"),
        format!("/api/flow?project={p}&id=x"),
        format!("/api/flow?project={p}&id=999"),
        format!("/api/flow?project={p}"),
        // Traces by name and id, data mode, guards and unknown endpoints.
        format!("/api/trace?project={p}&from={main_qn}&to={save_qn}"),
        format!(
            "/api/trace?project={p}&from=%23{main_id}&to=%23{save_id}&guards=1"
        ),
        format!("/api/trace?project={p}&from={main_qn}&to={save_qn}&mode=data"),
        format!("/api/trace?project={p}&from={save_qn}&to={main_qn}"),
        format!("/api/trace?project={p}&from={main_qn}&to={main_qn}"),
        format!("/api/trace?project={p}&from=nope&to={save_qn}"),
        format!("/api/trace?project={p}&from={main_qn}&to=%23-4"),
        format!("/api/trace?project={p}&from={main_qn}"),
        // Impact by name and id, and unknown symbols.
        format!("/api/impact?project={p}&node={save_qn}"),
        format!("/api/impact?project={p}&node=%23{process_id}"),
        format!("/api/impact?project={p}&node={log_qn}"),
        format!("/api/impact?project={p}&node={add_qn}"),
        format!("/api/impact?project={p}&node=nope"),
        format!("/api/impact?project={p}"),
    ];
    // The flows cache answers a second read the same way.
    targets.push(format!("/api/flows?project={p}"));
    targets.push(format!(
        "/api/trace?project={p}&from={process_qn}&to={save_qn}&guards=1"
    ));

    let mut mismatches = Vec::new();
    for target in &targets {
        let (expected, actual) = (c.get(target), rust.get(target));
        if expected != actual {
            mismatches.push(format!(
                "{target}\n  C:    {expected:?}\n  mori: {actual:?}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
