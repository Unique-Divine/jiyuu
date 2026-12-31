//! A shared index in a clone at another path, whose project has another name.

use super::{
    index_tools_test::{docs, project},
    *,
};
use rusqlite::{Connection, types::Value as Cell};
use std::{path::PathBuf, process::Command};

const CONTENT: [&str; 11] = [
    "SELECT name,root_path FROM projects",
    "SELECT project,label,name,qualified_name,file_path,start_line,end_line,properties FROM nodes",
    "SELECT e.project,e.type,s.qualified_name,t.qualified_name,e.properties FROM edges e \
     JOIN nodes s ON s.id=e.source_id JOIN nodes t ON t.id=e.target_id",
    "SELECT v.project,n.qualified_name,v.vector FROM node_vectors v JOIN nodes n ON n.id=v.node_id",
    "SELECT project,token,vector,idf FROM token_vectors",
    "SELECT project,rel_path,sha256 FROM file_hashes",
    "SELECT project,rel_path,surface_sha,defs_json FROM lsp_surface",
    "SELECT project,rel_path,kind,detail FROM index_coverage",
    "SELECT project,candidate,rel_path FROM index_unresolved_candidates",
    "SELECT project,section_qn,target_qn,rank FROM doc_link_candidates",
    "SELECT n.qualified_name FROM nodes_fts f JOIN nodes n ON n.id=f.rowid WHERE nodes_fts MATCH 'charge'",
];

