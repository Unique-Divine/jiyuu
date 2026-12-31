//! A shared index in a clone at another path, whose project has another name.

use super::{
    index_tools_test::{docs, project},
    *,
};
use rusqlite::{Connection, types::Value as Cell};
use std::{
    ffi::{c_char, c_int},
    path::PathBuf,
    process::Command,
};

unsafe extern "C" {
    fn cbm_zstd_compress(
        from: *const c_char,
        len: usize,
        to: *mut c_char,
        room: usize,
        level: c_int,
    ) -> i64;
    fn cbm_zstd_decompress(
        from: *const c_char,
        len: usize,
        to: *mut c_char,
        room: usize,
    ) -> i64;
}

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
    /// Bob's project, if it is not called after its path.
    name: Option<String>,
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
        // Bob's name and path can start with Alice's.
        let path = self.bob.to_str().unwrap();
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
                            "SELECT CAST(\"{column}\" AS TEXT) FROM \"{table}\" WHERE instr(replace(replace(\"{column}\", '{name}', ''), '{path}', ''), '{alice}')"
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

    /// Give Bob the files that Alice shared. Every run writes them again.
    fn share_again(&self) {
        for file in ["graph.db.zst", "artifact.json"] {
            let file = Path::new(".codebase-memory").join(file);
            fs::copy(self.alice.join(&file), self.bob.join(&file)).unwrap();
        }
    }

    /// Give Bob a shared index that somebody changed with `sql`.
    fn tamper(&self, sql: &str) {
        self.share_again();
        let folder = self.bob.join(".codebase-memory");
        let about = folder.join("artifact.json");
        let mut meta: Value =
            serde_json::from_slice(&fs::read(&about).unwrap()).unwrap();
        let packed = fs::read(folder.join("graph.db.zst")).unwrap();
        let size = meta["original_size"].as_u64().unwrap();
        let mut data = vec![0u8; usize::try_from(size).unwrap()];
        // SAFETY: Both buffers live through the call and have these lengths.
        let len = unsafe {
            cbm_zstd_decompress(
                packed.as_ptr().cast(),
                packed.len(),
                data.as_mut_ptr().cast(),
                data.len(),
            )
        };
        assert_eq!(u64::try_from(len).unwrap(), size);
        let file = self.cache.join("tampered");
        fs::write(&file, data).unwrap();
        let db = Connection::open(&file).unwrap();
        db.pragma_update(None, "foreign_keys", false).unwrap();
        db.execute_batch(sql).unwrap();
        db.pragma_update(None, "journal_mode", "DELETE").unwrap();
        drop(db);
        let data = fs::read(&file).unwrap();
        let mut packed = vec![0u8; data.len() + data.len() / 100 + 1024];
        // SAFETY: Both buffers live through the call and have these lengths.
        let len = unsafe {
            cbm_zstd_compress(
                data.as_ptr().cast(),
                data.len(),
                packed.as_mut_ptr().cast(),
                packed.len(),
                3,
            )
        };
        packed.truncate(usize::try_from(len).unwrap());
        fs::write(folder.join("graph.db.zst"), packed).unwrap();
        meta["original_size"] = json!(data.len());
        fs::write(about, meta.to_string()).unwrap();
    }

    /// Remove the local index and its decision record. Files of an import
    /// stay, because the tests look for them.
    fn forget(&self, name: &str) {
        for file in fs::read_dir(self.cache).unwrap() {
            let file = file.unwrap();
            let text = file.file_name().into_string().unwrap();
            if text.starts_with(&format!("{name}."))
                && !text.contains("import_tmp")
            {
                fs::remove_file(file.path()).unwrap();
            }
        }
    }

    /// Index Bob's clone, which has the shared index, and compare it with one
    /// that Mori builds without. Every difference is reported, not the first.
    fn index_like_a_fresh_one(&self, route: &str) {
        let name = self.name.clone().unwrap_or_else(|| project(&self.bob));
        let args = [("name", json!(name))];
        let result = self.index(&self.bob, &args);
        let (shared, traces) =
            (self.content(&name), self.traces_of_alice(&name));
        self.forget(&name);
        // Mori also records the folder itself, so only the index goes.
        fs::remove_file(self.bob.join(".codebase-memory/graph.db.zst")).unwrap();
        let fresh = self.index(&self.bob, &args);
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
    let elsewhere = TempDir::new();
    shared_with(name, &[], |_| elsewhere.0.join("work/my-shop"), run);
}

