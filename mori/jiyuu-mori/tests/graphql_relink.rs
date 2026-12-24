//! CI selection probe for the graphql_relink integration target.
//! Exercises explicit GraphQL relinks through the linked Mori executable.
#![cfg(feature = "c-backend")]

use std::cell::Cell;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

// Direct evaluator tests use the platform regex wrapper from the linked archive.
use jiyuu_mori as _;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};

#[cfg(debug_assertions)]
#[path = "../../src/cypher/cypher_ffi.rs"]
mod cypher_ffi;
#[path = "../../src/cypher/cypher_linear/mod.rs"]
mod cypher_linear;
mod support;

use cypher_linear::scalar_tests::GraphFixture;

const MCP_INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"query-test","version":"1"}}}"#;
const MCP_READY: &str =
    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
const CLIENT: &str = "client";
const MORI: &str = env!("CARGO_BIN_EXE_mori");

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = PathBuf::from(format!(
            "/tmp/mori-gql-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut builder = DirBuilder::new();
        builder.mode(0o700).create(&dir).expect("create fixture");
        let fixture = Self(dir);
        for subdir in ["cache", "rt"] {
            builder
                .create(fixture.0.join(subdir))
                .expect("create runtime directory");
        }
        fixture
    }

    fn index(&self, project: &str) -> Connection {
        let repo = self.0.join(project);
        fs::create_dir(&repo).expect("create project directory");
        fs::write(
            repo.join("placeholder.py"),
            "def placeholder():\n    pass\n",
        )
        .expect("write placeholder source");
        let response = self.cli(json!({"repo_path": repo, "name": project}));
        assert_eq!(response["status"], "indexed", "{response}");
        assert_eq!(response["project"], project, "{response}");
        self.db(project)
    }

    fn command(&self, bin: &Path) -> Command {
        let mut command = Command::new(bin);
        command
            .current_dir("/")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", std::env::var_os("HOME").unwrap_or_default())
            .env("CBM_CACHE_DIR", self.0.join("cache"))
            .env("CBM_RUNTIME_DIR", self.0.join("rt"));
        command
    }

    fn cli(&self, args: Value) -> Value {
        let output = self
            .command(Path::new(MORI))
            .args(["cli", "--quiet", "index_repository", &args.to_string()])
            .output()
            .expect("run Mori");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{args}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_str(&stdout)
            .unwrap_or_else(|error| panic!("{args}: {error}: {stdout}"))
    }

    fn relink(&self, project: &str, targets: &[&str], resolved: usize) {
        let response = self.cli(json!({
            "repo_path": self.0.join(project),
            "name": project,
            "mode": "cross-repo-intelligence",
            "target_projects": targets,
        }));
        assert_eq!(response["status"], "success", "{response}");
        assert_eq!(response["cross_graphql_calls"], resolved, "{response}");
    }

    fn db(&self, project: &str) -> Connection {
        let db = Connection::open_with_flags(
            self.0.join("cache").join(format!("{project}.db")),
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .expect("open indexed database");
        db.execute_batch("PRAGMA foreign_keys = ON;")
            .expect("enable foreign keys");
        db
    }

    // Reuse a daemon only while the fixture database and backend stay unchanged.
    fn query_on_daemon(
        &self,
        bin: &Path,
        project: &str,
        cypher: &str,
    ) -> Output {
        let args =
            json!({"project": project, "query": cypher, "format": "json"});
        self.command(bin)
            .args(["cli", "--quiet", "query_graph", &args.to_string()])
            .output()
            .expect("query the graph")
    }

    fn query_output(&self, bin: &Path, project: &str, cypher: &str) -> Output {
        let output = self.query_on_daemon(bin, project, cypher);
        self.stop_query_daemon(bin);
        output
    }

    fn query_reference_output(&self, project: &str, cypher: &str) -> Output {
        let bin = Self::reference_binary();
        self.start_query_daemon(&bin, Some("c"));
        self.query_output(&bin, project, cypher)
    }

    fn query_reference(&self, project: &str, cypher: &str) -> Value {
        let output = self.query_reference_output(project, cypher);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).expect("parse query response")
    }

    fn start_query_daemon(&self, bin: &Path, backend: Option<&str>) {
        if backend == Some("c") {
            // Indexing can leave a linked daemon running with its default.
            self.stop_query_daemon(Path::new(MORI));
        }
        let mut command = self.command(bin);
        if let Some(backend) = backend {
            command.env("MORI_IMPL_QUERY", backend);
        }
        let output = command
            .env("CBM_LOG_LEVEL", "debug")
            .args(["daemon", "start"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    fn stop_query_daemon(&self, bin: &Path) {
        let stop = self
            .command(bin)
            .args(["daemon", "stop"])
            .output()
            .expect("stop fixture daemon");
        assert!(stop.status.success(), "{stop:?}");
        if stop.stdout.starts_with(b"daemon: not running") {
            return;
        }
        // The stop reply can arrive before the daemon releases its socket.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = self
                .command(bin)
                .args(["daemon", "status"])
                .output()
                .expect("check fixture daemon");
            if status.stdout.starts_with(b"daemon: not running\n") {
                break;
            }
            assert!(Instant::now() < deadline, "{status:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn rust_query_count(&self) -> usize {
        fs::read_to_string(self.0.join("cache/logs/cbm-daemon.log"))
            .unwrap()
            .lines()
            .filter(|line| {
                line.contains("query_graph.evaluator")
                    && line.contains("backend=rust")
            })
            .count()
    }

    fn mcp_query_text(&self, bin: &Path, args: Value) -> String {
        let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"query_graph","arguments":args
        }});
        let requests = self.0.join("mcp-query-requests");
        fs::write(&requests, format!("{}\n{}\n{call}\n", MCP_INIT, MCP_READY,))
            .unwrap();
        let output = self
            .command(bin)
            .stdin(Stdio::from(fs::File::open(requests).unwrap()))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let response = stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|response| response["id"] == 2)
            .unwrap();
        assert_ne!(response["result"]["isError"], true, "{response}");
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn compare_query_pages(&self, cases: &[(&str, usize, bool)]) -> Vec<Value> {
        let run = |bin: &Path, backend: &str| {
            self.start_query_daemon(bin, Some(backend));
            let mut pages = Vec::new();
            for &(query, offset, supported) in cases {
                let before = self.rust_query_count();
                let args = json!({
                    "project": CLIENT, "query": query, "format": "json",
                    "max_rows": 1, "offset": offset,
                });
                let output = self
                    .command(bin)
                    .args(["cli", "--quiet", "query_graph", &args.to_string()])
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{query}: {output:?}");
                assert_eq!(
                    self.rust_query_count() - before,
                    usize::from(backend == "rust" && supported),
                    "{query}",
                );
                pages.push(output.stdout);
            }
            self.stop_query_daemon(bin);
            pages
        };
        let reference = run(&Self::query_mode_comparison_binary(), "c");
        let candidate = run(Path::new(MORI), "rust");
        cases
            .iter()
            .zip(reference.iter().zip(&candidate))
            .map(|((query, offset, _), (c, rust))| {
                assert_eq!(c, rust, "{query}, offset {offset}");
                serde_json::from_slice(rust).expect("parse matched query page")
            })
            .collect()
    }

    fn reference_binary() -> PathBuf {
        support::c_reference_bin()
            .expect("set MORI_C_REFERENCE_BIN or run just check-linked")
    }

    fn query_mode_comparison_binary() -> PathBuf {
        // The mode comparisons explicitly select the C evaluator on either binary.
        support::c_reference_bin().unwrap_or_else(|| PathBuf::from(MORI))
    }

    fn cross_links(&self, project: &str) -> Vec<Value> {
        let db = self.db(project);
        let mut rows = db
            .prepare("SELECT properties FROM edges WHERE type = 'CROSS_GRAPHQL_CALLS'")
            .expect("select cross-repo links");
        rows.query_map([], |row| row.get::<_, String>(0))
            .expect("read cross-repo properties")
            .map(|row| {
                serde_json::from_str(&row.expect("read property"))
                    .expect("parse property")
            })
            .collect()
    }
}

impl GraphFixture {
    // The CLI and frozen binary read a file. Give them the same seeded graph.
    fn snapshot(&self) -> Fixture {
        let fixture = Fixture::new();
        let path = fixture.0.join("cache/client.db");
        self.dump(&path);
        fixture
    }

    fn compare_reference(&self, cypher: &str, reference: &Value) {
        let answer = self.compare(cypher);
        assert_eq!(reference["columns"], json!(answer.columns), "{cypher}");
        assert_eq!(reference["rows"], json!(utf8_rows(&answer)), "{cypher}");
        assert_eq!(reference["total"], answer.rows.len(), "{cypher}");
        assert!(!answer.truncated, "{cypher}");
        assert_eq!(reference["total_relation"], "eq");
    }

    // Each client owns its session daemon. Read one response at a time so a
    // fallback on one query cannot hide a dispatch error on the next.
    fn mcp_pages(
        &self,
        cases: &[(&str, usize, bool)],
        environment: &[(&str, &str)],
    ) -> Vec<Value> {
        use std::io::{BufRead, BufReader, Write};
        let run = |bin: &Path, backend: &str| {
            let fixture = self.snapshot();
            let mut child = fixture
                .command(bin)
                .envs(environment.iter().copied())
                .env("MORI_IMPL_QUERY", backend)
                .env("CBM_LOG_LEVEL", "debug")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut input = child.stdin.take().unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            let mut response = |id: usize| {
                let line = lines.next().expect("MCP response").unwrap();
                let reply: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(reply["id"], id, "{line}");
                assert!(reply["error"].is_null(), "{line}");
                reply
            };
            writeln!(input, "{MCP_INIT}").unwrap();
            response(1);
            writeln!(input, "{MCP_READY}").unwrap();
            let mut pages = Vec::new();
            for (i, &(query, offset, supported)) in cases.iter().enumerate() {
                let before = fixture.rust_query_count();
                let args = json!({"project":CLIENT,"query":query,"format":"json","max_rows":1,"offset":offset});
                let call = json!({"jsonrpc":"2.0","id":i+2,"method":"tools/call","params":{"name":"query_graph","arguments":args}});
                writeln!(input, "{call}").unwrap();
                let reply = response(i + 2);
                assert_ne!(reply["result"]["isError"], true, "{query}: {reply}");
                assert_eq!(
                    fixture.rust_query_count() - before,
                    usize::from(backend == "rust" && supported),
                    "{query}"
                );
                pages.push(
                    reply["result"]["content"][0]["text"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                );
            }
            drop(input);
            assert!(child.wait().unwrap().success());
            pages
        };
        let reference = run(&Fixture::reference_binary(), "c");
        let candidate = run(Path::new(MORI), "rust");
        cases
            .iter()
            .zip(reference.iter().zip(&candidate))
            .map(|((query, offset, _), (c, rust))| {
                assert_eq!(c, rust, "{query}, offset {offset}");
                serde_json::from_str(rust).expect("parse matched query page")
            })
            .collect()
    }

    fn compare_pages(&self, cases: &[(&str, usize, bool)]) -> Vec<Value> {
        let pages = self.mcp_pages(cases, &[]);
        for (&(query, offset, supported), page) in cases.iter().zip(&pages) {
            if supported {
                assert_page(&self.compare(query), query, offset, page);
            }
        }
        pages
    }

    fn compare_pages_with_budget(
        &self,
        cases: &[(&str, usize, bool)],
        environment: &[(&str, &str)],
        configure: impl Fn(&mut cypher_linear::ExecutionBudget<'_>),
    ) -> Vec<Value> {
        let pages = self.mcp_pages(cases, environment);
        for (&(source, offset, supported), page) in cases.iter().zip(&pages) {
            if !supported {
                continue;
            }
            let mut budget =
                cypher_linear::ExecutionBudget::new(&Instant::now, &|| false);
            configure(&mut budget);
            let result = cypher_linear::classify(source)
                .unwrap()
                .execute_with_budget(self.db(), CLIENT, &mut budget)
                .unwrap();
            assert_page(&result, source, offset, page);
        }
        pages
    }
}

fn assert_page(
    result: &cypher_linear::ResultRows,
    query: &str,
    offset: usize,
    page: &Value,
) {
    assert_eq!(page["columns"], json!(result.columns), "{query}");
    assert_eq!(page["total"], result.rows.len(), "{query}");
    assert_eq!(
        page["has_more"],
        result.truncated || offset + 1 < result.rows.len(),
        "{query}"
    );
    assert_eq!(page["warning"], json!(result.warning()), "{query}");
    let rows = page["rows"].as_array().unwrap();
    let Some(row) = result.rows.get(offset) else {
        assert!(rows.is_empty(), "{query}, offset {offset}");
        return;
    };
    assert_eq!(rows.len(), 1, "{query}, offset {offset}");
    let cells = rows[0].as_array().unwrap();
    assert_eq!(cells.len(), row.len(), "{query}");
    for (cell, bytes) in cells.iter().zip(row) {
        match std::str::from_utf8(bytes) {
            Ok(text) => assert_eq!(cell, text, "{query}"),
            Err(_) => {
                use std::fmt::Write;
                let mut encoded = String::from("@bytes:");
                for byte in bytes {
                    write!(encoded, "{byte:02x}").unwrap();
                }
                assert_eq!(cell, encoded.as_str(), "{query}");
            }
        }
    }
}

fn utf8_rows(result: &cypher_linear::ResultRows) -> Vec<Vec<&str>> {
    result
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| {
                    std::str::from_utf8(cell).expect("UTF-8 fixture cell")
                })
                .collect()
        })
        .collect()
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn node(
    db: &Connection,
    project: &str,
    label: &str,
    name: &str,
    qn: &str,
    file: &str,
) -> i64 {
    db.execute(
        "INSERT INTO nodes(project, label, name, qualified_name, file_path) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![project, label, name, qn, file],
    )
    .expect("seed node");
    db.last_insert_rowid()
}

fn fail_node_read(db: &Connection, id: i64) {
    // Shadow the table on this connection only. SQLite raises an execution
    // error if a scan actually reads the selected row's properties.
    db.execute_batch(&format!(
        "CREATE TEMP VIEW nodes AS
         SELECT id, project, label, name, qualified_name, file_path, start_line, end_line,
                CASE WHEN id = {id} THEN abs(-9223372036854775808) ELSE properties END AS properties
         FROM main.nodes;"
    ))
    .expect("inject a SQLite read failure");
}

fn edge(
    db: &Connection,
    project: &str,
    source: i64,
    target: i64,
    kind: &str,
    props: Value,
) {
    db.execute(
        "INSERT INTO edges(project, source_id, target_id, type, properties) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![project, source, target, kind, props.to_string()],
    )
    .expect("seed edge");
}

fn seed_client(db: &Connection, route_qn: &str) {
    let route = node(db, CLIENT, "Route", route_qn, route_qn, "client.ts");
    // Both methods have the same display name and file. Their qualified names
    // must still produce distinct entries in the provider's reverse link.
    for qn in ["client.A.load", "client.B.load"] {
        let method = node(db, CLIENT, "Method", "load", qn, "client.ts");
        edge(
            db,
            CLIENT,
            method,
            route,
            "GRAPHQL_CALLS",
            json!({"operation": "Fetch"}),
        );
    }
}

fn seed_provider(
    db: &Connection,
    project: &str,
    route_qn: &str,
    ambiguous: bool,
) {
    let route =
        node(db, project, "Route", route_qn, route_qn, "schema.graphqls");
    db.execute(
        "UPDATE nodes SET properties = ?1 WHERE id = ?2",
        params![
            json!({"source": "graphql_schema", "ambiguous": ambiguous})
                .to_string(),
            route
        ],
    )
    .expect("set Route properties");
    let field = node(
        db,
        project,
        "Field",
        "field",
        &format!("{project}.Query.field"),
        "schema.graphqls",
    );
    let resolver = node(
        db,
        project,
        "Method",
        "Resolve",
        &format!("{project}.Query.Resolve"),
        "resolver.go",
    );
    edge(
        db,
        project,
        field,
        route,
        "HANDLES",
        json!({"via": "graphql_schema_field"}),
    );
    edge(
        db,
        project,
        resolver,
        route,
        "HANDLES",
        json!({"via": "gqlgen_resolver"}),
    );
    if !ambiguous {
        let prefix = &route_qn[..511];
        let decoy_route =
            node(db, project, "Route", prefix, prefix, "schema.graphqls");
        let decoy = node(
            db,
            project,
            "Method",
            "Decoy",
            &format!("{project}.Query.Decoy"),
            "decoy.go",
        );
        edge(
            db,
            project,
            decoy,
            decoy_route,
            "HANDLES",
            json!({"via": "gqlgen_resolver"}),
        );
    }
}

fn assert_resolved(
    fixture: &Fixture,
    provider: &str,
    expected_callers: &[&str],
) {
    let forward = fixture.cross_links(CLIENT);
    assert_eq!(forward.len(), expected_callers.len(), "{forward:?}");
    for row in forward {
        assert_eq!(row["target_project"], provider, "{row}");
        assert_eq!(row["target_function"], "Resolve", "{row}");
        assert_eq!(row["target_file"], "resolver.go", "{row}");
        assert_eq!(row["ambiguous"], false, "{row}");
    }
    let reverse = fixture.cross_links(provider);
    let [row] = reverse.as_slice() else {
        panic!("expected one reverse link, got {reverse:?}");
    };
    let callers = row["callers"].as_object().expect("reverse callers");
    assert_eq!(callers.len(), expected_callers.len(), "{callers:?}");
    for caller in expected_callers {
        assert!(callers.contains_key(*caller), "{callers:?}");
    }
}

#[test]
fn graphql_relinks_keep_exact_resolver_and_reconcile_callers() {
    let route_qn = format!("__graphql__Query.{}", "f".repeat(505));
    // Target projects are sorted internally. Change the project names as well
    // as the argument order to exercise both matching orders.
    for (ambiguous, provider) in
        [("a-ambiguous", "z-provider"), ("z-ambiguous", "a-provider")]
    {
        let fixture = Fixture::new();
        seed_client(&fixture.index(CLIENT), &route_qn);
        seed_provider(&fixture.index(ambiguous), ambiguous, &route_qn, true);
        seed_provider(&fixture.index(provider), provider, &route_qn, false);

        let both_callers = ["client:client.A.load", "client:client.B.load"];
        fixture.relink(CLIENT, &[ambiguous], 0);
        let unresolved = fixture.cross_links(CLIENT);
        assert_eq!(unresolved.len(), both_callers.len());
        for row in unresolved {
            assert_eq!(row["target_project"], ambiguous, "{row}");
            assert_eq!(row["target_function"], "", "{row}");
            assert_eq!(row["target_file"], "", "{row}");
            assert_eq!(row["ambiguous"], true, "{row}");
        }
        assert!(fixture.cross_links(ambiguous).is_empty());
        for targets in [[ambiguous, provider], [provider, ambiguous]] {
            fixture.relink(CLIENT, &targets, 2);
            assert_resolved(&fixture, provider, &both_callers);
            assert!(fixture.cross_links(ambiguous).is_empty());
        }
        fixture.relink(provider, &[CLIENT], 2);
        fixture.relink(ambiguous, &[CLIENT], 0);
        assert_resolved(&fixture, provider, &both_callers);
        assert!(fixture.cross_links(ambiguous).is_empty());

        fixture
            .db(CLIENT)
            .execute(
                "DELETE FROM nodes WHERE qualified_name = 'client.A.load'",
                [],
            )
            .expect("remove first caller");
        fixture.relink(CLIENT, &[provider], 1);
        assert_resolved(&fixture, provider, &both_callers[1..]);

        fixture
            .db(provider)
            .execute("DELETE FROM nodes WHERE qualified_name = ?1", [&route_qn])
            .expect("remove exact Route while retaining its prefix decoy");
        fixture.relink(provider, &[CLIENT], 0);
        assert!(fixture.cross_links(CLIENT).is_empty());
        assert!(fixture.cross_links(provider).is_empty());
        let calls: i64 = fixture
            .db(CLIENT)
            .query_row(
                "SELECT count(*) FROM edges WHERE type = 'GRAPHQL_CALLS'",
                [],
                |row| row.get(0),
            )
            .expect("count local GraphQL calls");
        assert_eq!(calls, 1, "relink must preserve the remaining source call");
    }
}

#[test]
fn linear_query_reference_keeps_order_and_duplicate_projections() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let first = node(db, CLIENT, "Caller", "other", "caller.other", "z.py");
    let second = node(db, CLIENT, "Caller", "kept", "caller.kept", "a.py");
    let last = node(db, CLIENT, "Caller", "kept", "caller.last", "b.py");
    let target = node(
        db,
        CLIENT,
        "Service",
        "served",
        "service.served",
        "service.py",
    );
    let peer =
        node(db, CLIENT, "Service", "served", "service.other", "other.py");
    // Insert the higher-id target first so sorting by node ID changes the answer.
    for (source, destination, tag) in [
        (first, target, "first"),
        (second, peer, "peer"),
        (second, target, "target"),
        (last, target, "last"),
    ] {
        edge(
            db,
            CLIENT,
            source,
            destination,
            "CALLS",
            json!({"tag": tag}),
        );
    }
    for (source, destination) in [(peer, last), (target, last), (target, first)]
    {
        edge(db, CLIENT, source, destination, "HANDLES", json!({}));
    }
    let fixture = graph.snapshot();

    let reference = Fixture::reference_binary();
    fixture.start_query_daemon(&reference, Some("c"));
    for (query, columns, rows) in [
        (
            "MATCH (a:Caller)-[r:CALLS]->(b:Service) WHERE a.name = 'kept' AND b.name = 'served' RETURN a, b.name, r.missing LIMIT 3",
            json!(["a", "b.name", "r.missing"]),
            json!([
                ["kept", "served", ""],
                ["kept", "served", ""],
                ["kept", "served", ""]
            ]),
        ),
        (
            "MATCH (a:Caller)-[r:CALLS]->(b:Service {qualified_name: 'service.served'}) RETURN a.qualified_name, r.tag LIMIT 2",
            json!(["a.qualified_name", "r.tag"]),
            json!([["caller.other", "first"], ["caller.kept", "target"]]),
        ),
        (
            "MATCH (a:Caller)-[r:CALLS]->(b:Service) RETURN a.qualified_name, r.tag LIMIT 4",
            json!(["a.qualified_name", "r.tag"]),
            json!([
                ["caller.other", "first"],
                ["caller.kept", "peer"],
                ["caller.kept", "target"],
                ["caller.last", "last"]
            ]),
        ),
        (
            "MATCH (a:Caller)-[:CALLS]->(b:Service)-[:HANDLES]->(c:Caller) WHERE a.qualified_name = 'caller.kept' RETURN b.qualified_name, c.qualified_name LIMIT 3",
            json!(["b.qualified_name", "c.qualified_name"]),
            json!([
                ["service.other", "caller.last"],
                ["service.served", "caller.last"],
                ["service.served", "caller.other"]
            ]),
        ),
        (
            "MATCH (a:Caller)-[:CALLS]->(b:Service) RETURN b.name LIMIT 0",
            json!(["b.name"]),
            json!([]),
        ),
        (
            "MATCH (a:Caller)<-[:CALLS]-(b:Service) RETURN b.name",
            json!(["b.name"]),
            json!([]),
        ),
    ] {
        let output = fixture.query_on_daemon(&reference, CLIENT, query);
        assert!(output.status.success(), "{output:?}");
        let result = serde_json::from_slice(&output.stdout)
            .expect("parse query response");
        graph.compare_reference(query, &result);
        assert_eq!(result["columns"], columns, "{query}");
        assert_eq!(result["rows"], rows, "{query}");
        assert_eq!(result["total"], rows.as_array().unwrap().len(), "{query}");
    }
    fixture.stop_query_daemon(&reference);
}

