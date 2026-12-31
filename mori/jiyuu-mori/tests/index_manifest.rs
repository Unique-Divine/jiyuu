//! Compare existing-generation decisions through the CLI and index worker.
#![cfg(all(feature = "c-backend", unix))]

use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod support;

const MORI: &str = env!("CARGO_BIN_EXE_mori");

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let output = Command::new("mktemp")
            .arg("-d")
            .arg(std::env::temp_dir().join("mori-manifest-XXXXXXXX"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        Self(PathBuf::from(OsStr::from_bytes(
            output.stdout.strip_suffix(b"\n").unwrap(),
        )))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct IndexSession {
    bin: PathBuf,
    root: PathBuf,
    seen_logs: HashSet<PathBuf>,
}

impl IndexSession {
    fn new(root: PathBuf) -> Self {
        Self::with_bin(PathBuf::from(MORI), root)
    }

    fn with_bin(bin: PathBuf, root: PathBuf) -> Self {
        let mut dirs = fs::DirBuilder::new();
        dirs.recursive(true).mode(0o700);
        dirs.create(root.join("cache")).unwrap();
        dirs.create(root.join("rt")).unwrap();
        Self {
            bin,
            root,
            seen_logs: HashSet::new(),
        }
    }

    fn command(&self) -> Command {
        self.command_for(&self.bin)
    }

    fn command_for(&self, bin: &Path) -> Command {
        let mut command = Command::new(bin);
        command
            .current_dir("/")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", std::env::var_os("HOME").unwrap_or_default())
            .env("CBM_CACHE_DIR", self.root.join("cache"))
            .env("CBM_RUNTIME_DIR", self.root.join("rt"))
            .env("CBM_PROFILE", "1")
            .env("CBM_LOG_LEVEL", "info");
        command
    }

    fn run_index(&self, repo: &Path) -> Output {
        self.command()
            .args(["cli", "--quiet", "index_repository", "--repo_path"])
            .arg(repo)
            .output()
            .unwrap()
    }

    fn take_worker_logs(&mut self) -> String {
        let mut logs = String::new();
        for entry in fs::read_dir(self.root.join("cache/logs")).unwrap() {
            let entry = entry.unwrap();
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".worker-log-")
                && self.seen_logs.insert(entry.path())
            {
                logs.push_str(&fs::read_to_string(entry.path()).unwrap());
            }
        }
        logs
    }

    fn check_route(&self, logs: &str, outcome: Option<(&str, &str)>) {
        let witnesses: Vec<_> = logs
            .lines()
            .filter(|line| {
                line.contains("msg=pipeline.index_route implementation=rust")
            })
            .collect();
        if let Some((generation, decision)) = outcome {
            assert_eq!(witnesses.len(), 1, "{logs}");
            assert!(
                witnesses[0].contains(&format!(
                    "generation={generation} outcome={decision}"
                )),
                "{logs}"
            );
            eprintln!("{}", witnesses[0]);
        } else {
            assert!(witnesses.is_empty(), "{logs}");
        }
    }

    fn index(
        &mut self,
        repo: &Path,
        step: &Step,
    ) -> (String, String, Vec<String>) {
        let result = self.run_index(repo);
        assert!(result.status.success(), "{result:?}");
        let output: serde_json::Value = serde_json::from_slice(&result.stdout)
            .unwrap_or_else(|error| {
                panic!("index response: {error}: {result:?}")
            });
        assert_eq!(output["status"], "indexed", "{output}");
        let logs = self.take_worker_logs();
        self.check_route(&logs, step.decision);
        let rust_full = matches!(step.decision, None | Some(("staged", "full")));
        assert_eq!(
            logs.contains("msg=pipeline.full_build_driver implementation=rust"),
            rust_full,
            "{logs}"
        );
        assert!(
            logs.contains(
                "msg=pipeline.source_publish implementation=rust staged_rc=0"
            ),
            "{logs}"
        );
        assert!(logs.contains(step.log), "{logs}");
        let fts_mode = match step.decision {
            None | Some(("staged", "full")) => Some("full"),
            Some(("staged", "closure")) => Some("closure"),
            _ => None,
        };
        let mut staged = logs.lines().filter(|line| {
            line.contains("msg=pipeline.stage_publish implementation=rust")
        });
        if let Some(kind) = fts_mode.map(|mode| {
            if mode == "full" {
                "kind=dump"
            } else {
                "kind=patched"
            }
        }) {
            assert!(
                staged.next().is_some_and(|line| line.contains(kind)),
                "{logs}"
            );
        }
        assert!(staged.next().is_none(), "{logs}");
        let fts_witness = "msg=store.fts_rebuild implementation=rust";
        let fts_witnesses: Vec<_> = logs
            .lines()
            .filter(|line| line.contains(fts_witness))
            .collect();
        assert_eq!(
            fts_witnesses.len(),
            usize::from(fts_mode.is_some()),
            "{logs}"
        );
        if let Some(mode) = fts_mode {
            assert!(
                fts_witnesses[0].contains(&format!("{fts_witness} mode={mode}")),
                "{logs}"
            );
        }
        let importance_pass = match step.decision {
            None | Some(("staged", "full")) => Some("pass.importance"),
            Some(("staged", "closure")) => Some("pass.importance_store"),
            _ => None,
        };
        if let Some(pass) = importance_pass {
            assert!(
                logs.lines().any(|line| {
                    line.contains(&format!("msg={pass} "))
                        && line.contains("implementation=rust")
                }),
                "{logs}"
            );
        }
        let used_rust = logs
            .contains("msg=incremental.manifest_compare implementation=rust");
        assert_eq!(used_rust, step.decision.is_some(), "{logs}");

        let name = output["project"].as_str().unwrap();
        let (generation, routes) = self.state(name);
        (name.to_owned(), generation, routes)
    }

    fn db_path(&self, name: &str) -> PathBuf {
        self.root.join("cache").join(format!("{name}.db"))
    }

    fn state(&self, name: &str) -> (String, Vec<String>) {
        Self::state_at(&self.db_path(name))
    }

    fn state_at(path: &Path) -> (String, Vec<String>) {
        let db =
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let generation: String = db
            .query_row(
                "SELECT (SELECT v FROM store_meta WHERE k='db_uid') || ':' ||
                    (SELECT v FROM store_meta WHERE k='mutation_gen')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let routes = db
            .prepare("SELECT name FROM nodes WHERE label='Route' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        (generation, routes)
    }

    fn graph(&self, name: &str) -> String {
        self.graph_at(&self.db_path(name))
    }

    fn graph_at(&self, path: &Path) -> String {
        // The C reference has no export command, so mori reads both databases.
        let output = self
            .command_for(Path::new(MORI))
            .args([
                "dev",
                "export",
                "--tables",
                "nodes,edges,file_hashes",
                "--db",
            ])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn fts(&self, name: &str, terms: [&str; 2]) -> FtsContents {
        let connection = Connection::open_with_flags(
            self.db_path(name),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        connection
            .execute_batch("CREATE VIRTUAL TABLE temp.vocabulary USING fts5vocab(main, nodes_fts, instance)")
            .unwrap();
        let raw_terms = connection
            .prepare("SELECT term, count(DISTINCT doc), count(*) FROM vocabulary GROUP BY term ORDER BY term")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let tokens = connection
            .prepare(
                "SELECT json_array(v.term, n.qualified_name, v.col, v.offset)
                 FROM vocabulary v JOIN nodes n ON n.id=v.doc ORDER BY 1",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut search = connection
            .prepare(
                "SELECT n.qualified_name, bm25(nodes_fts) AS rank
                 FROM nodes_fts JOIN nodes n ON n.id=nodes_fts.rowid
                 WHERE nodes_fts MATCH ?1 ORDER BY rank, n.qualified_name",
            )
            .unwrap();
        let rankings = terms.map(|term| {
            search
                .query_map([term], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        });
        FtsContents {
            raw_terms,
            tokens,
            rankings,
        }
    }

    fn check_adr_failure(&mut self, repo: &Path, name: &str) {
        let db_path = self.db_path(name);
        let adr_path = db_path.with_extension("db.adr.db");
        let saved_sidecar = adr_path.with_extension("saved");
        let had_sidecar = adr_path.exists();
        if had_sidecar {
            fs::rename(&adr_path, &saved_sidecar).unwrap();
        }
        fs::create_dir(&adr_path).unwrap();
        let before = self.state(name);
        let before_graph = fs::read(&db_path).unwrap();
        let failed = self.run_index(repo);
        fs::remove_dir(&adr_path).unwrap();
        if had_sidecar {
            fs::rename(&saved_sidecar, &adr_path).unwrap();
        }

        let response = index_reply(&failed);
        assert_eq!(
            response["status"], "aborted_previous_preserved",
            "{failed:?}"
        );
        let logs = self.take_worker_logs();
        self.check_route(&logs, Some(("staged", "full")));
        assert!(logs.contains("reason=adr_migrate_failed"), "{logs}");
        assert!(!logs.contains("msg=pipeline.full_build_driver"), "{logs}");
        assert!(!logs.contains("msg=pipeline.stage_publish"), "{logs}");
        assert!(
            logs.contains(
                "msg=pipeline.source_publish implementation=rust staged_rc=-2"
            ),
            "{logs}"
        );
        assert_eq!(self.state(name), before);
        assert!(
            fs::read(&db_path).unwrap() == before_graph,
            "serving DB bytes changed"
        );
        eprintln!(
            "The route kept the serving generation after ADR migration failed"
        );
    }
}

/// Find the index status in either stream. Failures reply on stderr.
fn index_reply(output: &Output) -> serde_json::Value {
    [output.stdout.as_slice(), output.stderr.as_slice()]
        .into_iter()
        .flat_map(|stream| stream.split(|&byte| byte == b'\n'))
        .filter_map(|line| {
            serde_json::from_slice::<serde_json::Value>(line).ok()
        })
        .find(|reply| reply["status"].is_string())
        .unwrap_or_else(|| panic!("missing index response: {output:?}"))
}

impl Drop for IndexSession {
    fn drop(&mut self) {
        let _ = self.command().args(["daemon", "stop"]).output();
    }
}

#[derive(Debug, PartialEq)]
struct FtsContents {
    raw_terms: Vec<(String, i64, i64)>,
    tokens: Vec<String>,
    rankings: [Vec<(String, f64)>; 2],
}

#[derive(Clone, Copy)]
struct Step {
    edit: Option<(&'static str, &'static str)>,
    log: &'static str,
    decision: Option<(&'static str, &'static str)>,
    publishes: bool,
    route_count: usize,
}

#[test]
fn rust_routing_matches_clean_rebuilds_and_preserves_generation() {
    let fixture = Fixture::new();
    let repo = fixture.0.join("source");
    fs::create_dir_all(repo.join("server")).unwrap();
    let initial_schema = "type Query { value: Int }\n";
    for (path, contents) in [
        (
            "gqlgen.yml",
            "schema:\n  - schema.graphqls\nresolver:\n  layout: follow-schema\n  dir: server\n",
        ),
        ("schema.graphqls", initial_schema),
        (
            "server/handler.go",
            "package server\ntype queryResolver struct{}\nfunc (q *queryResolver) Value() int { return 1 }\n",
        ),
        ("op.graphql", "query Operation { value }\n"),
        (
            "README.md",
            "# Guide\n\nThe retention ledger remains readable.\n",
        ),
    ] {
        fs::write(repo.join(path), contents).unwrap();
    }
    let fresh = Step {
        edit: None,
        log: "msg=pipeline.route path=full",
        decision: None,
        publishes: true,
        route_count: 1,
    };
    let steps = [
        fresh,
        Step {
            edit: None,
            log: "msg=incremental.noop reason=semantic_manifest_equal",
            decision: Some(("live", "noop")),
            publishes: false,
            route_count: 1,
        },
        Step {
            edit: Some(("op.graphql", "query OperationRenamed { value }\n")),
            log: "msg=incremental.route route=closure_repair",
            decision: Some(("staged", "closure")),
            publishes: true,
            route_count: 1,
        },
        Step {
            edit: Some((
                "schema.graphqls",
                "type Query { value: Int another: Int }\n",
            )),
            log: "msg=incremental.force_full",
            decision: Some(("staged", "full")),
            publishes: true,
            route_count: 2,
        },
    ];

    let mut session = IndexSession::new(fixture.0.join("candidate"));
    let mut previous_generation = String::new();
    let mut project: Option<String> = None;
    let terms = ["name:value", "body:retention"];
    for (i, step) in steps.into_iter().enumerate() {
        if let Some((path, content)) = step.edit {
            fs::write(repo.join(path), content).unwrap();
        }
        if step.decision == Some(("staged", "full")) {
            session.check_adr_failure(&repo, project.as_deref().unwrap());
        }
        let (name, generation, routes) = session.index(&repo, &step);
        assert_eq!(generation != previous_generation, step.publishes);
        assert_eq!(routes.len(), step.route_count);

        let mut clean =
            IndexSession::new(fixture.0.join(format!("clean-route-{i}")));
        let (clean_name, clean_generation, _) = clean.index(&repo, &fresh);
        assert_eq!(clean_name, name);
        let fts = session.fts(&name, terms);
        assert!(!fts.tokens.is_empty());
        assert!(fts.rankings.iter().all(|rows| !rows.is_empty()));
        assert_eq!(fts, clean.fts(&name, terms));
        assert_eq!(session.graph(&name), clean.graph(&name));
        if step.decision == Some(("staged", "closure")) {
            let (_, clean_after_noop, _) = clean.index(&repo, &steps[1]);
            assert_eq!(clean_after_noop, clean_generation);
        }
        project = Some(name);
        previous_generation = generation;
    }

    fs::write(
        repo.join("schema.graphqls"),
        "type Query { value: Int another: Int latest: Int }\n",
    )
    .unwrap();
    let (name, next_generation, next_routes) = session.index(&repo, &steps[3]);
    assert_ne!(next_generation, previous_generation);
    assert_eq!(next_routes.len(), 3);
    let mut clean = IndexSession::new(fixture.0.join("clean-latest"));
    let (clean_name, _, _) = clean.index(&repo, &fresh);
    assert_eq!(clean_name, name);
    assert_eq!(session.graph(&name), clean.graph(&name));
}

/// What one index attempt did to the published database.
#[derive(Debug, PartialEq)]
struct Attempt {
    project: String,
    status: String,
    route: Option<&'static str>,
    generation: Option<String>,
    republished: bool,
    graph: Option<String>,
    /// Names beside the database, which include any stage left behind.
    files: Vec<String>,
}

impl IndexSession {
    fn attempt(&mut self, repo: &Path) -> (Attempt, String) {
        let databases = |session: &Self| -> Vec<(PathBuf, Vec<u8>)> {
            fs::read_dir(session.root.join("cache"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.is_file())
                .map(|path| (path.clone(), fs::read(path).unwrap()))
                .collect()
        };
        let before = databases(self);
        let output = self.run_index(repo);
        let reply = index_reply(&output);
        let project = reply["project"].as_str().unwrap().to_owned();
        let logs = self.take_worker_logs();
        let route = [
            ("msg=incremental.noop", "noop"),
            ("msg=incremental.route route=closure_repair", "closure"),
            ("msg=pipeline.route path=full", "full"),
        ]
        .into_iter()
        .find_map(|(witness, route)| logs.contains(witness).then_some(route));
        let database = self.db_path(&project);
        // Read a copy. SQLite cannot open the database while a fault blocks
        // its WAL, and a published generation has no WAL of its own.
        let copy = self.root.join("published.db");
        let exists = database.exists();
        if exists {
            let wal = self.root.join(format!("cache/{project}.db-wal"));
            assert!(!wal.is_file());
            fs::copy(&database, &copy).unwrap();
        }
        let mut files: Vec<_> = fs::read_dir(self.root.join("cache"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with(&project))
            .collect();
        files.sort_unstable();
        let attempt = Attempt {
            status: reply["status"].as_str().unwrap().to_owned(),
            route,
            // The database ID is random. The counter after it is comparable.
            generation: exists.then(|| {
                Self::state_at(&copy)
                    .0
                    .split_once(':')
                    .unwrap()
                    .1
                    .to_owned()
            }),
            republished: exists
                && !before
                    .contains(&(database.clone(), fs::read(&database).unwrap())),
            graph: exists.then(|| self.graph_at(&copy)),
            files,
            project,
        };
        (attempt, logs)
    }
}

/// Drive the pinned C build and this build through the same source edits.
#[test]
fn staged_writes_and_failed_retries_match_c() {
    let reference = support::c_reference_bin()
        .expect("set MORI_C_REFERENCE_BIN or run just check-linked");
    eprintln!(
        "C reference sha256={:x}",
        Sha256::digest(fs::read(&reference).unwrap())
    );
    let fixture = Fixture::new();
    let repo = fixture.0.join("source");
    fs::create_dir(&repo).unwrap();
    let write =
        |path: &str, text: &str| fs::write(repo.join(path), text).unwrap();
    // The standalone C reference registers no GraphQL route planner, so it
    // emits no Route for a root type. This schema defines none.
    write("schema.graphqls", "type Item { value: Int }\n");
    write("op.graphql", "query Operation { value }\n");
    write("arith.py", "def add(a, b):\n    return a + b\n");
    write(
        "stats.py",
        "from arith import add\n\ndef total(a, b):\n    return add(a, b)\n",
    );

    let mut rust = IndexSession::new(fixture.0.join("rust"));
    let mut c = IndexSession::with_bin(reference, fixture.0.join("c"));
    let caches = [&rust, &c].map(|session| session.root.join("cache"));
    let mut compare = |step: &str| {
        let (attempt, logs) = rust.attempt(&repo);
        assert!(
            attempt.route != Some("full")
                || logs.contains(
                    "msg=pipeline.full_build_driver implementation=rust"
                ),
            "{step}: {logs}"
        );
        let (expected, c_logs) = c.attempt(&repo);
        assert!(!c_logs.contains("implementation=rust"), "{step}: {c_logs}");
        assert_eq!(attempt, expected, "{step}\nRust: {logs}\nC: {c_logs}");
        eprintln!(
            "{step}: status={} route={:?} generation={:?} republished={} rows={}",
            attempt.status,
            attempt.route,
            attempt.generation,
            attempt.republished,
            attempt
                .graph
                .as_ref()
                .map_or(0, |graph| graph.lines().count()),
        );
        (attempt, logs)
    };
    let indexed = |attempt: &Attempt, route: &str| {
        assert_eq!((&*attempt.status, attempt.route), ("indexed", Some(route)));
    };

    // A project config that is not a regular file fails staged preparation.
    let config = repo.join(".codebase-memory.json");
    fs::create_dir(&config).unwrap();
    let (first_failure, _) = compare("config failure before any generation");
    assert_ne!(first_failure.status, "indexed");
    assert_eq!((first_failure.graph, first_failure.files), (None, vec![]));

    fs::remove_dir(&config).unwrap();
    let (full, _) = compare("full write on retry");
    indexed(&full, "full");
    let (noop, _) = compare("unchanged input");
    indexed(&noop, "noop");
    assert!(!noop.republished);

    write("op.graphql", "query OperationRenamed { value }\n");
    let (mut live, _) = compare("changed file");
    indexed(&live, "closure");
    assert_ne!(live.graph, noop.graph);

    // Each fault stops a later point of the full write that replaces `live`.
    let sidecar = |tail: &str| {
        caches
            .clone()
            .map(|cache| cache.join(format!("{}.db{tail}", live.project)))
    };
    let faults = [
        ("config", [config.clone(), config.clone()], "", None),
        (
            "ADR migration",
            sidecar(".adr.db"),
            "reason=adr_migrate_failed",
            None,
        ),
        (
            // The replacement is built and sealed before publication sees
            // that it cannot preserve the destination's sidecars.
            "publication",
            sidecar("-wal"),
            "reason=backup_failed_sidecars_preserved",
            Some("full"),
        ),
    ];
    for (i, (fault, blocked, witness, route)) in faults.into_iter().enumerate() {
        write(
            "schema.graphqls",
            &format!("type Item {{ value: Int another{i}: Int }}\n"),
        );
        let mut saved = Vec::new();
        for path in &blocked {
            if path.is_file() {
                saved.push((path, fs::read(path).unwrap()));
                fs::remove_file(path).unwrap();
            }
            if !path.exists() {
                fs::create_dir(path).unwrap();
                fs::write(path.join("occupied"), "").unwrap();
            }
        }
        let (failed, logs) = compare(&format!("{fault} failure"));
        assert!(logs.contains(witness), "{fault}: {logs}");
        assert_eq!(failed.route, route, "{fault}");
        assert_ne!(failed.status, "indexed", "{fault}");
        assert!(!failed.republished, "{fault}");
        assert_eq!(failed.generation, live.generation, "{fault}");
        assert_eq!(failed.graph, live.graph, "{fault}");
        assert!(
            !failed.files.iter().any(|name| name.contains(".stage.")),
            "{fault}: {:?}",
            failed.files
        );
        for path in &blocked {
            if path.exists() {
                fs::remove_dir_all(path).unwrap();
            }
        }
        for (path, contents) in saved {
            fs::write(path, contents).unwrap();
        }

        let (retried, _) = compare(&format!("retry after {fault} failure"));
        indexed(&retried, "full");
        assert_ne!(retried.graph, live.graph, "{fault}");
        live = retried;
    }
    let (settled, _) = compare("unchanged input after the retries");
    indexed(&settled, "noop");
    assert!(!settled.republished);
    assert_eq!(settled.graph, live.graph);
}

/// Leave stage files beside both builds' databases and compare what survives.
#[test]
fn orphaned_stage_sweeps_match_c() {
    let fixture = Fixture::new();
    let repo = fixture.0.join("source");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("part.py"), "def part():\n    return 1\n").unwrap();

    let dead = [
        "other.db.stage.aB3xyZ",
        "other.db.stage.aB3xyZ-wal",
        "other.db.stage.aB3xyZ-shm",
        "other.db.stage.aB3xyZ-journal",
        "other.db.stage.aB3xyZ.lock",
        "unlocked.db.stage.aaaaaa",
        "sidecar.db.stage.bbbbbb-wal",
    ];
    let kept = [
        "live.db.stage.cccccc",
        "live.db.stage.cccccc-wal",
        "live.db.stage.cccccc.lock",
        "other.db.corrupt",
        "other.db.stage.aB3xy",
        "other.db.stage.aB3xyZ0",
        "other.db.stage.aB3x_Z",
        "other.db.stage.aB3xyZ.bak",
        "x.stage.y.db.stage.aB3xyZ",
    ];
    let mut run = |bin: PathBuf, side: &str| {
        let mut session = IndexSession::with_bin(bin, fixture.0.join(side));
        let cache = session.root.join("cache");
        for name in dead.iter().chain(&kept) {
            fs::write(cache.join(name), name).unwrap();
        }
        let lock =
            fs::File::open(cache.join("live.db.stage.cccccc.lock")).unwrap();
        lock.try_lock().unwrap();
        let (attempt, logs) = session.attempt(&repo);
        for name in kept {
            assert_eq!(
                fs::read_to_string(cache.join(name)).unwrap(),
                name,
                "{side}"
            );
        }
        for name in dead {
            assert!(!cache.join(name).exists(), "{side}: {name}");
        }
        let mut reports: Vec<_> = logs
            .lines()
            .filter_map(|line| line.split_once("msg=pipeline.stage "))
            .map(|(_, report)| report.replace(cache.to_str().unwrap(), "CACHE"))
            .collect();
        reports.sort_unstable();
        (attempt, reports)
    };
    let rust = run(PathBuf::from(MORI), "rust");
    assert_eq!(rust.0.status, "indexed");
    assert_eq!(rust.1.len(), 4, "{:?}", rust.1);
    let reference = support::c_reference_bin()
        .expect("set MORI_C_REFERENCE_BIN or run just check-linked");
    assert_eq!(rust, run(reference, "c"));
}

#[test]
fn repeated_closure_publications_refresh_fts_from_live_nodes() {
    let fixture = Fixture::new();
    let repo = fixture.0.join("source");
    fs::create_dir_all(repo.join("lib")).unwrap();
    fs::create_dir_all(repo.join("docs")).unwrap();
    fs::write(
        repo.join("lib/math.ts"),
        r#"export function add(a: number, b: number): number { return a + b }
export function sum(xs: number[]): number { return xs.reduce(add, 0) }
"#,
    )
    .unwrap();
    fs::write(
        repo.join("lib/stats.test.ts"),
        "import { mean } from './stats';
test('mean', () => { expect(mean([1, 2, 3])).toBe(2) })
",
    )
    .unwrap();
    fs::write(
        repo.join("docs/guide.md"),
        "# Guide

## Stats

Use `mean` from `lib/stats.ts`.

## Math

`sum` folds with `add`.
",
    )
    .unwrap();
    let original = r#"import { sum } from "./math"
export function mean(xs: number[]): number {
  return xs.length ? sum(xs) / xs.length : 0
}
export class Summary {
  constructor(private xs: number[]) {}
  mean(): number { return mean(this.xs) }
}
function total(xs: number[]): number { return sum(xs) }
"#;
    let edited =
        original.replace("sum(xs) / xs.length", "total(xs) / xs.length");
    let path = repo.join("lib/stats.ts");
    fs::write(&path, original).unwrap();

    let run = |session: &mut IndexSession| {
        let output = session.run_index(&repo);
        assert!(output.status.success(), "{output:?}");
        let reply: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["status"], "indexed", "{reply}");
        (
            reply["project"].as_str().unwrap().to_owned(),
            session.take_worker_logs(),
        )
    };
    let mut warm = IndexSession::new(fixture.0.join("warm"));
    let (project, _) = run(&mut warm);
    let terms = ["docs", "guide"];

    for (i, source) in [edited.as_str(), original].into_iter().enumerate() {
        fs::write(&path, source).unwrap();
        let (_, logs) = run(&mut warm);
        assert!(
            logs.contains("msg=incremental.route route=closure_repair"),
            "{logs}"
        );
        assert_eq!(
            logs.matches(
                "msg=store.fts_rebuild implementation=rust mode=closure"
            )
            .count(),
            1,
            "{logs}"
        );

        let mut clean = IndexSession::new(fixture.0.join(format!("clean-{i}")));
        let (clean_project, _) = run(&mut clean);
        assert_eq!(project, clean_project);
        let expected = clean.fts(&project, terms);
        assert!(expected.rankings.iter().all(|rows| !rows.is_empty()));
        assert_eq!(warm.fts(&project, terms), expected);

        let (_, logs) = run(&mut warm);
        assert!(
            logs.contains("msg=incremental.noop reason=semantic_manifest_equal"),
            "{logs}"
        );
        assert!(!logs.contains("msg=store.fts_rebuild"), "{logs}");
        assert_eq!(warm.fts(&project, terms), expected);
    }

    let db_path = warm.db_path(&project);
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch("DROP TABLE nodes_fts_config").unwrap();
    drop(db);
    let previous_generation = warm.state(&project);
    let previous_db = fs::read(&db_path).unwrap();
    fs::write(&path, &edited).unwrap();
    let failed = warm.run_index(&repo);
    let response = index_reply(&failed);
    assert_eq!(response["status"], "persist_failed", "{failed:?}");
    let logs = warm.take_worker_logs();
    assert!(
        logs.contains("msg=incremental.route route=closure_repair"),
        "{logs}"
    );
    assert!(
        logs.lines().any(|line| {
            line.contains("msg=publish.fts_failed")
                && line.contains("phase=refresh")
                && line.contains("vtable_constructor_failed:_nodes_fts")
        }),
        "{logs}"
    );
    assert_eq!(warm.state(&project), previous_generation);
    assert!(
        fs::read(&db_path).unwrap() == previous_db,
        "serving DB bytes changed"
    );
}

#[test]
fn semantic_edges_match_across_checkout_roots() {
    let fixture = Fixture::new();
    let left = fixture.0.join("encode.packet-payload-prefix");
    let right = fixture.0.join("random.zebras-hunting-meadows");
    fs::create_dir(&left).unwrap();
    fs::write(
        left.join("codec.py"),
        r#"def encode_packet(payload, prefix):
    return prefix + payload.strip().encode()

def decode_packet(payload, prefix):
    return payload.decode().removeprefix(prefix).strip()

def encode_frame(payload, prefix):
    return prefix + payload.strip().encode()

def decode_frame(payload, prefix):
    return payload.decode().removeprefix(prefix).strip()

def compile_query(table, clause):
    return table.lower() + clause.strip()

def parse_query(table, clause):
    return table.lower() + clause.strip()

def load_marker(path, label):
    return path.read_text().split(label)

def read_marker(path, label):
    return path.read_text().split(label)
"#,
    )
    .unwrap();
    let git = |repo: &Path, args: &[&str]| {
        let output = Command::new("git")
            .current_dir(repo)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &fixture.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    git(&left, &["init", "-q"]);
    git(&left, &["add", "codec.py"]);
    git(
        &left,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-qm",
            "Semantic fixture",
        ],
    );
    git(
        &left,
        &["clone", "-q", ".", "../random.zebras-hunting-meadows"],
    );
    assert_eq!(
        git(&left, &["rev-parse", "HEAD"]),
        git(&right, &["rev-parse", "HEAD"])
    );

    let session = IndexSession::new(fixture.0.join("index"));
    let index = |repo: &Path| {
        let result = session
            .command()
            .env("HOME", &fixture.0)
            .env("CBM_SEMANTIC_THRESHOLD", "0.23")
            .args([
                "cli",
                "--quiet",
                "index_repository",
                "--mode",
                "moderate",
                "--repo_path",
            ])
            .arg(repo)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let reply: serde_json::Value =
            serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(reply["status"], "indexed", "{reply}");
        let project = reply["project"].as_str().unwrap();
        let db = Connection::open_with_flags(
            session.db_path(project),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let prefix = format!("{project}.");
        let local = |name: String| {
            name.strip_prefix(&prefix).unwrap_or(&name).to_owned()
        };
        let mut rows = db
            .prepare(
                "SELECT src.qualified_name, dst.qualified_name, edge.properties
                 FROM edges edge
                 JOIN nodes src ON src.id = edge.source_id
                 JOIN nodes dst ON dst.id = edge.target_id
                 WHERE edge.type = 'SEMANTICALLY_RELATED'",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    local(row.get(0)?),
                    local(row.get(1)?),
                    row.get::<_, String>(2)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(rows.iter().any(|(src, dst, _)| {
            src.starts_with("codec.") && dst.starts_with("codec.")
        }));
        rows.sort_unstable();
        (project.to_owned(), rows)
    };
    let (left_project, left_edges) = index(&left);
    let (right_project, right_edges) = index(&right);
    assert_ne!(left_project, right_project);
    assert_eq!(left_edges, right_edges);
}
