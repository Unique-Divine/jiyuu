use super::*;
use crate::git_diff::ChangedHunk;

#[test]
fn overlap() {
    let hunk = |file: &str, start_line, end_line| {
        let mut path = [0; 512];
        path[..file.len()].copy_from_slice(file.as_bytes());
        ChangedHunk {
            path,
            start_line,
            end_line,
        }
    };
    let hunks = [hunk("pkg/mod.py", 10, 12), hunk("pkg/other.py", 1, 1)];
    let file = c"pkg/mod.py";
    for (start_line, end_line, path, expected) in [
        (8, 15, file, true),
        (10, 12, file, true),
        (12, 20, file, true),
        (1, 9, file, false),
        (13, 20, file, false),
        (10, 12, c"pkg/unrelated.py", false),
    ] {
        let node = Node {
            start_line,
            end_line,
            ..Default::default()
        };
        assert_eq!(
            crate::detect_changes::native::in_hunks(&node, &hunks, path),
            expected
        );
    }
}

pub(super) struct Walk {
    pub(super) s: Server,
    pub(super) project: String,
    pub(super) dir: TempDir,
}
impl Walk {
    fn new(original: &str, edited: &str) -> Self {
        let dir = TempDir::new();
        let repo = &dir.0;
        fs::write(repo.join("mod.py"), original).unwrap();
        for step in [
            &["init", "-q"][..],
            &["add", "-A"],
            &["commit", "-q", "-m", "init"],
        ] {
            let mut args = vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t.io",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ];
            args.extend_from_slice(step);
            super::status_test::git(repo, &args);
        }
        let s = Server::new();
        let r =
            s.call("index_repository", json!({"repo_path":repo,"mode":"full"}));
        success(&r);
        fs::write(repo.join("mod.py"), edited).unwrap();
        // SAFETY: the path is live through the call and the returned name is owned.
        let project =
            unsafe { take(cbm_project_name_from_path(path(repo).as_ptr())) };
        Self { s, project, dir }
    }
    pub(super) fn reply(&self, mut args: Value) -> String {
        args["project"] = json!(self.project);
        self.s.call("detect_changes", args)
    }
    pub(super) fn text(&self, args: Value) -> String {
        content(&self.reply(args))
    }
    pub(super) fn data(&self, mut args: Value) -> Value {
        args["format"] = json!("json");
        inner(&self.reply(args))
    }
    fn nodes(&self, edit: impl FnOnce(Handle, &mut [Node])) {
        unsafe extern "C" {
            fn cbm_store_find_nodes_by_file(
                store: Handle,
                p: Text,
                file: Text,
                nodes: *mut *mut Node,
                count: *mut i32,
            ) -> i32;
        }
        let p = c(&self.project);
        // SAFETY: the store copies this project name and Db owns the handle.
        let db =
            Db(unsafe { crate::store_handle_ffi::cbm_store_open(p.as_ptr()) });
        assert!(!db.0.is_null());
        let mut rows = null_mut();
        let mut count = 0;
        // SAFETY: the output slots are writable and the strings live through lookup.
        assert_eq!(
            unsafe {
                cbm_store_find_nodes_by_file(
                    db.0,
                    p.as_ptr(),
                    c"mod.py".as_ptr(),
                    &mut rows,
                    &mut count,
                )
            },
            0
        );
        assert!(count > 0 && !rows.is_null());
        // SAFETY: the query returned count unique rows. The callback borrows them until free.
        unsafe {
            edit(db.0, std::slice::from_raw_parts_mut(rows, count as usize));
            crate::store_node_reads_ffi::cbm_store_free_nodes(rows, count);
        }
    }
}

pub(super) fn source(x: i32) -> String {
    format!(
        "def leaf():\n    x = {x}\n    return x\n\n\ndef mid1():\n    return leaf()\n\n\ndef mid2():\n    return mid1()\n\n\ndef mid3():\n    return mid2()\n\n\ndef top():\n    return mid3()\n\n\ndef holder():\n    f = leaf\n    return f\n"
    )
}

pub(super) fn walk(run: impl FnOnce(&Walk)) {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |_| {
        run(&Walk::new(&source(1), &source(11)))
    });
}

#[test]
fn touched() {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |_| {
        let original = "def foo():\n    x = 1\n    return x\n\n\ndef bar():\n    y = 2\n    return y\n";
        let w = Walk::new(original, &original.replace("x = 1", "x = 11"));
        let r = w.reply(json!({"depth":1}));
        assert_eq!(r, w.reply(json!({"scope":"impact","depth":1})));
        check(&r, &["seed_symbols: 1\\n"], &["bar"]);
    });
}

#[test]
fn fallback() {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |_| {
        let original = "import os\n\n\ndef foo():\n    return 1\n\n\ndef bar():\n    return 2\n";
        let w = Walk::new(
            original,
            &original.replace("import os", "import os, sys"),
        );
        assert!(w.reply(json!({"depth":1})).contains("seed_symbols: 2\\n"));
    });
}

#[test]
fn seed_list() {
    walk(|w| {
        let r = w.data(json!({"scope":"files","seeds":"list"}));
        for key in ["seed_total", "seed_symbols", "seed_returned"] {
            assert_eq!(r[key], 1);
        }
        assert_eq!(r["impacted_total"], 0);
        let seed = &r["seeds"][0];
        assert_eq!(seed["seed_reason"], "hunk");
        assert_eq!(seed["file"], "mod.py");
        assert_eq!(seed["label"], "Function");
        assert!(seed["qn"].as_str().unwrap().contains(".leaf"));
        assert_eq!(seed["start"], 1);
        assert_eq!(seed["end"], 3);
        for format in ["json", "tree"] {
            assert_eq!(
                w.text(json!({"format":format})),
                w.text(
                    json!({"format":format,"seeds":"none","seed_filter":"all"})
                )
            );
        }
    });
}