#[test]
fn documented_trades_query_returns_resolver_and_named_client_callers() {
    const PROVIDER: &str = "provider";
    const FIELD_PATH: &str = "Query.perp.trades";
    const ROUTE: &str = "__graphql__Query.perp.trades";
    // Keep this query in sync with "Who uses a resolver" in Mori's README.
    const QUERY: &str = r#"MATCH (h)-[:HANDLES]->(rt:Route)<-[x:CROSS_GRAPHQL_CALLS]-()
WHERE h.name = "Trades" AND rt.qualified_name = "__graphql__Query.perp.trades"
RETURN rt.name, h.name, h.file_path, x.callers LIMIT 100"#;

    let fixture = Fixture::new();
    seed_client(&fixture.index(CLIENT), ROUTE);
    let provider = fixture.index(PROVIDER);
    let route = node(
        &provider,
        PROVIDER,
        "Route",
        FIELD_PATH,
        ROUTE,
        "schema.graphqls",
    );
    let resolver = node(
        &provider,
        PROVIDER,
        "Method",
        "Trades",
        "provider.resolver.perpResolver.Trades",
        "resolver.go",
    );
    edge(
        &provider,
        PROVIDER,
        resolver,
        route,
        "HANDLES",
        json!({"via": "gqlgen_resolver"}),
    );
    drop(provider);
    fixture.relink(CLIENT, &[PROVIDER], 2);

    let bin = Path::new(MORI);
    let mcp_page = |query: &str| {
        let before = fixture.rust_query_count();
        let text = fixture.mcp_query_text(
            bin,
            json!({"project": PROVIDER, "query": query, "format": "json"}),
        );
        assert_eq!(fixture.rust_query_count() - before, 1, "{query}");
        serde_json::from_str::<Value>(&text).expect("parse MCP query result")
    };
    fixture.start_query_daemon(bin, None);
    let result = mcp_page(QUERY);
    fixture.stop_query_daemon(bin);
    if support::c_reference_bin().is_some() {
        assert_eq!(result, fixture.query_reference(PROVIDER, QUERY));
    }

    assert_eq!(
        result["columns"],
        json!(["rt.name", "h.name", "h.file_path", "x.callers"])
    );
    assert_eq!(result["total"], 1, "{result}");
    let [row] = result["rows"].as_array().expect("query rows").as_slice() else {
        panic!("expected one resolver row: {result}");
    };
    assert_eq!(row[0], FIELD_PATH);
    assert_eq!(row[1], "Trades");
    assert_eq!(row[2], "resolver.go");
    let callers: Value =
        serde_json::from_str(row[3].as_str().expect("caller record cell"))
            .expect("parse caller records");
    assert_eq!(
        callers,
        json!({
            "client:client.A.load": {"project": CLIENT, "qualified_name": "client.A.load", "function": "load", "file": "client.ts"},
            "client:client.B.load": {"project": CLIENT, "qualified_name": "client.B.load", "function": "load", "file": "client.ts"},
        })
    );

    // Add callers to the same provider edge to cross the native cell cap.
    // Keep that clipped value in parity until the public contract changes.
    let db = fixture.db(PROVIDER);
    let mut expanded = callers;
    for n in 0..12 {
        let qualified = format!("client.Extra{n}.load");
        expanded[format!("client:{qualified}")] = json!({"project": CLIENT, "qualified_name": qualified, "function": "load", "file": "long/client/path.ts"});
    }
    assert_eq!(
        db.execute(
            "UPDATE edges SET properties = ? WHERE type = 'CROSS_GRAPHQL_CALLS'",
            [json!({"callers": expanded}).to_string()],
        )
        .unwrap(),
        1,
    );
    drop(db);
    fixture.start_query_daemon(bin, None);
    let clipped = mcp_page(QUERY);
    let caller_cell = clipped["rows"][0][3].as_str().unwrap();
    assert_eq!(caller_cell.len(), 511);
    assert!(serde_json::from_str::<Value>(caller_cell).is_err());

    let union_query = format!("{QUERY} UNION ALL {QUERY}");
    let union = mcp_page(&union_query);
    assert_eq!(union["columns"], clipped["columns"]);
    assert_eq!(union["total"], 2);
    assert_eq!(
        union["rows"],
        json!([clipped["rows"][0], clipped["rows"][0]])
    );
    fixture.stop_query_daemon(bin);
    if support::c_reference_bin().is_some() {
        let reference = Fixture::reference_binary();
        fixture.start_query_daemon(&reference, Some("c"));
        for (query, expected) in [(QUERY, clipped), (&union_query, union)] {
            let output = fixture.query_on_daemon(&reference, PROVIDER, query);
            assert!(output.status.success(), "{output:?}");
            let result: Value = serde_json::from_slice(&output.stdout)
                .expect("parse query response");
            assert_eq!(expected, result);
        }
        fixture.stop_query_daemon(&reference);
    }
}

#[test]
fn linear_cypher_reads_through_the_callers_transaction() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let snapshot = db
        .unchecked_transaction()
        .expect("begin caller's transaction");
    let caller = node(&snapshot, CLIENT, "Caller", "a", "caller.a", "a.py");
    let callee = node(&snapshot, CLIENT, "Callee", "b", "callee.b", "b.py");
    edge(&snapshot, CLIENT, caller, callee, "CALLS", json!({}));

    let query = cypher_linear::classify(
        "MATCH (a:Caller)-[:CALLS]->(b:Callee) RETURN b.name",
    )
    .expect("classify bounded query");
    let answer = query
        .execute_on(&snapshot, CLIENT)
        .expect("read caller's snapshot");
    assert_eq!(utf8_rows(&answer), [["b"]]);

    snapshot.rollback().expect("caller owns transaction");
    let answer = query.execute_on(db, CLIENT).expect("read after rollback");
    assert!(answer.rows.is_empty());
}