/// As above, with more files and a path for Bob that depends on Alice's.
fn shared_with(
    name: Option<&str>,
    more: &[(&str, &str)],
    bob: impl FnOnce(&Path) -> PathBuf,
    run: impl FnOnce(&Team<'_>),
) {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |cache| {
        let folder = TempDir::new();
        let alice = folder.0.join("shop");
        let team = Team {
            server: Server::new(),
            cache,
            bob: bob(&alice),
            alice,
            name: None,
        };
        let own = project(&team.alice);
        let files = [
            // The text of a program can hold the project's name as well. Only
            // as a word of its own could it be a package.
            ("app/pay.py", format!("import app.rates\n\n\nclass Account:\n    \"\"\"x{own}.app and app.pay are no names here.\"\"\"\n\n    def charge(self, amount):\n        return app.rates.fee(amount, \"x{own}.app\")\n\n\nclass Shop(Account):\n    def sell(self):\n        self.missing()\n        return self.charge(2)\n")),
            ("app/rates.py", "def fee(amount, note):\n    return len(note) + amount\n".to_owned()),
            ("web/cart.ts", "export class Cart {\n  total: number = 0;\n  add(price: number): Cart { this.total += price; return this; }\n}\nexport function fill(cart: Cart) { return cart.add(1).add(2); }\n".to_owned()),
            // Two platforms with the same function, a class that Mori takes for a
            // gRPC client, a route with its handler, and a production.
            ("native/pick_posix.c", "int pick(void) { return 1; }\n".to_owned()),
            ("native/pick_win.c", "int pick(void) { return 2; }\n".to_owned()),
            ("web/OrderServiceClient.java", "public class OrderServiceClient {\n  public String list(int id) { return join(id); }\n  private String join(int id) { return \"\" + id; }\n}\n".to_owned()),
            ("web/CartResource.java", "@Path(\"/cart\")\npublic class CartResource {\n  @GET\n  @Path(\"/size\")\n  public int size() { return 1; }\n}\n".to_owned()),
            ("src/Demo/Prod.cls", "Class Demo.Prod Extends Ens.Production\n{\n\nXData ProductionDefinition\n{\n<Production Name=\"Demo.Prod\">\n  <Item Name=\"In\" ClassName=\"Demo.In\" Enabled=\"true\"><Setting Target=\"Host\" Name=\"TargetConfigNames\">Out</Setting></Item>\n  <Item Name=\"Out\" ClassName=\"Demo.Out\" Enabled=\"true\"></Item>\n</Production>\n}\n\n}\n".to_owned()),
            ("src/Demo/In.cls", "Class Demo.In Extends Ens.BusinessService\n{\n\nMethod OnProcessInput(a As %String) As %Status\n{\n    Do ..SendRequestSync(\"Out\", a)\n    Quit 1\n}\n\n}\n".to_owned()),
            ("src/Demo/Out.cls", "Class Demo.Out Extends Ens.BusinessOperation\n{\n\nMethod Go(a As %String) As %Status\n{\n    Quit 1\n}\n\n}\n".to_owned()),
        ];
        let more = more.iter().map(|(file, text)| (*file, (*text).to_owned()));
        for (file, text) in files.into_iter().chain(more) {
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

/// What the changed file shares with others keeps its name on both sides.
#[test]
fn changed_file_in_a_clone_is_read_again() {
    for (file, text) in [
        (
            "app/rates.py",
            "def fee(amount, note):\n    return 3 * amount\n",
        ),
        ("native/pick_win.c", "int pick(void) { return 3; }\n"),
    ] {
        shared(None, |team| {
            fs::write(team.bob.join(file), text).unwrap();
            team.index_like_a_fresh_one("repair");
        });
    }
}

/// Mori resolves calls in another way from 50 files on, and only there it makes
/// gRPC edges. The search for traces of Alice proves nothing for a field that
/// the sample does not have, so this looks for each of them first.
#[test]
fn clone_of_a_project_with_every_renamed_field_reuses_the_index() {
    let elsewhere = TempDir::new();
    let names: Vec<_> = (0..60).map(|i| format!("pad/p{i}.py")).collect();
    let more: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), "def pad():\n    return 1\n"))
        .collect();
    let bob = |_: &Path| elsewhere.0.join("work/my-shop");
    shared_with(None, &more, bob, |team| {
        let own = project(&team.alice);
        let db = Connection::open(team.database(&own)).unwrap();
        let mut missing = Vec::new();
        for (table, column, fields) in crate::artifact_rename::FIELDS {
            for field in fields.iter().filter(|_| column == "properties") {
                let sql = format!(
                    "SELECT count(*) FROM {table} WHERE instr(json_extract({column}, '$.{field}'), ?1 || '.')"
                );
                let count: i64 =
                    db.query_row(&sql, [&own], |row| row.get(0)).unwrap();
                if count == 0 {
                    missing.push(format!("{table}: {field}"));
                }
            }
        }
        assert!(missing.is_empty(), "{missing:?}");
        team.index_like_a_fresh_one("repair");
    });
}

/// A later version of Mori can store the name in a field that the import does
/// not know. Such an index is not used.
#[test]
fn name_in_an_unknown_field_is_built_in_full() {
    shared(None, |team| {
        let own = project(&team.alice);
        team.tamper(&format!(
            "UPDATE nodes SET properties = json_set(properties, '$.later', '{own}.app') WHERE name = 'charge';"
        ));
        team.index_like_a_fresh_one("full");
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

#[test]
fn project_with_a_short_or_a_long_name_is_reused() {
    for name in ["q7", &"n".repeat(150)] {
        shared(Some(name), |team| team.index_like_a_fresh_one("repair"));
    }
}

/// A shared index can come from anybody. One that Mori did not write, or that
/// would grow beyond the limit, is not used. Mori builds the index in full and
/// leaves no file of the import behind.
#[test]
fn tampered_index_is_built_in_full() {
    shared(None, |team| {
        let name = project(&team.bob);
        let named = |name: &str, parent: &str| {
            format!(
                "UPDATE projects SET name = '{name}' WHERE name NOT LIKE '%::missed';
                 UPDATE nodes SET properties = '{{\"parent_class\":\"' || {parent} || '\"}}'
                 WHERE id = (SELECT min(id) FROM nodes);"
            )
        };
        // Without a change, a packed index is reused.
        team.tamper("");
        team.index_like_a_fresh_one("repair");
        for (what, sql) in [
            ("empty name", named("", "'.x'")),
            ("only dots", named("...", "'....x'")),
            ("a path", named("../up", "'../up.x'")),
            (
                // The new names would need far more than the limit.
                "more growth than the limit",
                named("q", "replace(hex(zeroblob(6000000)), '00', 'q.|')"),
            ),
        ] {
            team.forget(&name);
            team.tamper(&sql);
            eprintln!("{what}");
            team.index_like_a_fresh_one("full");
            for end in ["", "-wal", "-shm", "-journal"] {
                let left = format!("{name}.db.import_tmp{end}");
                assert!(!team.cache.join(&left).exists(), "{what}: {left}");
            }
        }
    });
}

/// An import that ended halfway leaves its file, whatever is in it.
#[test]
fn leftover_file_does_not_stop_the_next_import() {
    shared(None, |team| {
        let name = project(&team.bob);
        for left in [&b""[..], b"half a file", &[0; 100_000]] {
            team.share_again();
            fs::write(team.cache.join(format!("{name}.db.import_tmp")), left)
                .unwrap();
            let result = team.index(&team.bob, &[]);
            assert_eq!(result["route"], "repair");
            assert!(!team.cache.join(format!("{name}.db.import_tmp")).exists());
            team.forget(&name);
        }
    });
}

/// Folders for worktrees are often called like the project. The new name then
/// starts with the old one and a dot.
#[test]
fn clone_whose_name_starts_with_the_old_one_reuses_the_index() {
    for folder in ["shop.d/shop", "shop.worktrees/shop"] {
        shared_with(
            None,
            &[],
            |alice| alice.with_file_name(folder),
            |team| {
                let (old, new) = (project(&team.alice), project(&team.bob));
                assert!(new.starts_with(&format!("{old}.")), "{old} {new}");
                team.index_like_a_fresh_one("repair");
            },
        );
    }
}

/// Files whose packages and imports start with `com`, `pay`, `Acme` and `rates`,
/// which no folder at the top is called.
const PACKAGES: [(&str, &str); 7] = [
    (
        "src/main/java/com/acme/A.java",
        "package com.acme;\n\npublic class A {\n  public int fee() { return 1; }\n}\n",
    ),
    (
        "src/main/java/com/shop/B.java",
        "package com.shop;\n\nimport com.acme.A;\n\npublic class B {\n  int sell(A a) { return a.fee(); }\n}\n",
    ),
    (
        "src/main/kotlin/K.kt",
        "package pay.card\n\nclass K {\n  fun fee(): Int = 1\n}\n\nfun sell(k: K): Int = k.fee()\n",
    ),
    (
        "src/net/Fee.cs",
        "namespace Acme.Pay\n{\n    public class Fee\n    {\n        public int Of() { return 1; }\n    }\n}\n",
    ),
    (
        "src/net/Sale.cs",
        "using Acme.Pay;\n\nnamespace Acme.Sales\n{\n    public class Sale\n    {\n        int Sum(Fee fee) { return fee.Of(); }\n    }\n}\n",
    ),
    ("tax.py", "def tax(amount):\n    return amount\n"),
    (
        "total.py",
        "from rates.tax import tax\n\n\ndef total(amount):\n    return tax(amount)\n",
    ),
];

/// Change a file of the project at `at` and index it again while another
/// connection reads the index. In WAL mode SQLite would refuse to replace it.
fn update_during_a_read(team: &Team<'_>, at: &Path) {
    let name = project(at);
    let reader = Connection::open_with_flags(
        team.database(&name),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut query = reader.prepare("SELECT id FROM nodes").unwrap();
    let mut rows = query.query([]).unwrap();
    assert!(rows.next().unwrap().is_some());
    fs::write(
        at.join("app/rates.py"),
        "def fee(amount, note):\n    return amount\n\n\ndef added_later():\n    return 1\n",
    )
    .unwrap();
    team.index(at, &[]);
    assert!(
        team.content(&name)[1]
            .iter()
            .any(|row| row.contains("added_later"))
    );
}

#[test]
fn imported_index_can_be_updated_during_a_read() {
    shared(None, |team| {
        let result = team.index(&team.bob, &[]);
        assert_eq!(result["route"], "repair");
        // The import still restores the decision record.
        assert_eq!(result["adr_present"], true);
        update_during_a_read(team, &team.bob);
    });
}

#[test]
fn shared_index_can_be_updated_during_a_read() {
    shared(None, |team| {
        // In a clean checkout, writing the shared file compares the index with
        // the files.
        fs::write(
            team.alice.join("app/more.py"),
            "def more():\n    return 1\n",
        )
        .unwrap();
        git(&team.alice, &["add", "-A"]);
        git(&team.alice, &["commit", "-qm", "more"]);
        team.index(&team.alice, &[]);
        update_during_a_read(team, &team.alice);
    });
}

/// Alice loses her index, and the next run takes the shared one.
fn import_into_an_emptied_cache(team: &Team<'_>, route: &str) {
    team.forget(&project(&team.alice));
    let result = team.index(&team.alice, &[]);
    assert_eq!(result["route"], route);
    assert_eq!(result["adr_present"], true);
}

/// After an export that was asked for, the shared index matches the folder
/// exactly, so the run after the import does not write the index again.
#[test]
fn index_imported_into_an_emptied_cache_can_be_updated_during_a_read() {
    shared(None, |team| {
        team.index(&team.alice, &[("persistence", json!(true))]);
        import_into_an_emptied_cache(team, "unchanged");
        update_during_a_read(team, &team.alice);
    });
}

/// The commit that adds the shared files is newer than the one they name. A
/// run without other changes leaves them alone, so the run after the import
/// repairs the Git data.
#[test]
fn shared_index_that_is_one_commit_behind_is_repaired() {
    shared(None, |team| {
        let name = project(&team.alice);
        let files = ["graph.db.zst", "artifact.json"]
            .map(|file| team.alice.join(".codebase-memory").join(file));
        let read = || files.each_ref().map(|file| fs::read(file).unwrap());
        let before = read();
        team.index(&team.alice, &[]);
        assert!(read() == before, "the shared files were written");
        import_into_an_emptied_cache(team, "repair");
        assert!(read() == before, "the shared files were written");
        let repaired = team.content(&name);
        team.forget(&name);
        fs::remove_file(&files[0]).unwrap();
        assert_eq!(team.index(&team.alice, &[])["route"], "full");
        let mut problems = Vec::new();
        for ((repaired, fresh), sql) in
            repaired.iter().zip(team.content(&name)).zip(CONTENT)
        {
            problems.extend(differences(sql, repaired, &fresh));
        }
        assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    });
}

#[test]
fn package_named_like_the_old_project_is_built_in_full() {
    for name in ["com", "pay", "Acme", "rates"] {
        let elsewhere = TempDir::new();
        shared_with(
            Some(name),
            &PACKAGES,
            |_| elsewhere.0.join("shop"),
            |team| team.index_like_a_fresh_one("full"),
        );
    }
}

#[test]
fn package_named_like_the_new_project_is_built_in_full() {
    let elsewhere = TempDir::new();
    shared_with(
        None,
        &PACKAGES,
        |_| elsewhere.0.join("shop"),
        |team| {
            for name in ["com", "pay", "Acme", "rates"] {
                let team = Team {
                    server: Server::new(),
                    cache: team.cache,
                    alice: team.alice.clone(),
                    bob: team.bob.clone(),
                    name: Some(name.to_owned()),
                };
                team.share_again();
                team.index_like_a_fresh_one("full");
            }
            // The same files are reused under a name that they do not use.
            team.share_again();
            team.index_like_a_fresh_one("repair");
        },
    );
}