fn git(at: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(at)
        .args(["-c", "user.name=a", "-c", "user.email=a@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(arguments)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Two places for one project, and the server that indexes both.
struct Team<'a> {
    server: Server,
    cache: &'a Path,
    alice: PathBuf,
    bob: PathBuf,
}

impl Team<'_> {
    fn index(&self, at: &Path, more: &[(&str, Value)]) -> Value {
        let mut args = json!({"repo_path":at,"mode":"full"});
        for (key, value) in more {
            args[*key] = value.clone();
        }
        let reply = self.server.call("index_repository", args);
        let result = inner(&reply);
        assert_eq!(result["status"], "indexed", "{reply}");
        result
    }

    fn database(&self, name: &str) -> PathBuf {
        self.cache.join(format!("{name}.db"))
    }

    fn content(&self, name: &str) -> Vec<Vec<String>> {
        let db = Connection::open(self.database(name)).unwrap();
        CONTENT
            .iter()
            .map(|sql| {
                let mut query = db.prepare(sql).unwrap();
                let width = query.column_count();
                let mut rows: Vec<_> = query
                    .query_map([], |row| {
                        (0..width)
                            .map(|at| row.get::<_, Cell>(at))
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })
                    .unwrap()
                    .map(|row| format!("{:?}", row.unwrap()))
                    .collect();
                rows.sort();
                rows
            })
            .collect()
    }

    /// Every stored value that names Alice's project or folder. This walks the
    /// schema, so that a new table cannot be forgotten.
    fn traces_of_alice(&self, name: &str) -> Vec<String> {
        let db = Connection::open(self.database(name)).unwrap();
        let texts = |sql: &str| -> Vec<String> {
            let mut query = db.prepare(sql).unwrap();
            let rows = query.query_map([], |row| row.get(0)).unwrap();
            rows.map(Result::unwrap).collect()
        };
        let own = project(&self.alice);
        let mut found = Vec::new();
        // The search table keeps words only. Its own tables hold no text.
        let tables = texts(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'nodes\\_fts%' ESCAPE '\\'",
        );
        assert!(tables.len() > 15, "{tables:?}");
        for table in tables {
            for column in
                texts(&format!("SELECT name FROM pragma_table_info('{table}')"))
            {
                for alice in [own.as_str(), self.alice.to_str().unwrap()] {
                    found.extend(
                        texts(&format!(
                            "SELECT CAST(\"{column}\" AS TEXT) FROM \"{table}\" WHERE instr(\"{column}\", '{alice}')"
                        ))
                        .into_iter()
                        .map(|value| format!("{table}.{column}: {value}")),
                    );
                }
            }
        }
        found.extend(
            texts(&format!(
                "SELECT n.qualified_name FROM nodes_fts f JOIN nodes n ON n.id=f.rowid WHERE nodes_fts MATCH '\"{own}\"'"
            ))
            .into_iter()
            .map(|value| format!("nodes_fts: {value}")),
        );
        found.sort();
        found
    }

    /// Index Bob's clone, which has the shared index, and compare it with one
    /// that Mori builds without. Every difference is reported, not the first.
    fn index_like_a_fresh_one(&self, route: &str) {
        let name = project(&self.bob);
        let result = self.index(&self.bob, &[]);
        let (shared, traces) =
            (self.content(&name), self.traces_of_alice(&name));
        for end in ["db", "db-wal", "db-shm"] {
            let _ = fs::remove_file(self.database(&name).with_extension(end));
        }
        // Mori also records the folder itself, so only the index goes.
        fs::remove_file(self.bob.join(".codebase-memory/graph.db.zst")).unwrap();
        let fresh = self.index(&self.bob, &[]);
        let mut problems = Vec::new();
        for (what, got, wanted) in [
            ("project", &result["project"], json!(name)),
            ("route", &result["route"], json!(route)),
            (
                "adr_present",
                &result["adr_present"],
                json!(route == "repair"),
            ),
            ("fresh route", &fresh["route"], json!("full")),
        ] {
            if *got != wanted {
                problems.push(format!("{what}: {got}, not {wanted}"));
            }
        }
        for ((shared, fresh), sql) in
            shared.iter().zip(self.content(&name)).zip(CONTENT)
        {
            if fresh.is_empty() {
                problems.push(format!("nothing to compare: {sql}"));
            }
            problems.extend(differences(sql, shared, &fresh));
        }
        // Only the text of the program still names Alice's project.
        let fresh = self.traces_of_alice(&name);
        if fresh.is_empty() {
            problems.push("the program does not name Alice's project".into());
        }
        problems.extend(differences("traces of Alice", &traces, &fresh));
        assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    }
}

fn differences(what: &str, shared: &[String], fresh: &[String]) -> Vec<String> {
    let only = |side: &str, these: &[String], those: &[String]| {
        these
            .iter()
            .filter(|row| !those.contains(row))
            .map(|row| format!("{what}: {side} only: {row}"))
            .collect::<Vec<_>>()
    };
    let mut found = only("shared", shared, fresh);
    found.extend(only("fresh", fresh, shared));
    if found.is_empty() && shared != fresh {
        found.push(format!("{what}: a row is stored more often on one side"));
    }
    found
}

/// Alice shares an index. Bob clones the project to another path.
fn shared(name: Option<&str>, run: impl FnOnce(&Team<'_>)) {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |cache| {
        let (one, two) = (TempDir::new(), TempDir::new());
        let team = Team {
            server: Server::new(),
            cache,
            alice: one.0.join("shop"),
            bob: two.0.join("work/my-shop"),
        };
        let own = project(&team.alice);
        let files = [
            // The text of a program can hold the project's name as well.
            ("app/pay.py", format!("import app.rates\n\n\nclass Account:\n    \"\"\"{own}.app and app.pay are no names here.\"\"\"\n\n    def charge(self, amount):\n        return app.rates.fee(amount, \"{own}.app\")\n\n\nclass Shop(Account):\n    def sell(self):\n        self.missing()\n        return self.charge(2)\n")),
            ("app/rates.py", "def fee(amount, note):\n    return len(note) + amount\n".to_owned()),
            ("web/cart.ts", "export class Cart {\n  total: number = 0;\n  add(price: number): Cart { this.total += price; return this; }\n}\nexport function fill(cart: Cart) { return cart.add(1).add(2); }\n".to_owned()),
        ];
        for (file, text) in files {
            let file = team.alice.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        docs(&team.alice);
        git(&team.alice, &["init", "-q", "-b", "main"]);
        git(&team.alice, &["add", "-A"]);
        git(&team.alice, &["commit", "-qm", "first"]);
        let mut args = vec![("persistence", json!(true))];
        args.extend(name.map(|name| ("name", json!(name))));
        // The record is part of the export, so it is written in between.
        team.index(&team.alice, &args);
        let stored = name.unwrap_or(&own);
        assert!(
            team.server
                .call(
                    "manage_adr",
                    json!({"project":stored,"mode":"update","content":"## PURPOSE\nSell things.\n"}),
                )
                .contains("updated")
        );
        team.index(&team.alice, &args);
        git(&team.alice, &["add", "-A", "-f"]);
        git(&team.alice, &["commit", "-qm", "share the index"]);
        fs::create_dir_all(team.bob.parent().unwrap()).unwrap();
        let (from, to) = (team.alice.to_str(), team.bob.to_str());
        git(&team.alice, &["clone", "-q", from.unwrap(), to.unwrap()]);
        run(&team);
    });
}

#[test]
fn clone_at_another_path_reuses_the_index() {
    shared(None, |team| team.index_like_a_fresh_one("repair"));
}

#[test]
fn changed_file_in_a_clone_is_read_again() {
    shared(None, |team| {
        fs::write(
            team.bob.join("app/rates.py"),
            "def fee(amount, note):\n    return 3 * amount\n",
        )
        .unwrap();
        team.index_like_a_fresh_one("repair");
    });
}

/// A killed import leaves the log of its temporary file. SQLite would apply it
/// to the file of the next import, because both have the same name.
#[test]
fn log_of_a_killed_import_does_not_reach_the_next_one() {
    shared(None, |team| {
        let next = team.database(&project(&team.bob));
        let file = |end: &str| {
            PathBuf::from(format!("{}.import_tmp{end}", next.display()))
        };
        fs::copy(team.database(&project(&team.alice)), file("")).unwrap();
        let killed = Connection::open(file("")).unwrap();
        killed.pragma_update(None, "journal_mode", "WAL").unwrap();
        killed.execute("UPDATE nodes SET name = 'old'", []).unwrap();
        let log = fs::read(file("-wal")).unwrap();
        assert!(!log.is_empty());
        drop(killed);
        fs::write(file("-wal"), log).unwrap();
        team.index_like_a_fresh_one("repair");
        assert!(!file("").exists() && !file("-wal").exists());
    });
}

/// Two imports of one project use the same temporary file, so the second one
/// must not start before it has the lock of the project.
#[test]
fn import_without_the_lock_leaves_the_files_of_the_running_one() {
    shared(None, |team| {
        let name = project(&team.bob);
        let files = ["", "-wal", "-shm", "-journal"].map(|end| {
            let file = team.cache.join(format!("{name}.db.import_tmp{end}"));
            fs::write(&file, "of the running import").unwrap();
            file
        });
        team.server.guard(false);
        team.server.probe().deny = 1;
        let args = json!({"repo_path":team.bob,"mode":"full"});
        let reply = team.server.call("index_repository", args);
        error(&reply, "blocked by another mutation");
        for file in files {
            assert_eq!(
                fs::read_to_string(&file).unwrap(),
                "of the running import"
            );
        }
        assert!(!team.database(&name).exists());
        team.index_like_a_fresh_one("repair");
    });
}

/// Mori resolves some calls differently if the project is called like one of
/// its folders, so an index under such a name is not reused under another.
#[test]
fn project_named_like_a_folder_is_built_in_full() {
    shared(Some("app"), |team| team.index_like_a_fresh_one("full"));
}