#[test]
fn linear_cypher_stops_inside_high_fanout_adjacency() {
    use cypher_linear::{ExecutionBudget, ExecutionError};

    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let tx = db.unchecked_transaction().expect("begin fixture write");
    let caller = node(&tx, CLIENT, "Caller", "a", "a", "a.py");
    let relay = node(&tx, CLIENT, "Relay", "b", "b", "b.py");
    edge(&tx, CLIENT, caller, relay, "CALLS", json!({}));
    let mut tail = 0;
    for n in 0..2048 {
        let name = format!("target{n}");
        let target = node(&tx, CLIENT, "Other", &name, &name, "c.py");
        edge(&tx, CLIENT, relay, target, "CALLS", json!({}));
        tail = target;
    }
    tx.commit().expect("publish fixture data");

    let query = cypher_linear::classify(
        "MATCH (a:Caller)-[:CALLS]->(b:Relay)-[:CALLS]->(c:Wanted) RETURN c.name",
    )
    .expect("classify bounded query");
    assert!(query.execute_on(db, CLIENT).unwrap().rows.is_empty());

    // If the budget were tested only after collecting adjacency, the scan
    // would return this storage error instead of the deadline or cancellation.
    fail_node_read(db, tail);
    assert!(matches!(
        query.execute_on(db, CLIENT),
        Err(ExecutionError::Storage(rusqlite::Error::SqliteFailure(_, Some(message))))
            if message == "integer overflow"
    ));

    let start = Instant::now();
    let checks = Cell::new(0);
    let clock = || {
        checks.set(checks.get() + 1);
        start
            + Duration::from_secs(match checks.get() {
                1 => 0,
                2 => 29,
                _ => 30,
            })
    };
    let mut deadline = ExecutionBudget::new(&clock, &|| false);
    assert!(matches!(
        query.execute_with_budget(db, CLIENT, &mut deadline),
        Err(ExecutionError::Deadline)
    ));
    assert_eq!(checks.get(), 3);

    let checks = Cell::new(0);
    let request_status = || {
        checks.set(checks.get() + 1);
        if checks.get() == 2 {
            Err(ExecutionError::Cancelled)
        } else {
            Ok(())
        }
    };
    let mut budget = ExecutionBudget::shared(&request_status, &|| 30_000);
    assert!(matches!(
        query.execute_with_budget(db, CLIENT, &mut budget),
        Err(ExecutionError::Cancelled)
    ));
    assert_eq!(checks.get(), 2);
}

#[test]
fn linear_cypher_filters_each_bound_node_before_expanding_it() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let tx = db.unchecked_transaction().expect("begin fixture write");
    let rejected_start =
        node(&tx, CLIENT, "Start", "ignored", "start.skip", "a.py");
    let start = node(&tx, CLIENT, "Start", "selected", "start.keep", "a.py");
    let rejected_end =
        node(&tx, CLIENT, "Finish", "ignored", "finish.skip", "b.py");
    let end = node(&tx, CLIENT, "Finish", "selected", "finish.keep", "b.py");
    let rejected_relay =
        node(&tx, CLIENT, "Relay", "ignored", "relay.skip", "c.py");
    let relay = node(&tx, CLIENT, "Relay", "selected", "relay.keep", "c.py");
    let target = node(&tx, CLIENT, "Target", "answer", "target", "d.py");
    for n in 0..3072 {
        let name = format!("other{n}");
        let other = node(&tx, CLIENT, "Other", &name, &name, "other.py");
        edge(&tx, CLIENT, rejected_start, other, "FWD", json!({}));
        edge(&tx, CLIENT, other, rejected_end, "REV", json!({}));
        edge(&tx, CLIENT, rejected_relay, other, "TAIL_LINK", json!({}));
    }
    edge(&tx, CLIENT, start, target, "FWD", json!({}));
    edge(&tx, CLIENT, start, end, "REV", json!({}));
    edge(&tx, CLIENT, start, rejected_relay, "JOIN", json!({}));
    edge(&tx, CLIENT, start, relay, "JOIN", json!({}));
    edge(&tx, CLIENT, relay, target, "TAIL_LINK", json!({}));
    tx.commit().expect("publish fixture data");

    let fixture = graph.snapshot();
    let reference = Fixture::reference_binary();
    fixture.start_query_daemon(&reference, Some("c"));
    for (cypher, expected) in [
        (
            "MATCH (a:Start)-[:FWD]->(b:Target) WHERE a.name = 'selected' RETURN b.name",
            "answer",
        ),
        (
            "MATCH (a:Start)-[:REV]->(b:Finish) WHERE a.file_path = 'a.py' AND b.name = 'selected' RETURN a.name",
            "selected",
        ),
        (
            "MATCH (a:Start)-[:JOIN]->(b:Relay)-[:TAIL_LINK]->(c:Target) WHERE b.name = 'selected' RETURN c.name",
            "answer",
        ),
    ] {
        // Budget creation, execution entry, scan completion, and row finalization.
        const FIXED_CHECKS: usize = 4;
        let started = Instant::now();
        let checks = Cell::new(0);
        let clock = || {
            checks.set(checks.get() + 1);
            if checks.get() <= FIXED_CHECKS {
                started
            } else {
                started + Duration::from_secs(30)
            }
        };
        let mut budget = cypher_linear::ExecutionBudget::new(&clock, &|| false);
        let query = cypher_linear::classify(cypher)
            .unwrap_or_else(|_| panic!("classify bounded query: {cypher}"));
        let answer = query
            .execute_with_budget(db, CLIENT, &mut budget)
            .unwrap_or_else(|error| panic!("{cypher}: {error:?}"));
        assert_eq!(answer.rows, graph.compare(cypher).rows, "{cypher}");
        let rows = utf8_rows(&answer);
        assert_eq!(rows, [[expected]], "{cypher}");
        assert_eq!(
            checks.get(),
            FIXED_CHECKS,
            "expanded rejected adjacency: {cypher}"
        );
        let output = fixture.query_on_daemon(&reference, CLIENT, cypher);
        assert!(output.status.success(), "{output:?}");
        let result: Value = serde_json::from_slice(&output.stdout)
            .expect("parse query response");
        assert_eq!(result["rows"], json!(rows), "{cypher}");
    }
    fixture.stop_query_daemon(&reference);
}

#[test]
fn linear_cypher_keeps_its_graph_when_a_replacement_publishes() {
    let fixture = GraphFixture::new(CLIENT).snapshot();
    let mut db = fixture.db(CLIENT);
    db.execute_batch("PRAGMA journal_mode = DELETE;")
        .expect("use a single-file database");
    let tx = db.transaction().expect("begin fixture write");
    let caller = node(&tx, CLIENT, "Caller", "a", "a", "a.py");
    for n in 0..1024 {
        let qualified_name = format!("target{n}");
        let target = node(&tx, CLIENT, "Target", "old", &qualified_name, "b.py");
        edge(&tx, CLIENT, caller, target, "CALLS", json!({}));
    }
    tx.commit().expect("publish fixture data");

    let live_path = fixture.0.join("cache").join("client.db");
    let staged_path = live_path.with_extension("stage");
    fs::copy(&live_path, &staged_path).expect("copy the staged generation");
    let staged = Connection::open(&staged_path).expect("open staged generation");
    staged
        .execute("UPDATE nodes SET name = 'new' WHERE label = 'Target'", [])
        .expect("prepare the replacement graph");
    drop(staged);

    let query = cypher_linear::classify(
        "MATCH (a:Caller)-[:CALLS]->(b:Target) RETURN b.name",
    )
    .expect("classify bounded query");
    let start = Instant::now();
    let checks = Cell::new(0);
    let clock = || {
        checks.set(checks.get() + 1);
        if checks.get() == 3 {
            fs::rename(&staged_path, &live_path).expect("publish replacement");
        }
        start
    };
    let mut budget = cypher_linear::ExecutionBudget::new(&clock, &|| false);
    let original = query
        .execute_with_budget(&db, CLIENT, &mut budget)
        .expect("read the caller's graph during publication");
    assert!(checks.get() > 3, "publish inside adjacency traversal");
    assert_eq!(original.rows.len(), 1024);
    assert!(utf8_rows(&original).iter().all(|row| row == &["old"]));
    let replacement = query
        .execute(&live_path, CLIENT)
        .expect("read the published replacement");
    assert_eq!(replacement.rows.len(), 1024);
    assert!(utf8_rows(&replacement).iter().all(|row| row == &["new"]));
}

#[test]
fn default_rust_query_preserves_two_hop_cursor_and_request_ids() {
    const QUERY: &str = "MATCH (a:Caller)-[:CALLS]->(b:Service)-[:HANDLES]->(c:Target) RETURN c.name";
    const ORDERED: &str = "MATCH (a:Caller)-[:CALLS]->(b:Service)-[:HANDLES]->(c:Target) RETURN c.name ORDER BY c.file_path";
    const MALFORMED: &str = "MATCH (a:Caller)-[:CALLS]->(b:Service)-[:HANDLES]->(c:Target) RETURN c.name ORDER BY labels(c)";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let caller = node(db, CLIENT, "Caller", "caller", "caller", "caller.py");
    let service =
        node(db, CLIENT, "Service", "service", "service", "service.py");
    edge(db, CLIENT, caller, service, "CALLS", json!({}));
    for name in ["first", "second"] {
        let target = node(db, CLIENT, "Target", name, name, "target.py");
        edge(db, CLIENT, service, target, "HANDLES", json!({}));
    }
    graph.compare(QUERY);
    graph.compare(ORDERED);
    let fixture = graph.snapshot();

    let run = |bin: &Path, backend: Option<&str>| {
        fixture.start_query_daemon(bin, backend);
        let before = fixture.rust_query_count();
        let request = json!({
            "project": CLIENT, "query": QUERY, "format": "json", "max_rows": 1
        });
        let first = fixture
            .command(bin)
            .args(["cli", "--quiet", "query_graph", &request.to_string()])
            .output()
            .unwrap();
        assert!(first.status.success(), "{first:?}");
        let first: Value = serde_json::from_slice(&first.stdout).unwrap();
        assert_eq!(first["rows"], json!([["first"]]));
        let cursor = first["next_cursor"].as_str().expect("first page cursor");

        let call = |id, arguments| {
            json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": "query_graph", "arguments": arguments }
            })
        };
        let next = call(
            json!(2),
            json!({
                "project": CLIENT, "query": QUERY, "cursor": cursor, "format": "json"
            }),
        );
        let ordered = call(
            json!("order"),
            json!({
                "project": CLIENT, "query": ORDERED, "format": "json"
            }),
        );
        let malformed = call(
            json!("bad-query"),
            json!({
                "project": CLIENT, "query": MALFORMED, "format": "json"
            }),
        );
        let requests = fixture.0.join("query-requests");
        fs::write(
            &requests,
            format!(
                "{}\n{}\n{next}\n{ordered}\n{malformed}\n",
                MCP_INIT, MCP_READY,
            ),
        )
        .unwrap();
        let forwarded = fixture
            .command(bin)
            .stdin(Stdio::from(fs::File::open(requests).unwrap()))
            .output()
            .unwrap();
        fixture.stop_query_daemon(bin);
        assert!(forwarded.status.success(), "{forwarded:?}");
        let replies: Vec<Value> = String::from_utf8(forwarded.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let reply = |id: Value| {
            replies
                .iter()
                .find(|reply| reply["id"] == id)
                .unwrap()
                .clone()
        };
        let next = reply(json!(2));
        let ordered = reply(json!("order"));
        let malformed = reply(json!("bad-query"));
        let rows = |reply: &Value| {
            assert_ne!(reply["result"]["isError"], true, "{reply}");
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            serde_json::from_str::<Value>(text).unwrap()["rows"].clone()
        };
        assert_eq!(rows(&next), json!([["second"]]));
        assert_eq!(rows(&ordered), json!([["first"], ["second"]]));
        assert_eq!(malformed["result"]["isError"], true);
        let offset = MALFORMED.rfind('(').unwrap();
        assert_eq!(
            malformed["result"]["content"][0]["text"],
            format!(
                "unexpected input at pos {offset} ('(') — the query was not fully parsed."
            )
        );
        assert_eq!(
            fixture.rust_query_count() - before,
            if backend.is_none() { 4 } else { 0 }
        );
        (first, next, ordered, malformed)
    };

    let reference = run(&Fixture::query_mode_comparison_binary(), Some("c"));
    let default = run(Path::new(MORI), None);
    assert_eq!(default, reference);
}

#[test]
fn zero_hop_impact_query_uses_rust_and_matches_c_pages() {
    // Graph UI declarationsInFiles("Function", ["a.py", "z.py"]).
    const IMPACT: &str = r#"MATCH (n:Function) WHERE n.file_path = "a.py" OR n.file_path = "z.py" RETURN n.name, n.qualified_name, n.file_path, n.start_line, n.end_line, n.is_test LIMIT 1000"#;
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let z = node(db, CLIENT, "Function", "zeta", "client.zeta", "z.py");
    db.execute(
        r#"UPDATE nodes SET start_line = 7, end_line = 11, properties = '{"is_test":true}' WHERE id = ?"#,
        [z],
    )
    .unwrap();
    node(db, CLIENT, "Function", "alpha", "client.alpha", "a.py");
    node(
        db,
        CLIENT,
        "Function",
        "excluded",
        "client.excluded",
        "b.py",
    );
    node(db, CLIENT, "Method", "method", "client.method", "a.py");

    let cases = [
        (IMPACT, 0, true),
        (IMPACT, 1, true),
        (
            "MATCH (n) WHERE n.name = 'alpha' OR n.name = 'zeta' RETURN n, n.file, n.name",
            0,
            true,
        ),
        (
            "MATCH (n:Function {file_path: 'a.py'}) WHERE n.name = 'alpha' AND n.is_test = '' RETURN n.name",
            0,
            true,
        ),
        ("MATCH (n:Missing) RETURN n.name", 0, true),
        ("MATCH (n:Function) RETURN n.name LIMIT 0", 0, true),
        (
            "MATCH (n:Function) WHERE n.file_path = 'a.py' OR n.file_path = 'z.py' RETURN n.name LIMIT 1",
            0,
            true,
        ),
        (
            "MATCH (n:Function) RETURN n.name ORDER BY n.start_line",
            0,
            true,
        ),
        (
            "MATCH (n:Function) WHERE n.name = 'alpha' OR n.name = 'zeta' AND n.file_path = 'z.py' RETURN n.name",
            0,
            true,
        ),
        ("MATCH (n:Function) RETURN count(n)", 0, true),
    ];
    let candidate = graph.compare_pages(&cases);
    let page = |i: usize| &candidate[i];
    let first = page(0);
    assert_eq!(
        first["columns"],
        json!([
            "n.name",
            "n.qualified_name",
            "n.file_path",
            "n.start_line",
            "n.end_line",
            "n.is_test"
        ])
    );
    assert_eq!(
        first["rows"],
        json!([["zeta", "client.zeta", "z.py", "7", "11", "true"]])
    );
    assert_eq!(first["total"], 2);
    assert_eq!(first["has_more"], true);
    assert_eq!(
        page(1)["rows"],
        json!([["alpha", "client.alpha", "a.py", "0", "0", ""]])
    );
    assert_eq!(page(2)["rows"], json!([["alpha", "a.py", "alpha"]]));
    assert_eq!(page(3)["rows"], json!([["alpha"]]));
    assert_eq!(page(4)["rows"], json!([]));
    assert_eq!(page(5)["rows"], json!([]));
    assert_eq!(page(6)["rows"], json!([["zeta"]]));
    assert_eq!(page(6)["total"], 1);
}