fn save(db: Handle, row: &Node) {
    // SAFETY: the store copies the live row before returning.
    assert!(unsafe { cbm_store_upsert_node(db, row) } > 0);
}

#[test]
fn seed_pages() {
    walk(|w| {
        let file = w.dir.0.join("mod.py");
        fs::write(&file, format!("import os\n{}", source(1))).unwrap();
        w.nodes(|db, rows| {
            for row in rows {
                row.start_line += 1;
                row.end_line += 1;
                save(db, row);
            }
        });
        let page = |mut args: Value| {
            args["format"] = json!("json");
            args["scope"] = json!("files");
            args["seeds"] = json!("list");
            w.text(args)
        };
        let first = page(json!({"seed_limit":2}));
        let r: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(r["seed_total"], 6);
        assert_eq!(r["seed_returned"], 2);
        assert_eq!(r["seed_has_more"], true);
        let cursor = r["seed_next_cursor"].as_str().unwrap();
        assert_eq!(r["seeds"][0]["seed_reason"], "whole_file");
        let last = r["seeds"][1]["qn"].as_str().unwrap();
        let next = page(json!({"seed_limit":3,"seed_cursor":cursor}));
        let r: Value = serde_json::from_str(&next).unwrap();
        assert_eq!(r["seed_returned"], 3);
        assert!(last < r["seeds"][0]["qn"].as_str().unwrap());
        assert_eq!(next, page(json!({"seed_limit":3,"seed_offset":2})));
        for mut args in [
            json!({"seed_filter":"product"}),
            json!({"seed_offset":1}),
            json!({"depth":3}),
        ] {
            args["seed_cursor"] = json!(cursor);
            assert!(page(args).contains("cursor_params_mismatch"));
        }
        assert!(
            page(json!({"seed_limit":0}))
                .contains("seed_continuation_requires_positive_limit")
        );
        let tokens = first.len().div_ceil(4);
        let budget = page(json!({"max_output_tokens":tokens}));
        assert!(budget.len() <= tokens * 4);
        let r: Value = serde_json::from_str(&budget).unwrap();
        assert_eq!(r["seed_total"], 6);
        let returned = r["seed_returned"].as_u64().unwrap();
        assert!(returned < 6);
        assert_eq!(r["seed_has_more"], true);
        assert_eq!(r["truncation_reason"], "output_budget");
        assert!(
            r.get(if returned > 0 {
                "seed_next_cursor"
            } else {
                "seed_continuation_requires_higher_budget"
            })
            .is_some()
        );
        check(&w.text(json!({"format":"tree","scope":"files","seeds":"list","seed_limit":1})),&["seed_total: 6","seed_returned: 1","seed_next_cursor:","whole_file"],&[]);
        fs::write(&file, format!("import sys\n{}", source(1))).unwrap();
        assert!(
            page(json!({"seed_cursor":cursor})).contains("snapshot_changed")
        );
    });
}

#[test]
fn product_roles() {
    walk(|w| {
        w.nodes(|db, rows| {
            let leaf = rows
                .iter()
                .find(|node| {
                    // SAFETY: the query lends a terminated name for each row.
                    unsafe { CStr::from_ptr(node.name) == c"leaf" }
                })
                .unwrap();
            for properties in [
                json!({"is_test":true}),
                json!({"test_role":"case"}),
                json!({"test_role":"suite"}),
                json!({"test_role":"helper"}),
            ] {
                let props = c(&properties.to_string());
                save(
                    db,
                    &Node {
                        properties: props.as_ptr(),
                        ..*leaf
                    },
                );
                let r = w.data(json!({"seeds":"list","seed_filter":"product"}));
                for key in ["seed_total", "seed_symbols", "impacted_total"] {
                    assert_eq!(r[key], 0);
                }
            }
        });
    });
}

#[test]
fn misuse() {
    walk(|w| {
        for mut arg in [
            json!({"seeds":"yes"}),
            json!({"seeds":1}),
            json!({"seed_filter":"tests"}),
            json!({"seed_limit":-1}),
            json!({"seed_limit":1001}),
            json!({"seed_limit":1.5}),
            json!({"seed_offset":2147483648u64}),
            json!({"seed_cursor":7}),
            json!({"seed_cursor":"invalid"}),
        ] {
            if arg.get("seeds").is_none() {
                arg["seeds"] = json!("list");
            }
            error(&w.reply(arg), "");
        }
    });
}

#[test]
fn selection() {
    walk(|w| {
        let config = |name: &str, glob: &str| {
            fs::write(w.dir.0.join(name),json!({"test_impact":{"version":1,"tests":{"test_globs":[glob]}}}).to_string()).unwrap()
        };
        config(".codebase-memory.json", "mod.py");
        let mut args = json!({"seeds":"list","seed_filter":"product"});
        assert_eq!(w.data(args.clone())["seed_total"], 0);
        config("selection.json", "spec/**");
        args["config_path"] = json!("selection.json");
        assert_eq!(w.data(args)["seed_total"], 1);
        for path in [
            json!("missing.json"),
            json!(7),
            json!(""),
            json!("selection.json\0ignored"),
        ] {
            error(
                &w.reply(json!({"seed_filter":"product","config_path":path})),
                "",
            );
        }
    });
}