#[test]
fn zero_hop_property_byte_boundaries_and_wide_projection_match_c() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let split = format!("{}é", "a".repeat(510));
    let exact = format!("{}é", "a".repeat(509));
    let capped = "a".repeat(511);
    for (name, value) in [
        ("split", split.clone()),
        ("exact", exact.clone()),
        ("capped", format!("{capped}é")),
    ] {
        let id = node(db, CLIENT, "Boundary", name, name, "boundary.py");
        db.execute(
            "UPDATE nodes SET properties = ? WHERE id = ?",
            params![json!({"value": value}).to_string(), id],
        )
        .unwrap();
    }

    let keys = (0..32).map(|i| format!("prop{i}"));
    let values: Vec<_> = (0..32).map(|i| format!("value{i}")).collect();
    let properties: serde_json::Map<_, _> = keys
        .clone()
        .zip(values.iter().map(|value| json!(value)))
        .collect();
    let id = node(db, CLIENT, "Wide", "wide", "wide", "wide.py");
    db.execute(
        "UPDATE nodes SET properties = ? WHERE id = ?",
        params![Value::Object(properties).to_string(), id],
    )
    .unwrap();
    let columns: Vec<_> = keys.map(|key| format!("n.{key}")).collect();
    let wide = format!("MATCH (n:Wide) RETURN {}", columns.join(", "));
    assert!(cypher_linear::classify(&format!("{wide}, n.name")).is_err());

    let no_match =
        format!("MATCH (n:Boundary) WHERE n.value = '{split}' RETURN n.name");
    let exact_match = format!(
        "MATCH (n:Boundary) WHERE n.value = '{exact}' RETURN n.name, n.value"
    );
    let capped_match = format!(
        "MATCH (n:Boundary {{value: '{capped}'}}) RETURN n.name, n.value"
    );
    let pages = graph.compare_pages(&[
        (&no_match, 0, true),
        (&exact_match, 0, true),
        (&capped_match, 0, true),
        (&wide, 0, true),
    ]);
    assert_eq!(pages[0]["rows"], json!([]));
    assert_eq!(pages[1]["rows"], json!([["exact", exact]]));
    assert_eq!(pages[2]["rows"], json!([["capped", capped]]));
    assert_eq!(pages[3]["columns"], json!(columns));
    assert_eq!(pages[3]["rows"], json!([values]));
}

#[test]
fn split_projection_uses_native_mcp_serialization_and_cursor() {
    const QUERY: &str = "MATCH (n:Projection) RETURN n.value";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let first = "a".repeat(510);
    let second = "b".repeat(510);
    for (name, value) in [
        ("first", format!("{first}é")),
        ("second", format!("{second}€")),
    ] {
        let id = node(db, CLIENT, "Projection", name, name, "projection.py");
        db.execute(
            "UPDATE nodes SET properties = ? WHERE id = ?",
            params![json!({"value": value}).to_string(), id],
        )
        .unwrap();
    }
    let materialized = graph.compare(QUERY);
    assert_eq!(
        materialized.rows,
        [
            [[first.as_bytes(), &[0xc3]].concat()],
            [[second.as_bytes(), &[0xe2]].concat()],
        ]
    );
    let fixture = graph.snapshot();

    let run = |bin: &Path, backend: &str| {
        fixture.start_query_daemon(bin, Some(backend));
        let before = fixture.rust_query_count();
        let query = |args| fixture.mcp_query_text(bin, args);
        let first_page = query(
            json!({"project":CLIENT,"query":QUERY,"format":"json","max_rows":1}),
        );
        let page: Value = serde_json::from_str(&first_page).unwrap();
        let cursor = page["next_cursor"].as_str().expect("first page cursor");
        let next_page = query(
            json!({"project":CLIENT,"query":QUERY,"format":"json","cursor":cursor}),
        );
        let text = query(json!({"project":CLIENT,"query":QUERY}));
        let budget = query(
            json!({"project":CLIENT,"query":QUERY,"format":"json","max_output_tokens":128}),
        );
        assert_eq!(
            fixture.rust_query_count() - before,
            if backend == "rust" { 4 } else { 0 }
        );

        fixture.stop_query_daemon(bin);
        [first_page, next_page, text, budget]
    };
    let reference = run(&Fixture::query_mode_comparison_binary(), "c");
    let candidate = run(Path::new(MORI), "rust");
    assert_eq!(candidate, reference);
    let page =
        |index: usize| serde_json::from_str::<Value>(&candidate[index]).unwrap();
    // The native MCP tool payload encodes invalid UTF-8 losslessly.
    assert_eq!(
        page(0)["rows"],
        json!([[format!("@bytes:{}c3", "61".repeat(510))]])
    );
    assert_eq!(
        page(1)["rows"],
        json!([[format!("@bytes:{}e2", "62".repeat(510))]])
    );
    assert_eq!(page(3)["truncation_reason"], "output_budget");
}

#[test]
fn ordered_graph_ui_calls_match_native_ties_limits_and_cursor_pages() {
    // callsOut("client.caller", 4) and callsIn("client.target", 4).
    const OUT: &str = r#"MATCH (a)-[r:CALLS]->(b) WHERE a.qualified_name = "client.caller" RETURN b.name, b.qualified_name, b.file_path, b.start_line, r.line ORDER BY r.line LIMIT 4"#;
    const IN: &str = r#"MATCH (a)-[r:CALLS]->(b) WHERE b.qualified_name = "client.target" RETURN a.name, a.qualified_name, a.file_path, a.start_line, a.is_test, r.line ORDER BY r.line LIMIT 4"#;
    const ALIASED: &str = r#"MATCH (a)-[r:CALLS]->(b) WHERE b.qualified_name = "client.target" RETURN a.name AS symbol, r.line AS line ORDER BY line DESC, symbol ASC LIMIT 4"#;
    const JOINED: &str = r#"MATCH (a)-[r:CALLS]->(b) MATCH (b)-[:CALLS]->(c) WHERE c.qualified_name = "client.caller" RETURN a.name AS symbol, r.line AS line ORDER BY line DESC, symbol ASC LIMIT 4"#;
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let caller = node(
        db,
        CLIENT,
        "Function",
        "caller",
        "client.caller",
        "calls.py",
    );
    let target = node(
        db,
        CLIENT,
        "Function",
        "target",
        "client.target",
        "calls.py",
    );
    edge(db, CLIENT, target, caller, "CALLS", json!({}));
    for (name, props) in [
        ("ten", json!({"line": 10})),
        ("two-z", json!({"line": 2})),
        ("two-a", json!({"line": "02"})),
        ("negative", json!({"line": -1})),
        ("missing", json!({})),
        ("prefix", json!({"line": "2x"})),
    ] {
        let called = node(
            db,
            CLIENT,
            "Function",
            name,
            &format!("out.{name}"),
            "calls.py",
        );
        edge(db, CLIENT, caller, called, "CALLS", props.clone());
        let calling = node(
            db,
            CLIENT,
            "Function",
            name,
            &format!("in.{name}"),
            "calls.py",
        );
        edge(db, CLIENT, calling, target, "CALLS", props);
    }
    for source in [OUT, IN, ALIASED, JOINED] {
        graph.compare(source);
    }
    let fixture = graph.snapshot();

    let run = |bin: &Path, backend: &str| {
        fixture.start_query_daemon(bin, Some(backend));
        let query = |args| {
            let before = fixture.rust_query_count();
            let page = fixture.mcp_query_text(bin, args);
            assert_eq!(
                fixture.rust_query_count() - before,
                usize::from(backend == "rust")
            );
            page
        };
        let mut pages = Vec::new();
        for cypher in [OUT, IN, ALIASED, JOINED] {
            let first = query(
                json!({"project":CLIENT,"query":cypher,"format":"json","max_rows":2}),
            );
            let page: Value = serde_json::from_str(&first).unwrap();
            let cursor = page["next_cursor"].as_str().expect("ordered cursor");
            let second = query(
                json!({"project":CLIENT,"query":cypher,"format":"json","max_rows":2,"cursor":cursor}),
            );
            pages.push([first, second]);
        }
        fixture.stop_query_daemon(bin);
        pages
    };
    let reference = run(&Fixture::query_mode_comparison_binary(), "c");
    let candidate = run(Path::new(MORI), "rust");
    assert_eq!(candidate, reference);
    for (index, pages) in candidate.iter().enumerate() {
        let [first, second] = pages
            .each_ref()
            .map(|page| serde_json::from_str::<Value>(page).unwrap());
        assert_eq!(first["total"], 4);
        assert_eq!(first["has_more"], true);
        assert_eq!(second["offset"], 2);
        assert_eq!(second["has_more"], false);
        let names: Vec<_> = [&first, &second]
            .into_iter()
            .flat_map(|page| {
                page["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row[0].as_str().unwrap())
            })
            .collect();
        if index >= 2 {
            assert_eq!(first["columns"], json!(["symbol", "line"]));
            assert_eq!(names, ["ten", "prefix", "two-a", "two-z"]);
        } else {
            assert_eq!(names, ["negative", "missing", "two-z", "two-a"]);
        }
    }
}

#[test]
fn graph_ui_span_and_string_predicates_execute_in_rust() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    for (name, path, start, end) in [
        ("parse_outer", "span.py", 1, 40),
        ("parse_inner", "span.py", 10, 10),
        ("parse_after", "span.py", 11, 20),
        ("helper_inner", "other.py", 10, 10),
    ] {
        let id = node(db, CLIENT, "SpanProbe", name, name, path);
        db.execute(
            "UPDATE nodes SET start_line = ?, end_line = ? WHERE id = ?",
            params![start, end, id],
        )
        .unwrap();
    }
    let caller = node(db, CLIENT, "TextProbe", "caller", "caller", "span.py");
    for name in ["parse_first", "parse_second", "skip"] {
        let callee = node(db, CLIENT, "TextProbe", name, name, "span.py");
        edge(db, CLIENT, caller, callee, "CALLS", json!({}));
    }

    // Matches the Graph UI enclosing-symbol query, including span boundaries.
    let span = "MATCH (n:SpanProbe) WHERE n.file_path = 'span.py' AND n.start_line <= 10 AND n.end_line >= 10 RETURN n.name, n.start_line ORDER BY n.start_line DESC LIMIT 10";
    // The depth-one replay shape exercises a non-equality predicate on the far
    // binding, where it must not act as a seed equality.
    let prefix = "MATCH (a:TextProbe)-[:CALLS]->(b) WHERE b.name STARTS WITH 'parse' RETURN b.name ORDER BY b.name LIMIT 10";
    let text = "MATCH (n:SpanProbe) WHERE n.name CONTAINS 'inner' AND n.name ENDS WITH 'inner' AND n.name <> 'helper_inner' AND NOT n.name STARTS WITH 'helper' RETURN n.name";
    let strict = "MATCH (n:SpanProbe) WHERE n.start_line > 10 AND n.end_line < 40 AND n.file_path != 'other.py' RETURN n.name";
    let empty = "MATCH (n:SpanProbe) WHERE n.name CONTAINS '' OR n.name STARTS WITH 'absent' RETURN n.name ORDER BY n.name LIMIT 1";
    let mixed = "MATCH (n) WHERE n:SpanProbe AND ((n.start_line > 10.5 OR n.name IN ['helper_inner']) XOR n.file_path IS NULL) RETURN n.name ORDER BY n.name";
    let cross_alias = "MATCH (a:TextProbe)-[r:CALLS]->(b) WHERE a.file_path = b.file_path AND (r.line IS NULL AND b.name STARTS WITH 'parse') RETURN b.name ORDER BY b.name";
    let with_group = "MATCH (n:SpanProbe) WITH n.file_path AS path, count(*) AS c WHERE c > 0 RETURN path, c ORDER BY c DESC";
    let with_window = "MATCH (n:SpanProbe) WITH n AS f ORDER BY f.start_line DESC, f.name SKIP 1 LIMIT 1 WHERE f.start_line >= 10 RETURN f.name, f.start_line";
    let cases = [
        ((span, 0, true), json!([["parse_inner", "10"]])),
        ((span, 1, true), json!([["parse_outer", "1"]])),
        ((prefix, 0, true), json!([["parse_first"]])),
        ((prefix, 1, true), json!([["parse_second"]])),
        ((text, 0, true), json!([["parse_inner"]])),
        ((strict, 0, true), json!([["parse_after"]])),
        ((empty, 0, true), json!([["helper_inner"]])),
        ((mixed, 0, true), json!([["helper_inner"]])),
        ((mixed, 1, true), json!([["parse_after"]])),
        ((cross_alias, 1, true), json!([["parse_second"]])),
        ((with_group, 0, true), json!([["span.py", "3"]])),
        ((with_group, 1, true), json!([["other.py", "1"]])),
        ((with_window, 0, true), json!([["helper_inner", "10"]])),
    ];
    let inputs: Vec<_> = cases.iter().map(|(case, _)| *case).collect();
    for (page, ((query, _, _), rows)) in
        graph.compare_pages(&inputs).iter().zip(cases)
    {
        assert_eq!(page["rows"], rows, "{query}");
    }
}

#[test]
fn cypher_expressions_match_the_native_query_pages() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let lower = node(db, CLIENT, "ExprLower", "éclair", "lower", "expr.py");
    let upper = node(db, CLIENT, "ExprUpper", "Éclair", "upper", "expr.py");
    let bracket = node(db, CLIENT, "ExprLower", "[", "bracket", "expr.py");
    let refused = node(db, CLIENT, "ExprLower", "late", "late", "expr.py");
    let oversized = "((((a){20}){20}){20}){20}";
    for (id, properties) in [
        (lower, json!({"regex":"^é", "offset":"0", "out_degree":99})),
        (upper, json!({"regex":"^é", "offset":"1"})),
        (bracket, json!({"regex":"["})),
        (refused, json!({"regex":oversized})),
    ] {
        db.execute(
            "UPDATE nodes SET properties = ? WHERE id = ?",
            params![properties.to_string(), id],
        )
        .unwrap();
    }
    for (source, target, kind) in [
        (lower, lower, "CALLS"),
        (lower, upper, "CALLS"),
        (upper, lower, "CALLS"),
        (lower, bracket, "IMPORTS"),
        (bracket, lower, "calls"),
    ] {
        edge(db, CLIENT, source, target, kind, json!({}));
    }

    let cases = [
        (
            "MATCH (n:ExprUpper|ExprLower|ExprUpper) RETURN n.name",
            4,
            true,
        ),
        ("MATCH (n:exprlower|ExprUpper) RETURN n.name", 0, true),
        ("MATCH (n:ExprLower {name:'é.*'}) RETURN n.name", 0, true),
        ("MATCH (n:ExprLower {name:'['}) RETURN n.name", 0, true),
        (
            "MATCH (n:ExprLower|ExprUpper) WHERE n.name =~ '[' RETURN n.name",
            0,
            true,
        ),
        (
            "MATCH (n:ExprLower|ExprUpper) WHERE n.name =~ n.regex RETURN n.name LIMIT 1",
            0,
            true,
        ),
        (
            "MATCH (n:ExprLower) WITH n.name AS name, n.regex AS re WHERE name =~ re RETURN name LIMIT 1",
            0,
            true,
        ),
        (
            "MATCH (n:ExprLower|ExprUpper) WHERE n.in_degree >= 2 RETURN n.name, n.in_degree, n.out_degree",
            0,
            true,
        ),
        (
            "MATCH (a:ExprLower)-[r]->(b:ExprUpper|ExprUpper|ExprLower) WHERE a.name = 'éclair' RETURN b.name, type(r)",
            2,
            true,
        ),
        (
            "MATCH (a:ExprLower|ExprUpper|ExprLower)-[:CALLS]->(b) WHERE b.name = 'éclair' RETURN a.name, a.out_degree",
            1,
            true,
        ),
        (
            "MATCH (n:ExprLower) WITH n AS item, count(*) AS c WHERE item.out_degree >= 2 RETURN item.in_degree, c",
            0,
            true,
        ),
        (
            "MATCH (n:ExprUpper) RETURN SUBSTRING(n.name, n.offset, 1) AS split, substring(n.name, 0, 2) AS intact",
            0,
            true,
        ),
        (
            "MATCH (n:ExprUpper) RETURN substring(n.name, ' -1') AS blank, substring('éclair', 0, 2) AS literal",
            0,
            true,
        ),
        (
            "MATCH (a:ExprLower)-[:CALLS]->(b) WHERE substring(a.name, b.offset, 2) = 'é' RETURN b.name",
            0,
            true,
        ),
        (
            "MATCH (n:ExprLower|ExprUpper) WITH substring(n.name, 0, 2) AS prefix WHERE prefix = 'é' RETURN prefix",
            0,
            true,
        ),
        (
            "MATCH (n:ExprUpper) WITH n.name, n.offset, n AS item WHERE substring(n.name, n.offset, 1) <> '' RETURN item.name",
            0,
            true,
        ),
        (
            "MATCH (n:ExprLower) WHERE n.name IS NOT NULL OR n.name =~ n.regex RETURN n.name LIMIT 1",
            0,
            true,
        ),
        (
            "MATCH (n:ExprLower) WHERE n.name =~ n.regex RETURN n.name LIMIT 0",
            0,
            true,
        ),
    ];
    let pages = graph.compare_pages(&cases);
    assert_eq!(pages[0]["total"], 5);
    assert_eq!(pages[0]["rows"], json!([["Éclair"]]));
    assert_eq!(pages[1]["rows"], json!([["Éclair"]]));
    assert_eq!(pages[2]["rows"], json!([["éclair"]]));
    assert_eq!(pages[3]["rows"], json!([["["]]));
    assert_eq!(pages[4]["total"], 0);
    let warning = "a =~ or property regex pattern too large to compile: reduce nested {m,n} repetition or alternation — the comparison matched nothing";
    for page in &pages[5..=6] {
        assert_eq!(page["rows"], json!([["éclair"]]));
        assert_eq!(page["warning"], warning);
    }
    assert_eq!(pages[7]["rows"], json!([["éclair", "2", "2"]]));
    assert_eq!(pages[8]["total"], 3);
    assert_eq!(pages[9]["total"], 2);
    assert_eq!(pages[10]["rows"], json!([["2", "1"]]));
    assert_eq!(pages[11]["rows"], json!([["@bytes:89", "É"]]));
    assert_eq!(pages[12]["rows"], json!([["", "é"]]));
    assert_eq!(pages[13]["rows"], json!([["éclair"]]));
    assert_eq!(pages[14]["rows"], json!([["é"]]));
    assert_eq!(pages[15]["rows"], json!([["Éclair"]]));
    assert!(pages[16]["warning"].is_null());
    assert_eq!(pages[17]["rows"], json!([]));
    assert_eq!(pages[17]["warning"], warning);
}

#[test]
fn coalesce_checks_the_first_return_argument_scope() {
    let graph = GraphFixture::new(CLIENT);
    node(
        graph.db(),
        CLIENT,
        "Function",
        "placeholder",
        "client.placeholder",
        "placeholder.py",
    );
    let fixture = graph.snapshot();
    let missing =
        "MATCH (n:Function) WITH n.name RETURN coalesce(n.name, '') AS value";
    let diagnostic = cypher_linear::classify(missing)
        .unwrap_err()
        .diagnostic()
        .unwrap();
    assert_eq!(graph.native(missing).error(), Some(diagnostic.as_bytes()));
    let bin = Path::new(MORI);
    fixture.start_query_daemon(bin, None);
    let before = fixture.rust_query_count();
    let candidate = fixture.query_output(bin, CLIENT, missing);
    assert_eq!(fixture.rust_query_count() - before, 1);

    let reference = Fixture::query_mode_comparison_binary();
    fixture.start_query_daemon(&reference, Some("c"));
    let reference = fixture.query_output(&reference, CLIENT, missing);
    assert_eq!(candidate.status.code(), Some(1));
    assert_eq!(candidate.status, reference.status);
    assert_eq!(candidate.stderr, reference.stderr);
    assert!(String::from_utf8_lossy(&candidate.stderr).contains(
        "variable 'n' is not in scope for RETURN — the WITH clause did not carry it through",
    ));

    let valid = "MATCH (n:Function) WHERE n.name = 'placeholder' WITH n.name AS name RETURN coalesce(name, n.name) AS value";
    let pages = fixture.compare_query_pages(&[(valid, 0, true)]);
    assert_page(&graph.compare(valid), valid, 0, &pages[0]);
    assert_eq!(pages[0]["rows"], json!([["placeholder"]]));
}

#[test]
fn two_hop_regex_warnings_follow_native_traversal() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let start = node(db, CLIENT, "StartProbe", "start", "start", "regex.py");
    let middle = node(db, CLIENT, "MiddleProbe", "middle", "middle", "regex.py");
    let end = node(db, CLIENT, "EndProbe", "end", "end", "regex.py");
    let oversized = "((((a){20}){20}){20}){20}";
    edge(
        db,
        CLIENT,
        start,
        middle,
        "CALLS",
        json!({"regex": oversized}),
    );
    edge(db, CLIENT, middle, end, "HANDLES", json!({}));

    let missing = "MATCH (a:StartProbe)-[r:CALLS]->(b)-[:SERVES]->(c) WHERE b.name =~ r.regex RETURN c.name";
    let complete = "MATCH (a:StartProbe)-[r:CALLS]->(b)-[:HANDLES]->(c) WHERE b.name =~ r.regex RETURN c.name";
    let inline = format!(
        "MATCH (a:StartProbe)-[:CALLS]->(b)-[:HANDLES]->(c {{name:'{oversized}'}}) WHERE b.name = 'unmatched' RETURN c.name"
    );
    let pages = graph.compare_pages(&[
        (missing, 0, true),
        (complete, 0, true),
        (&inline, 0, true),
    ]);
    assert_eq!(pages[0]["rows"], json!([]));
    assert!(pages[0]["warning"].is_null());
    for page in &pages[1..] {
        assert_eq!(page["rows"], json!([]));
        assert!(
            page["warning"]
                .as_str()
                .unwrap()
                .contains("regex pattern too large to compile")
        );
    }
}

#[test]
fn bounded_count_projects_native_groups_and_empty_results_in_rust() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let first = node(db, CLIENT, "SourceProbe", "seed", "seed", "group.py");
    for (name, bucket) in [
        ("one", "beta"),
        ("two", "alpha"),
        ("three", "beta"),
        ("four", "gamma"),
        ("five", "alpha"),
    ] {
        let id = node(db, CLIENT, "CountProbe", name, name, "group.py");
        db.execute(
            "UPDATE nodes SET properties = ? WHERE id = ?",
            params![json!({"bucket":bucket}).to_string(), id],
        )
        .unwrap();
        if name == "one" {
            db.execute(
                "UPDATE nodes SET start_line = ?1, end_line = ?2 WHERE id = ?3",
                params![2147483648_i64, b"17 lines".as_slice(), id],
            )
            .unwrap();
        }
        edge(db, CLIENT, first, id, "CALLS", json!({}));
    }
    // The GROUP BY cell clips direct string fields at the same boundary as
    // native, even when the prefix ends midway through a UTF-8 scalar.
    let prefix = "a".repeat(510);
    for (name, qn) in [
        (format!("{prefix}é"), "one_clip"),
        (format!("{prefix}ê"), "two_clip"),
    ] {
        node(db, CLIENT, "ClipProbe", &name, qn, "group.py");
    }

    let grouped = "MATCH (n) WHERE n.file_path = 'group.py' RETURN n.label AS label, count(*) AS total ORDER BY total DESC, label";
    let ties =
        "MATCH (n:CountProbe) RETURN n.bucket, COUNT(*) ORDER BY COUNT(*) DESC";
    let one_hop = "MATCH (a:SourceProbe)-[:CALLS]->(b) RETURN b.bucket AS key, count(b) AS total ORDER BY total DESC, key LIMIT 2";
    let first_group = "MATCH (n:CountProbe) RETURN n.bucket, count(*) LIMIT 1";
    let wide_count = "MATCH (n:CountProbe) WHERE n.name = 'one' RETURN count(*)";
    let wide_lines = "MATCH (n:CountProbe) WHERE n.name = 'one' RETURN n.start_line, n.end_line";
    let missing_prop = "MATCH (n:CountProbe) RETURN count(n.missing)";
    let empty = "MATCH (n:MissingProbe) RETURN count(*) AS total";
    let empty_group = "MATCH (n:MissingProbe) RETURN n.label, count(*)";
    let zero_limit = "MATCH (n:CountProbe) RETURN count(*) LIMIT 0";
    let clip = "MATCH (n:ClipProbe) RETURN n.name, COUNT(n)";
    let compound = "MATCH (n:CountProbe) RETURN n.label, n.file_path, count(*)";
    let cases = [
        ((grouped, 0, true), json!([["CountProbe", "5"]])),
        ((grouped, 1, true), json!([["ClipProbe", "2"]])),
        ((ties, 0, true), json!([["beta", "2"]])),
        ((ties, 1, true), json!([["alpha", "2"]])),
        ((one_hop, 0, true), json!([["alpha", "2"]])),
        ((one_hop, 1, true), json!([["beta", "2"]])),
        ((first_group, 0, true), json!([["beta", "2"]])),
        ((wide_count, 0, true), json!([["1"]])),
        ((wide_lines, 0, true), json!([["-2147483648", "17"]])),
        ((missing_prop, 0, true), json!([["5"]])),
        ((empty, 0, true), json!([["0"]])),
        ((empty_group, 0, true), json!([])),
        ((zero_limit, 0, true), json!([])),
        (
            (clip, 0, true),
            json!([[format!("@bytes:{}c3", "61".repeat(510)), "2"]]),
        ),
        (
            (compound, 0, true),
            json!([["CountProbe", "group.py", "5"]]),
        ),
    ];
    let inputs: Vec<_> = cases.iter().map(|(case, _)| *case).collect();
    for (page, ((query, _, _), rows)) in
        graph.compare_pages(&inputs).iter().zip(cases)
    {
        assert_eq!(page["rows"], rows, "{query}");
    }
}

#[cfg(debug_assertions)]
#[test]
fn ordered_count_overflow_ranks_late_groups_in_rust() {
    use cypher_linear::{ExecutionBudget, ExecutionError};

    const QUERY: &str = "MATCH (n:RankProbe) RETURN n.name, count(*) AS total ORDER BY total DESC LIMIT 1";
    const TIES: &str = "MATCH (n:RankProbe) RETURN n.name, count(*) AS total ORDER BY total DESC LIMIT 3";
    const NUMERIC: &str = "MATCH (n:RankProbe) RETURN n.name, count(*) AS total ORDER BY n.name DESC, total DESC LIMIT 3";
    const ZERO: &str = "MATCH (n:RankProbe) RETURN n.name, count(*) AS total ORDER BY total DESC LIMIT 0";
    const WIDE: &str = "MATCH (n:RankProbe) RETURN n.name, count(*) AS total ORDER BY total DESC LIMIT 16384";
    const THREE_MATCH: &str = "MATCH (a:RankStart)-[:CALLS]->(hub:RankHub)
        MATCH (hub)-[:STEP]->(m:RankMiddle)
        MATCH (m)-[:FINISH]->(n:RankProbe)
        RETURN n.name, count(*) AS total ORDER BY total DESC LIMIT 1";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let start = node(db, CLIENT, "RankStart", "start", "rank.start", "rank.py");
    let hub = node(db, CLIENT, "RankHub", "hub", "rank.hub", "rank.py");
    let middle =
        node(db, CLIENT, "RankMiddle", "middle", "rank.middle", "rank.py");
    edge(db, CLIENT, start, hub, "CALLS", json!({}));
    edge(db, CLIENT, hub, middle, "STEP", json!({}));
    let mut tail = 0;
    for (index, name) in [
        "10", "beta", "alpha", "winner", "winner", "winner", "2", "", "beta",
        "alpha",
    ]
    .into_iter()
    .enumerate()
    {
        tail = node(
            db,
            CLIENT,
            "RankProbe",
            name,
            &format!("rank.{index}"),
            "rank.py",
        );
        edge(db, CLIENT, middle, tail, "FINISH", json!({}));
    }
    let mut budget = ExecutionBudget::new(&Instant::now, &|| false);
    budget.set_ordered_count_group_limit_for_tests(2);
    let query = cypher_linear::classify(QUERY).unwrap();
    let result = query.execute_with_budget(db, CLIENT, &mut budget).unwrap();
    assert_eq!(utf8_rows(&result), [["winner", "3"]]);

    let checks = Cell::new(0);
    let cancelled = || {
        checks.set(checks.get() + 1);
        // First scan start, first overflow, scan end, pre/post sort, replay.
        checks.get() >= 6
    };
    let mut budget = ExecutionBudget::new(&Instant::now, &cancelled);
    budget.set_ordered_count_group_limit_for_tests(2);
    assert!(matches!(
        query.execute_with_budget(db, CLIENT, &mut budget),
        Err(ExecutionError::Cancelled)
    ));
    assert!(db.is_autocommit());

    let cases = [
        (QUERY, 0, true),
        (TIES, 0, true),
        (TIES, 1, true),
        (TIES, 2, true),
        (NUMERIC, 0, true),
        (NUMERIC, 1, true),
        (NUMERIC, 2, true),
        (ZERO, 0, true),
        (WIDE, 0, false),
        (THREE_MATCH, 0, true),
    ];
    let pages = graph.compare_pages_with_budget(
        &cases,
        &[("MORI_TEST_ORDERED_COUNT_GROUP_LIMIT", "2")],
        |budget| budget.set_ordered_count_group_limit_for_tests(2),
    );
    assert_eq!(pages[0]["rows"], json!([["winner", "3"]]));
    assert_eq!(pages[1]["rows"], json!([["winner", "3"]]));
    assert_eq!(pages[2]["rows"], json!([["beta", "2"]]));
    assert_eq!(pages[3]["rows"], json!([["alpha", "2"]]));
    assert_eq!(pages[4]["rows"], json!([["10", "1"]]));
    assert_eq!(pages[5]["rows"], json!([["2", "1"]]));
    assert_eq!(pages[6]["rows"], json!([["winner", "3"]]));
    assert_eq!(pages[7]["rows"], json!([]));
    assert_eq!(pages[8]["rows"], json!([["winner", "3"]]));
    assert_eq!(pages[9]["rows"], json!([["winner", "3"]]));

    fail_node_read(db, tail);
    // A wide window gives up at overflow, before reading the failing row.
    let mut budget = ExecutionBudget::new(&Instant::now, &|| false);
    budget.set_ordered_count_group_limit_for_tests(2);
    let wide = cypher_linear::classify(WIDE).unwrap();
    assert!(matches!(
        wide.execute_with_budget(db, CLIENT, &mut budget),
        Err(ExecutionError::Unsupported)
    ));
    // A later SQLite error must still be detected for LIMIT 0.
    let query = cypher_linear::classify(ZERO).unwrap();
    assert!(matches!(
        query.execute_on(db, CLIENT),
        Err(ExecutionError::Storage(rusqlite::Error::SqliteFailure(_, Some(message))))
            if message == "integer overflow"
    ));
}

#[test]
fn ordered_count_overflow_uses_rust_by_default() {
    const QUERY: &str = "MATCH (n:RankProbe) RETURN n.name, count(*) AS total ORDER BY total DESC LIMIT 1";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    db.execute_batch(
        "WITH RECURSIVE seq(n) AS (VALUES (1) UNION ALL SELECT n + 1 FROM seq WHERE n < 16387)
         INSERT INTO nodes(project, label, name, qualified_name)
         SELECT 'client', 'RankProbe',
                CASE WHEN n > 16385 THEN 'winner' ELSE printf('key%05d', n) END,
                printf('rank.%d', n) FROM seq;",
    )
    .unwrap();
    let fixture = graph.snapshot();

    let reference = fixture.query_reference_output(CLIENT, QUERY);
    assert!(reference.status.success(), "{reference:?}");
    let bin = Path::new(MORI);
    fixture.start_query_daemon(bin, None);
    let before = fixture.rust_query_count();
    let candidate = fixture.query_output(bin, CLIENT, QUERY);
    assert!(candidate.status.success(), "{candidate:?}");
    assert_eq!(fixture.rust_query_count() - before, 1);
    assert_eq!(candidate.stdout, reference.stdout);
    let page: Value = serde_json::from_slice(&candidate.stdout).unwrap();
    assert_page(&graph.compare(QUERY), QUERY, 0, &page);
    assert_eq!(page["rows"], json!([["winner", "2"]]));
}

#[test]
fn untyped_one_hop_and_introspection_match_native_in_rust() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let root = node(db, CLIENT, "AdjRoot", "root", "adj.root", "adj.py");
    let alpha = node(db, CLIENT, "AdjLeaf", "alpha", "adj.alpha", "adj.py");
    let beta = node(db, CLIENT, "AdjLeaf", "beta", "adj.beta", "adj.py");
    let peer = node(db, CLIENT, "AdjPeer", "peer", "adj.peer", "adj.py");
    for (from, to, kind) in [
        (root, alpha, "CALLS"),
        (root, alpha, "IMPORTS"),
        (root, beta, "IMPORTS"),
        (peer, root, "REFERENCES"),
    ] {
        edge(db, CLIENT, from, to, kind, json!({}));
    }
    node(
        db,
        CLIENT,
        &format!("{}€", "a".repeat(508)),
        "raw",
        "adj.raw",
        "adj.py",
    );

    let groups = "MATCH (:AdjRoot)-[r]->(:AdjLeaf) RETURN type(r) AS t, count(*) AS n ORDER BY t";
    let reversed = "MATCH (a)-[r]->(b:AdjLeaf) WHERE b.qualified_name = 'adj.alpha' RETURN a.name, b.name, TYPE(r) AS t ORDER BY t";
    let inbound = "MATCH (b:AdjRoot)<-[r]-(a) RETURN a.name, type(r)";
    let unnamed = "MATCH (a:AdjRoot)-[]->(b) RETURN COUNT(b)";
    let labels = "MATCH (n:AdjLeaf) RETURN LABELS(n), n.name ORDER BY n.name";
    let label_groups = "MATCH (n:AdjLeaf) RETURN labels(n) AS l, count(*) AS n";
    let raw = "MATCH (n) WHERE n.name = 'raw' RETURN labels(n)";
    let compound = "MATCH (:AdjRoot)-[r:IMPORTS|CALLS]->(b:AdjLeaf) RETURN labels(b) AS lbl, type(r) AS kind, count(*) AS n ORDER BY n DESC, kind";
    let undirected =
        "MATCH (:AdjRoot)-[r:REFERENCES]-(b) RETURN b.name, type(r)";
    let cases = [
        ((groups, 0, true), json!([["CALLS", "1"]])),
        ((groups, 1, true), json!([["IMPORTS", "2"]])),
        ((reversed, 0, true), json!([["root", "alpha", "CALLS"]])),
        ((reversed, 1, true), json!([["root", "alpha", "IMPORTS"]])),
        ((inbound, 0, true), json!([["peer", "REFERENCES"]])),
        ((unnamed, 0, true), json!([["3"]])),
        ((labels, 0, true), json!([["[\"AdjLeaf\"]", "alpha"]])),
        ((label_groups, 0, true), json!([["[\"AdjLeaf\"]", "2"]])),
        (
            (raw, 0, true),
            json!([[format!("@bytes:5b22{}e2", "61".repeat(508))]]),
        ),
        (
            (compound, 0, true),
            json!([["[\"AdjLeaf\"]", "IMPORTS", "2"]]),
        ),
        ((undirected, 0, true), json!([["peer", "REFERENCES"]])),
    ];
    let inputs: Vec<_> = cases.iter().map(|(case, _)| *case).collect();
    let pages = graph.compare_pages(&inputs);
    for (page, ((query, _, _), rows)) in pages.iter().zip(cases) {
        assert_eq!(page["rows"], rows, "{query}");
    }
    assert_eq!(pages[4]["columns"], json!(["a.name", "type(r)"]));
    assert_eq!(pages[6]["columns"], json!(["labels(n)", "n.name"]));
    // The native parser accepts an alias above, and rejects this expression.
    assert!(
        cypher_linear::classify(
            "MATCH (a)-[r]->(b) RETURN type(r), count(*) ORDER BY type(r)"
        )
        .is_err()
    );
}

#[test]
fn distinct_edge_types_labels_and_tuples_match_native_in_rust() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let root = node(
        db,
        CLIENT,
        "DistinctRoot",
        "root",
        "distinct.root",
        "distinct.py",
    );
    for index in 0..24 {
        let name = format!("leaf{index}");
        let leaf = node(db, CLIENT, "DistinctLeaf", &name, &name, "distinct.py");
        edge(db, CLIENT, root, leaf, "CALLS", json!({}));
        if index == 23 {
            edge(db, CLIENT, root, leaf, "HAS_BRANCH", json!({}));
            edge(db, CLIENT, root, leaf, "REFERENCES", json!({}));
        }
    }
    for (index, (name, value)) in [("a", "b:c"), ("a:b", "c"), ("a", "b:c")]
        .into_iter()
        .enumerate()
    {
        let id = node(
            db,
            CLIENT,
            "DistinctTuple",
            name,
            &format!("tuple{index}"),
            "tuple.py",
        );
        db.execute(
            "UPDATE nodes SET properties = ? WHERE id = ?",
            params![json!({"value": value}).to_string(), id],
        )
        .unwrap();
    }
    for (index, raw) in
        [b"raw\xff\0one", b"raw\xff\0two"].into_iter().enumerate()
    {
        let id = node(
            db,
            CLIENT,
            "DistinctBytes",
            "raw",
            &format!("raw{index}"),
            "raw.py",
        );
        db.execute(
            "UPDATE nodes SET name = ? WHERE id = ?",
            params![raw.as_slice(), id],
        )
        .unwrap();
    }

    let edge_types = "MATCH (:DistinctRoot)-[r]->(:DistinctLeaf) RETURN DISTINCT type(r) AS t LIMIT 2";
    let ordered = "MATCH (:DistinctRoot)-[r]->(:DistinctLeaf) RETURN DISTINCT type(r) AS t ORDER BY t DESC LIMIT 2";
    let ordered_zero = "MATCH (:DistinctRoot)-[r]->(:DistinctLeaf) RETURN DISTINCT type(r) AS t ORDER BY t LIMIT 0";
    let labels = "MATCH (n) WHERE n.file_path = 'distinct.py' RETURN DISTINCT labels(n) AS l ORDER BY l";
    let tuples = "MATCH (n:DistinctTuple) RETURN DISTINCT n.name AS symbol, n.value AS payload";
    let ties = "MATCH (n:DistinctTuple) RETURN DISTINCT n.file_path AS p, n.name, n.value ORDER BY p";
    let raw = "MATCH (n:DistinctBytes) RETURN DISTINCT n.name";
    let skip = "MATCH (:DistinctRoot)-[r]->(:DistinctLeaf) RETURN DISTINCT type(r) AS t ORDER BY t SKIP 1 LIMIT 1";
    let aggregate = "MATCH (n:DistinctLeaf) RETURN DISTINCT n.label, count(*)";
    let cases = [
        ((edge_types, 0, true), json!([["CALLS"]])),
        ((edge_types, 1, true), json!([["HAS_BRANCH"]])),
        ((ordered, 0, true), json!([["REFERENCES"]])),
        ((ordered, 1, true), json!([["HAS_BRANCH"]])),
        ((ordered_zero, 0, true), json!([])),
        ((labels, 0, true), json!([["[\"DistinctLeaf\"]"]])),
        ((labels, 1, true), json!([["[\"DistinctRoot\"]"]])),
        ((tuples, 0, true), json!([["a", "b:c"]])),
        ((tuples, 1, true), json!([["a:b", "c"]])),
        ((raw, 0, true), json!([["@bytes:726177ff"]])),
        ((skip, 0, true), json!([["HAS_BRANCH"]])),
        ((aggregate, 0, true), json!([["DistinctLeaf", "24"]])),
        ((ties, 0, true), json!([["tuple.py", "a", "b:c"]])),
        ((ties, 1, true), json!([["tuple.py", "a:b", "c"]])),
    ];
    let inputs: Vec<_> = cases.iter().map(|(case, _)| *case).collect();
    let pages = graph.compare_pages(&inputs);
    for (page, ((query, _, _), rows)) in pages.iter().zip(cases) {
        assert_eq!(page["rows"], rows, "{query}");
    }
    assert_eq!(pages[1]["total_relation"], "eq");
    assert_eq!(pages[9]["total"], 1);
}

#[test]
fn union_collect_and_star_match_native_pages() {
    const UNION: &str = "MATCH (a:RowSource)-[:CALLS]->(b) RETURN b.name AS val ORDER BY val SKIP 1 LIMIT 2 UNION MATCH (n:RowSource) RETURN n.name ORDER BY n.name";
    const UNION_ALL: &str = "MATCH (a:RowSource)-[:CALLS]->(b) RETURN b.name AS val ORDER BY val SKIP 1 LIMIT 2 UNION ALL MATCH (n:RowSource) RETURN n.name ORDER BY n.name";
    const STAR: &str = "MATCH (:RowSource)-[]->(:RowTarget)-[r:USES|CALLS]->(n) RETURN DISTINCT * ORDER BY r.name, n.name DESC SKIP 1 LIMIT 2";
    const COLLECT: &str = "MATCH (a:RowSource)-[r:CALLS]->(b) RETURN b.label AS kind, collect(DISTINCT r.amount) AS vals ORDER BY kind";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let source = node(db, CLIENT, "RowSource", "same", "source", "source.py");
    let first = node(db, CLIENT, "RowTarget", "same", "first", "target.py");
    let second = node(db, CLIENT, "RowTarget", "same", "second", "target.py");
    let third = node(db, CLIENT, "RowTarget", "other", "third", "target.py");
    edge(db, CLIENT, source, first, "CALLS", json!({"amount": 2}));
    edge(db, CLIENT, source, second, "CALLS", json!({"amount": 2}));
    edge(db, CLIENT, source, third, "CALLS", json!({"amount": null}));
    edge(db, CLIENT, first, second, "CALLS", json!({}));
    edge(db, CLIENT, first, third, "USES", json!({}));
    edge(db, CLIENT, second, third, "USES", json!({}));

    let pages = graph.compare_pages(&[
        (UNION, 0, true),
        (UNION, 1, true),
        (UNION_ALL, 0, true),
        (UNION_ALL, 2, true),
        (STAR, 0, true),
        (COLLECT, 0, true),
    ]);
    assert_eq!(pages[0]["columns"], json!(["val"]));
    assert_eq!(pages[0]["rows"], json!([["same"]]));
    assert_eq!(pages[0]["total"], 1);
    assert_eq!(pages[1]["rows"], json!([]));
    assert_eq!(pages[2]["total"], 3);
    assert_eq!(pages[2]["has_more"], true);
    assert_eq!(pages[3]["rows"], json!([["same"]]));
    assert_eq!(
        pages[4]["columns"],
        json!([
            "n.name",
            "n.qualified_name",
            "n.label",
            "n.file_path",
            "r.name",
            "r.qualified_name",
            "r.label",
            "r.file_path",
        ])
    );
    assert_eq!(
        pages[4]["rows"],
        json!([[
            "other",
            "third",
            "RowTarget",
            "target.py",
            "USES",
            "",
            "",
            ""
        ]])
    );
    assert_eq!(
        pages[5]["rows"],
        json!([["RowTarget", r#"["2","2","null"]"#]])
    );
    graph.compare_reference(
        COLLECT,
        &graph.snapshot().query_reference(CLIENT, COLLECT),
    );
}

#[test]
fn ordered_aliases_keep_lexical_keys_and_raw_split_bytes() {
    const QUERY: &str = "MATCH (n:SortProbe) RETURN n.name AS symbol, n.value AS key ORDER BY key ASC";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let prefix = "a".repeat(510);
    for (name, key) in [
        ("euro", format!("{prefix}€")),
        ("accent", format!("{prefix}é")),
        ("two", "2".to_owned()),
        ("ten", "10".to_owned()),
    ] {
        let id = node(db, CLIENT, "SortProbe", name, name, "sort.py");
        db.execute(
            "UPDATE nodes SET properties = ? WHERE id = ?",
            params![json!({"value": key}).to_string(), id],
        )
        .unwrap();
    }
    let empty = format!("{QUERY} LIMIT 0");
    let pages = graph.compare_pages(&[
        (QUERY, 0, true),
        (QUERY, 1, true),
        (QUERY, 2, true),
        (QUERY, 3, true),
        (&empty, 0, true),
    ]);
    assert_eq!(pages[0]["rows"], json!([["ten", "10"]]));
    assert_eq!(pages[1]["rows"], json!([["two", "2"]]));
    assert_eq!(
        pages[2]["rows"],
        json!([["accent", format!("@bytes:{}c3", "61".repeat(510))]])
    );
    assert_eq!(
        pages[3]["rows"],
        json!([["euro", format!("@bytes:{}e2", "61".repeat(510))]])
    );
    assert_eq!(pages[4]["rows"], json!([]));
}

#[test]
fn ordered_cross_edge_queries_preserve_malformed_sqlite_text() {
    const PROJECTION: &str = "MATCH (n:RawSource)-[r:CALLS]->(m) WHERE n.anchor = 'visible' AND n.hidden = '' RETURN n, n.name, n.raw, n.hidden, m.raw, r.note, r ORDER BY r.note LIMIT 2";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let source = node(db, CLIENT, "RawSource", "source", "source", "raw.py");
    let target = node(db, CLIENT, "Function", "target", "target", "raw.py");
    edge(db, CLIENT, source, target, "CALLS", json!({}));
    db.execute(
        "UPDATE nodes SET name = CAST(? AS TEXT), properties = CAST(? AS TEXT) WHERE id = ?",
        params![
            b"n\xff\0suffix".as_slice(),
            b"{\"anchor\":\"visible\",\"raw\":\"a\xff\"}\0{\"hidden\":\"tail\"}".as_slice(),
            source,
        ],
    )
    .unwrap();
    db.execute(
        "UPDATE nodes SET properties = CAST(? AS TEXT) WHERE id = ?",
        params![b"{\"raw\":\"b\x80\"}".as_slice(), target],
    )
    .unwrap();
    db.execute(
        "UPDATE edges SET properties = CAST(? AS TEXT) WHERE source_id = ? AND target_id = ?",
        params![b"{\"note\":\"e\xfe\"}\0ignored".as_slice(), source, target],
    )
    .unwrap();

    let no_channel = "MATCH (n:RawSource)-[r:CROSS_CHANNEL]->(m) RETURN n.raw, r.note ORDER BY r.note LIMIT 2";
    let no_http = "MATCH (n:RawSource)-[r:CROSS_HTTP_CALLS]->(m) RETURN n.raw, r.note ORDER BY r.note LIMIT 2";
    let pages = graph.compare_pages(&[
        (no_channel, 0, true),
        (no_http, 0, true),
        (PROJECTION, 0, true),
    ]);
    assert_eq!(pages[0]["rows"], json!([]));
    assert_eq!(pages[1]["rows"], json!([]));
    assert_eq!(
        pages[2]["rows"],
        json!([[
            "@bytes:6eff",
            "@bytes:6eff",
            "@bytes:61ff",
            "",
            "@bytes:6280",
            "@bytes:65fe",
            "@bytes:7b226e6f7465223a2265fe227d"
        ]])
    );
}

#[test]
fn cypher_projects_blobs_in_text_affinity_columns_like_c() {
    const QUERY: &str = "MATCH (n:BlobSource)-[r:CALLS]->(m) WHERE n.anchor = 'visible' RETURN n.name, n.raw, n.hidden, r.note, r ORDER BY r.note";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let source = node(db, CLIENT, "BlobSource", "source", "source", "blob.py");
    let target = node(db, CLIENT, "Function", "target", "target", "blob.py");
    edge(db, CLIENT, source, target, "CALLS", json!({}));
    db.execute(
        "UPDATE nodes SET name = ?, properties = ? WHERE id = ?",
        params![
            b"n\xff\0suffix".as_slice(),
            b"{\"anchor\":\"visible\",\"raw\":\"a\xff\"}\0{\"hidden\":\"tail\"}"
                .as_slice(),
            source,
        ],
    )
    .unwrap();
    db.execute(
        "UPDATE edges SET properties = ? WHERE source_id = ? AND target_id = ?",
        params![br#"{"note":"same"}"#.as_slice(), source, target],
    )
    .unwrap();
    let storage_classes: (String, String, String) = db
        .query_row(
            "SELECT typeof(n.name), typeof(n.properties), typeof(e.properties)
         FROM nodes n JOIN edges e ON e.source_id = n.id WHERE n.id = ?",
            [source],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        storage_classes,
        ("blob".into(), "blob".into(), "blob".into())
    );

    let pages = graph.compare_pages(&[(QUERY, 0, true)]);
    assert_eq!(
        pages[0]["rows"],
        json!([[
            "@bytes:6eff",
            "@bytes:61ff",
            "",
            "same",
            "{\"note\":\"same\"}"
        ]])
    );
}

#[test]
fn unordered_aliases_preserve_empty_properties_in_wide_projections() {
    const WIDE: &str = "MATCH (a:AliasSource)-[r:CALLS]->(b) RETURN r.one AS first, r.two, r.three, r.four, r.five, r.six, r.seven, r.eight, r.nine AS last";
    const NARROW: &str = "MATCH (a:AliasSource)-[r:CALLS]->(b) RETURN r.one AS first, r.nine AS last";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let caller = node(db, CLIENT, "AliasSource", "caller", "caller", "calls.py");
    let target = node(db, CLIENT, "Function", "target", "target", "calls.py");
    edge(
        db,
        CLIENT,
        caller,
        target,
        "CALLS",
        json!({"nine": "ninth"}),
    );
    graph.compare(WIDE);
    let fixture = graph.snapshot();

    // Compare the current evaluators. The pinned C reference predates the
    // fix for the ninth lookup overwriting the first empty property.
    let bin = Path::new(MORI);
    for backend in ["c", "rust"] {
        fixture.start_query_daemon(bin, Some(backend));
        let before = fixture.rust_query_count();
        let output = fixture.query_output(bin, CLIENT, WIDE);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            fixture.rust_query_count() - before,
            usize::from(backend == "rust")
        );
        let page: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(page["columns"][0], "first");
        assert_eq!(page["columns"][8], "last");
        assert_eq!(
            page["rows"],
            json!([["", "", "", "", "", "", "", "", "ninth"]])
        );
    }
    let pages = fixture.compare_query_pages(&[(NARROW, 0, true)]);
    assert_page(&graph.compare(NARROW), NARROW, 0, &pages[0]);
    assert_eq!(pages[0]["columns"], json!(["first", "last"]));
    assert_eq!(pages[0]["rows"], json!([["", "ninth"]]));
}

fn seed_zero_hop_scan(db: &Connection, count: i64) {
    db.execute(
        "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n + 1 FROM seq WHERE n < ?1)
         INSERT INTO nodes(project, label, name, qualified_name)
         SELECT 'client', 'Ceiling', CASE n WHEN 100000 THEN 'best' ELSE 'node' END,
                printf('node%d', n) FROM seq",
        [count],
    )
    .expect("seed the scan");
}

#[test]
fn zero_hop_scan_checks_budget_and_matches_native_row_ceiling() {
    use cypher_linear::{ExecutionBudget, ExecutionError};

    const MATCH: &str = "MATCH (n:Ceiling) RETURN n.name";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    seed_zero_hop_scan(db, 100_000);
    let fixture = graph.snapshot();
    let below = format!("{MATCH} LIMIT 99999");
    let ceiling = format!("{MATCH} LIMIT 100000");
    let queries = [below.as_str(), MATCH, ceiling.as_str()];
    let reference = Fixture::reference_binary();
    fixture.start_query_daemon(&reference, Some("c"));
    let c =
        queries.map(|query| fixture.query_on_daemon(&reference, CLIENT, query));
    fixture.stop_query_daemon(&reference);

    let bin = Path::new(MORI);
    fixture.start_query_daemon(bin, Some("rust"));
    let rust = queries.map(|query| {
        let before = fixture.rust_query_count();
        let output = fixture.query_on_daemon(bin, CLIENT, query);
        assert_eq!(fixture.rust_query_count() - before, 1, "{query}");
        output
    });
    fixture.stop_query_daemon(bin);

    assert!(
        c[0].status.success() && rust[0].status.success(),
        "{c:?}\n{rust:?}"
    );
    assert_eq!(c[0].stdout, rust[0].stdout);
    let result: Value = serde_json::from_slice(&rust[0].stdout).unwrap();
    assert_eq!(result["total"], 99_999);

    for (c, rust) in c[1..].iter().zip(&rust[1..]) {
        assert_eq!(c.status.code(), Some(1), "{c:?}");
        assert_eq!(rust.status.code(), c.status.code(), "{rust:?}");
        assert_eq!(rust.stdout, c.stdout);
        for output in [c, rust] {
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("result exceeded 100k rows"),
                "{output:?}"
            );
        }
    }

    let ordered = format!("{MATCH} ORDER BY n.name LIMIT 1");
    let at_limit = graph.mcp_pages(&[(&ordered, 0, true)], &[]);
    assert_eq!(at_limit[0]["rows"], json!([["best"]]));
    assert_eq!(at_limit[0]["total_relation"], "eq");

    let query = cypher_linear::classify(&ordered).unwrap();
    let checks = Cell::new(0);
    // Initial check, one per 1024 scanned rows, then the pre-sort check.
    // Cancel at the next poll while preparing the sort keys.
    let cancelled = || {
        checks.set(checks.get() + 1);
        checks.get() == 3 + 100_000 / 1024
    };
    let mut budget = ExecutionBudget::new(&Instant::now, &cancelled);
    assert!(matches!(
        query.execute_with_budget(db, CLIENT, &mut budget),
        Err(ExecutionError::Cancelled)
    ));
}

#[test]
fn zero_hop_scan_matches_native_pages_over_the_row_ceiling() {
    const MATCH: &str = "MATCH (n:Ceiling) RETURN n.name";
    // Require the frozen binary even when running this test on its own.
    Fixture::reference_binary();
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    seed_zero_hop_scan(db, 100_000);
    node(db, CLIENT, "Ceiling", "aaa", "node100001", "ceiling.py");
    let two = format!("{MATCH} ORDER BY n.name LIMIT 2");
    let zero = format!("{MATCH} ORDER BY n.name LIMIT 0");
    let distinct =
        "MATCH (n:Ceiling) RETURN DISTINCT n.name ORDER BY n.name LIMIT 3";
    let distinct_cap = "MATCH (n:Ceiling) RETURN DISTINCT n.qualified_name ORDER BY n.qualified_name LIMIT 1";
    let pages = graph.mcp_pages(
        &[
            (&two, 0, true),
            (&two, 1, true),
            (&zero, 0, true),
            (distinct, 0, true),
            (distinct, 2, true),
            (distinct_cap, 0, true),
        ],
        &[],
    );
    let (over_limit, pages) = pages.split_at(3);
    assert_eq!(over_limit[0]["rows"], json!([["best"]]));
    assert_eq!(over_limit[1]["rows"], json!([["node"]]));
    assert_eq!(over_limit[0]["total"], 2);
    assert_eq!(over_limit[1]["total"], 2);
    assert_eq!(over_limit[0]["truncation_reason"], "page_limit");
    assert_eq!(over_limit[1]["truncation_reason"], "engine_limit");
    assert_eq!(over_limit[2]["rows"], json!([]));
    assert_eq!(over_limit[2]["total"], 0);
    assert_eq!(over_limit[2]["truncation_reason"], "engine_limit");
    for page in over_limit {
        assert_eq!(page["total_relation"], "gte");
        assert_eq!(page["has_more"], true);
        assert_eq!(page["truncated"], true);
    }

    assert_eq!(pages[0]["rows"], json!([["aaa"]]));
    assert_eq!(pages[1]["rows"], json!([["node"]]));
    assert_eq!(pages[1]["total"], 3);
    assert_eq!(pages[1]["total_relation"], "eq");
    assert_eq!(pages[2]["total_relation"], "gte");
    assert_eq!(pages[2]["truncation_reason"], "engine_limit");
}

#[test]
fn zero_hop_scan_checks_budget_before_storage_failure() {
    use cypher_linear::{ExecutionBudget, ExecutionError};

    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    seed_zero_hop_scan(db, 2_048);
    // All predicates miss. A budget check only at the end of the scan would
    // reach this unreadable row and report a storage error first.
    let tail = db
        .query_row(
            "SELECT id FROM nodes WHERE qualified_name = 'node2048'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    fail_node_read(db, tail);
    let distinct = cypher_linear::classify(
        "MATCH (n:Ceiling) RETURN DISTINCT n.name LIMIT 1",
    )
    .unwrap();
    assert!(matches!(
        distinct.execute_on(db, CLIENT),
        Err(ExecutionError::Storage(rusqlite::Error::SqliteFailure(_, Some(message))))
            if message == "integer overflow"
    ));
    let query = cypher_linear::classify(
        "MATCH (n:Ceiling) WHERE n.name = 'absent' RETURN n.name LIMIT 1",
    )
    .unwrap();
    assert!(matches!(
        query.execute_on(db, CLIENT),
        Err(ExecutionError::Storage(rusqlite::Error::SqliteFailure(_, Some(message))))
            if message == "integer overflow"
    ));
    let checks = Cell::new(0);
    let cancelled = || {
        checks.set(checks.get() + 1);
        checks.get() == 2
    };
    let mut budget = ExecutionBudget::new(&Instant::now, &cancelled);
    assert!(matches!(
        query.execute_with_budget(db, CLIENT, &mut budget),
        Err(ExecutionError::Cancelled)
    ));
    assert_eq!(checks.get(), 2);

    let checks = Cell::new(0);
    let start = Instant::now();
    let clock = || {
        checks.set(checks.get() + 1);
        start + Duration::from_secs(if checks.get() >= 3 { 30 } else { 0 })
    };
    let mut budget = ExecutionBudget::new(&clock, &|| false);
    assert!(matches!(
        query.execute_with_budget(db, CLIENT, &mut budget),
        Err(ExecutionError::Deadline)
    ));
    assert_eq!(checks.get(), 3);
}

#[test]
fn linear_cypher_matches_the_native_result_ceiling() {
    const MATCH: &str = "MATCH (a:Caller)-[:CALLS]->(b:Service)-[:HANDLES]->(c:Target) RETURN c.name";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let tx = db.unchecked_transaction().expect("begin fixture write");
    let service = node(&tx, CLIENT, "Service", "relay", "relay", "relay.py");
    // 650 edges expand to exactly 100,000 two-hop result rows.
    for n in 0..250 {
        let name = format!("caller{n}");
        let caller = node(&tx, CLIENT, "Caller", &name, &name, "caller.py");
        edge(&tx, CLIENT, caller, service, "CALLS", json!({}));
    }
    for n in 0..400 {
        let name = format!("target{n}");
        let target = node(&tx, CLIENT, "Target", &name, &name, "target.py");
        edge(&tx, CLIENT, service, target, "HANDLES", json!({}));
    }
    tx.commit().expect("publish fixture data");

    let fixture = graph.snapshot();
    let below_ceiling = format!("{MATCH} LIMIT 99999");
    let bin = Fixture::reference_binary();
    let at_ceiling = format!("{MATCH} LIMIT 100000");
    let ((output, at_limit), answer) = std::thread::scope(|scope| {
        let native = scope.spawn(|| {
            fixture.start_query_daemon(&bin, Some("c"));
            let below = fixture.query_on_daemon(&bin, CLIENT, &below_ceiling);
            let at = fixture.query_on_daemon(&bin, CLIENT, &at_ceiling);
            fixture.stop_query_daemon(&bin);
            (below, at)
        });
        let query =
            cypher_linear::classify(&below_ceiling).expect("classify query");
        let answer =
            query.execute_on(db, CLIENT).expect("execute below ceiling");
        (native.join().unwrap(), answer)
    });
    assert!(output.status.success(), "{output:?}");
    let reference: Value =
        serde_json::from_slice(&output.stdout).expect("parse query response");
    assert_eq!(reference["total"], answer.rows.len());
    assert_eq!(answer.rows.len(), 99_999);
    assert_eq!(reference["total_relation"], "eq");

    assert_eq!(at_limit.status.code(), Some(1), "{at_limit:?}");
    assert!(
        String::from_utf8_lossy(&at_limit.stderr)
            .contains("result exceeded 100k rows")
    );

    // Reading the next start node would fail in Rust. At the ceiling the
    // result is already known, so the evaluator must stop before that read.
    let tail = node(db, CLIENT, "Caller", "tail", "tail", "caller.py");
    fail_node_read(db, tail);
    for cypher in [&at_ceiling, MATCH] {
        let query = cypher_linear::classify(cypher).expect("classify query");
        assert!(matches!(
            query.execute_on(db, CLIENT),
            Err(cypher_linear::ExecutionError::RowCeiling)
        ));
    }
}

#[test]
fn three_match_default_dispatch_matches_both_c_evaluators() {
    const MATCH: &str = "MATCH (a:ThreeStart)-[r:CALLS]->(hub:ThreeHub)
        MATCH (m:ThreeMiddle)<-[s:STEP]-(hub)
        MATCH (leaf:ThreeLeaf)-[t:FINISH]->(hub)
        WHERE m.name = 'middle' AND leaf.name <> 'ignored'
        RETURN a.name AS caller, leaf.name AS target, r.line AS line,
               s.type AS step_type, t.rank AS priority";
    const BOUND_PAIR: &str = "MATCH (a:ThreeStart)-[:CALLS]->(hub:ThreeHub)
        MATCH (hub)-[:STEP]->(m:ThreeMiddle)
        MATCH (a)-[t:CALLS]->(hub) RETURN m.name, t.line";
    const SECOND_CLAUSE_ANCHOR: &str =
        "MATCH (a:ThreeStart)-[:CALLS]->(hub:ThreeHub)
        MATCH (hub)-[:STEP]->(m:ThreeMiddle)
        MATCH (m)-[:PUBLISH]->(leaf:ThreeLeaf)
        RETURN leaf.name ORDER BY leaf.name";
    const FALLBACK: &str = "MATCH (a:ThreeStart)-[:CALLS]->(hub:ThreeHub)
        MATCH (hub)-[:STEP]->(m:ThreeMiddle) MATCH (leaf:ThreeLeaf)
        RETURN leaf.name ORDER BY leaf.name LIMIT 1";

    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let add_node =
        |label, name, qn| node(db, CLIENT, label, name, qn, "three.py");
    let hub = add_node("ThreeHub", "hub", "three.hub");
    let dead = add_node("ThreeHub", "dead", "three.dead");
    let middle = add_node("ThreeMiddle", "middle", "three.middle");
    for qn in ["three.first", "three.second"] {
        let start = add_node("ThreeStart", "start", qn);
        edge(db, CLIENT, start, hub, "CALLS", json!({"line": 10}));
        edge(db, CLIENT, start, dead, "CALLS", json!({"line": 99}));
    }
    edge(db, CLIENT, hub, middle, "STEP", json!({}));
    for (name, rank) in [("zulu", 2), ("alpha", 1), ("ignored", 0)] {
        let leaf = add_node("ThreeLeaf", name, name);
        edge(db, CLIENT, leaf, hub, "FINISH", json!({"rank": rank}));
        if name == "alpha" {
            edge(db, CLIENT, middle, leaf, "PUBLISH", json!({}));
        }
    }
    let fixture = graph.snapshot();
    fixture.stop_query_daemon(Path::new(MORI));

    let ordered = format!("{MATCH} ORDER BY priority, target DESC");
    let window = format!("{ordered} SKIP 1 LIMIT 2");
    let empty = format!("{ordered} LIMIT 0");
    let tied = format!("{MATCH} ORDER BY line LIMIT 3");
    let cases = [
        (MATCH, true),
        (window.as_str(), true),
        (empty.as_str(), true),
        (BOUND_PAIR, true),
        (FALLBACK, false),
        (tied.as_str(), true),
        (SECOND_CLAUSE_ANCHOR, true),
    ];
    graph.compare(&ordered);
    for (source, supported) in cases {
        if supported {
            graph.compare(source);
        }
    }
    let run = |bin: &Path, backend: Option<&str>| {
        fixture.start_query_daemon(bin, backend);
        let query = |args, supported| {
            let before = fixture.rust_query_count();
            let page = fixture.mcp_query_text(bin, args);
            assert_eq!(
                fixture.rust_query_count() - before,
                usize::from(backend.is_none() && supported),
                "{page}"
            );
            page
        };
        let first = query(
            json!({"project":CLIENT,"query":ordered,"format":"json","max_rows":1}),
            true,
        );
        let page: Value = serde_json::from_str(&first).unwrap();
        let cursor = page["next_cursor"].as_str().expect("first page cursor");
        let second = query(
            json!({"project":CLIENT,"query":ordered,"format":"json","max_rows":1,"cursor":cursor}),
            true,
        );
        let mut pages = vec![first, second];
        for (cypher, supported) in cases {
            pages.push(query(
                json!({"project":CLIENT,"query":cypher,"format":"json"}),
                supported,
            ));
        }
        fixture.stop_query_daemon(bin);
        pages
    };
    let rust = run(Path::new(MORI), None);
    assert_eq!(rust, run(Path::new(MORI), Some("c")));
    assert_eq!(rust, run(&Fixture::reference_binary(), Some("c")));

    let page =
        |index: usize| serde_json::from_str::<Value>(&rust[index]).unwrap();
    let alpha = json!(["start", "alpha", "10", "STEP", "1"]);
    let zulu = json!(["start", "zulu", "10", "STEP", "2"]);
    assert_eq!(
        page(0)["columns"],
        json!(["caller", "target", "line", "step_type", "priority"])
    );
    assert_eq!(page(0)["total"], 4);
    assert_eq!(page(0)["total_relation"], "eq");
    assert_eq!(page(0)["rows"], json!([alpha]));
    assert_eq!(page(1)["offset"], 1);
    assert_eq!(page(1)["rows"], json!([alpha]));
    assert_eq!(page(2)["rows"], json!([zulu, alpha, zulu, alpha]));
    assert_eq!(page(3)["rows"], json!([alpha, zulu]));
    assert_eq!(page(4)["rows"], json!([]));
    assert_eq!(page(5)["rows"], json!([["middle", "10"], ["middle", "10"]]));
    assert_eq!(page(6)["rows"], json!([["alpha"]]));
    assert_eq!(page(7)["rows"], json!([zulu, alpha, zulu]));
    assert_eq!(page(8)["rows"], json!([["alpha"], ["alpha"]]));
}

#[test]
fn three_match_default_dispatch_matches_c_at_the_row_ceiling() {
    const MATCH: &str = "MATCH (a:CapStart)-[:CALLS]->(hub:CapHub)
        MATCH (hub)-[:STEP]->(m:CapMiddle)
        MATCH (hub)-[:FINISH]->(leaf:CapLeaf) RETURN leaf.name";
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let tx = db.unchecked_transaction().unwrap();
    let hub = node(&tx, CLIENT, "CapHub", "hub", "cap.hub", "cap.py");
    // The three expansions multiply to 100,000 rows.
    for (label, kind, count) in [
        ("CapStart", "CALLS", 50),
        ("CapMiddle", "STEP", 50),
        ("CapLeaf", "FINISH", 40),
    ] {
        for i in 0..count {
            let qn = format!("{label}.{i}");
            let id = node(&tx, CLIENT, label, "node", &qn, "cap.py");
            let (source, target) = if kind == "CALLS" {
                (id, hub)
            } else {
                (hub, id)
            };
            edge(&tx, CLIENT, source, target, kind, json!({}));
        }
    }
    tx.commit().unwrap();
    let fixture = graph.snapshot();
    let linked_c = graph.snapshot();
    let frozen = graph.snapshot();

    let reference = Fixture::reference_binary();
    let run = |fixture: &Fixture, bin: &Path, backend| {
        fixture.start_query_daemon(bin, backend);
        let answers =
            [(99_999, 0), (100_000, 1)].map(|(limit, expected_status)| {
                let cypher = format!("{MATCH} LIMIT {limit}");
                let before = fixture.rust_query_count();
                let answer = fixture.query_on_daemon(bin, CLIENT, &cypher);
                assert_eq!(
                    fixture.rust_query_count() - before,
                    usize::from(backend.is_none()),
                    "{cypher}"
                );
                assert_eq!(
                    answer.status.code(),
                    Some(expected_status),
                    "{answer:?}"
                );
                (answer.stdout, answer.stderr)
            });
        fixture.stop_query_daemon(bin);
        answers
    };
    let rust = std::thread::scope(|scope| {
        let linked = scope.spawn(|| run(&linked_c, Path::new(MORI), Some("c")));
        let frozen_c = scope.spawn(|| run(&frozen, &reference, Some("c")));
        let rust = run(&fixture, Path::new(MORI), None);
        assert_eq!(rust, linked.join().unwrap());
        assert_eq!(rust, frozen_c.join().unwrap());
        rust
    });
    let page: Value = serde_json::from_slice(&rust[0].0).unwrap();
    assert_eq!(page["total"], 99_999);
    assert_eq!(page["total_relation"], "eq");
    assert!(
        String::from_utf8_lossy(&rust[1].1)
            .contains("result exceeded 100k rows"),
        "{rust:?}"
    );
}

#[test]
fn optional_and_bounded_paths_match_native_query_pages() {
    let graph = GraphFixture::new(CLIENT);
    let db = graph.db();
    let a = node(db, CLIENT, "PathProbe", "a", "path.a", "path.py");
    let b = node(db, CLIENT, "PathProbe", "b", "path.b", "path.py");
    let c = node(db, CLIENT, "PathProbe", "c", "path.c", "path.py");
    edge(db, CLIENT, a, b, "CALLS", json!({}));
    edge(db, CLIENT, b, c, "CALLS", json!({}));

    let cases = [
        (
            "MATCH (a:PathProbe) OPTIONAL MATCH (a)-[r:CALLS]->(b) WHERE b IS NULL RETURN a.name, b.name, r.type ORDER BY a.name",
            0,
            true,
        ),
        (
            "MATCH (a:PathProbe) OPTIONAL MATCH (a)-[:CALLS]->(b) WHERE substring(b.name, 0) = 'b' RETURN a.name ORDER BY a.name",
            0,
            true,
        ),
        (
            "MATCH (a:PathProbe) WITH a.name, a AS item WHERE coalesce(a.name, '') = 'b' RETURN item.name",
            0,
            true,
        ),
        (
            "MATCH (a:PathProbe) OPTIONAL MATCH (a)-[r:CALLS]->(b) RETURN *",
            0,
            false,
        ),
        (
            "MATCH (a)-[r:CALLS]->(b:PathProbe) WHERE b.name = 'b' RETURN *",
            0,
            false,
        ),
        (
            "MATCH (a:PathProbe {name: 'a'})-[:CALLS*1..3]->(b) RETURN b.name",
            0,
            true,
        ),
    ];
    let pages = graph.compare_pages_with_budget(
        &cases,
        &[("CBM_CYPHER_MAX_DEPTH", "1")],
        |budget| budget.path_depth_cap = 1,
    );
    assert_eq!(pages[0]["rows"], json!([["c", "", ""]]));
    assert_eq!(pages[1]["rows"], json!([["a"]]));
    assert_eq!(pages[1]["total"], 1);
    assert_eq!(pages[2]["rows"], json!([["b"]]));
    assert_eq!(pages[5]["rows"], json!([["b"]]));
    assert!(
        pages[5]["warning"]
            .as_str()
            .unwrap()
            .contains("engine ceiling (1)")
    );
}

#[test]
fn unsupported_syntax_and_supported_storage_errors_are_distinct() {
    for query in [
        "MATCH (count)-[:CALLS]->(b) RETURN b.name",
        "MATCH (a)-[:CALLS]->(b) RETURN typo.name",
        "MATCH (a)-[:CALLS]->(b) RETURN a.name MATCH (n)",
    ] {
        assert!(cypher_linear::classify(query).is_err(), "{query}");
    }

    // These queries exercise combinations of separately migrated grammar.
    for query in [
        "MATCH (a)-[r:CALLS]->(b) RETURN r.one, r.two, r.three, r.four, r.five, r.six, r.seven, r.eight, r.nine ORDER BY r.one",
        "MATCH (a {name: '.*'})-[:CALLS*1..2]->(b) RETURN b.name",
        "MATCH (a) WHERE a.name =~ '.*' RETURN collect(a.name)",
    ] {
        assert!(cypher_linear::classify(query).is_ok(), "{query}");
    }

    let fixture = Fixture::new();
    let path = fixture.0.join("missing.db");
    let query = cypher_linear::classify("MATCH (a)-[:CALLS]->(b) RETURN b.name")
        .unwrap();
    let Err(cypher_linear::ExecutionError::Storage(
        rusqlite::Error::SqliteFailure(error, _),
    )) = query.execute(&path, CLIENT)
    else {
        panic!("missing database must be a storage failure");
    };
    assert_eq!(error.code, rusqlite::ErrorCode::CannotOpen);
    assert!(!path.exists(), "execution must not silently create a cache");
}

#[test]
fn graphql_field_extraction_preserves_escaped_schema_text() {
    fn index(backend: Option<&str>) -> (Vec<(String, String)>, String) {
        let fixture = Fixture::new();
        let repo = fixture.0.join("schema");
        fs::create_dir(&repo).expect("create schema repository");
        fs::write(
            repo.join("schema.graphqls"),
            r#"schema { query: Query }
extend schema { mutation: Mutation }
type Query {
  old: [String!]! @deprecated(reason: "Use \"new\"")
  later: Int
}
extend type Query {
  cafe: String @deprecated(reason: "caf\u00e9")
}
"#,
        )
        .expect("write SDL");
        let args = json!({"repo_path": repo, "name": "schema"});
        let mut command = fixture.command(Path::new(MORI));
        if let Some(backend) = backend {
            command.env("MORI_IMPL_GRAPHQL_EXTRACT", backend);
        }
        let output = command
            .env("CBM_PROFILE", "1")
            .env("CBM_LOG_LEVEL", "debug")
            .args(["cli", "--quiet", "index_repository", &args.to_string()])
            .output()
            .expect("index schema");
        assert!(output.status.success(), "{output:?}");
        let response: Value =
            serde_json::from_slice(&output.stdout).expect("index response");
        assert_eq!(response["status"], "indexed", "{response}");
        let db = fixture.db("schema");
        let mut statement = db
            .prepare("SELECT name, properties FROM nodes WHERE label IN ('Field', 'Module') ORDER BY name")
            .expect("select fields");
        let fields = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("read fields")
            .collect::<Result<_, _>>()
            .expect("field rows");
        let mut logs = String::new();
        for entry in
            fs::read_dir(fixture.0.join("cache/logs")).expect("worker logs")
        {
            let entry = entry.expect("worker log");
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".worker-log-")
            {
                logs.push_str(
                    &fs::read_to_string(entry.path()).expect("read log"),
                );
            }
        }
        (fields, logs)
    }

    let (default, default_logs) = index(None);
    let (rust, rust_logs) = index(Some("rust"));
    assert_eq!(rust, default);
    assert_eq!(
        rust.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
        ["cafe", "later", "old", "schema.graphqls"]
    );
    let field_props = |row: usize| -> Value {
        serde_json::from_str(&rust[row].1).expect("field properties")
    };
    let cafe = field_props(0);
    assert_eq!(cafe["return_type"], "String");
    assert_eq!(cafe["deprecated"], "true");
    assert_eq!(cafe["deprecation_reason"], "café");
    let later = field_props(1);
    assert_eq!(later["return_type"], "Int");
    assert!(later.get("deprecated").is_none(), "{later}");
    let old = field_props(2);
    assert_eq!(old["return_type"], "[String!]!");
    assert_eq!(old["deprecated"], "true");
    assert_eq!(old["deprecation_reason"], "Use \"new\"");
    let module: Value =
        serde_json::from_str(&rust[3].1).expect("module properties");
    assert_eq!(module["graphql_schema_defined"], "true");
    assert_eq!(module["graphql_schema_query"], "Query");
    assert_eq!(module["graphql_schema_mutation"], "Mutation");
    for marker in ["extract.graphql_field_spans", "extract.graphql_parse_input"]
    {
        assert!(default_logs.contains(marker), "{default_logs}");
        assert!(rust_logs.contains(marker), "{rust_logs}");
    }
    let roots_marker = "extract.graphql_schema_roots";
    assert!(!default_logs.contains(roots_marker), "{default_logs}");
    assert!(rust_logs.contains(roots_marker), "{rust_logs}");
}
