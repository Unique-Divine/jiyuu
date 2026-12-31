use super::*;
const TOOL: &str = "manage_adr";
const ORIGINAL: &str = "## PURPOSE\nOriginal purpose.\n\n## STACK\nC.";
const UNTOUCHED: &str = "## PURPOSE\nUntouched.\n";
fn rpc(s: &Server, id: i32, args: Value) -> String {
    let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":TOOL,"arguments":args}});
    s.reply(&req.to_string())
}
fn fixture(p: &str, stored: &str, run: impl FnOnce(&Server)) {
    isolated(|root| {
        let s = Server::embedded(p, root);
        if !stored.is_empty() {
            write_adr(s.store(), p, stored);
        }
        run(&s);
    });
}
fn update(s: &Server, p: &str, updates: Value) -> String {
    s.call(
        TOOL,
        json!({"project":p,"mode":"set_sections","section_updates":updates}),
    )
}
fn changed(s: &Server, p: &str, updates: Value) -> String {
    let reply = update(s, p, updates);
    success(&reply);
    assert!(reply.contains("sections_updated"));
    read_adr(s.store(), p).unwrap()
}

#[test]
fn no_project() {
    isolated(|_| {
        assert!(
            rpc(&Server::new(), 36, json!({}))
                .contains("missing required argument: project")
        )
    });
}
#[test]
fn file() {
    isolated(|root| {
        let dir = root.join(".codebase-memory");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("adr.md"),"## PURPOSE\nTest ADR content for regression test.\n\n## STACK\nC, SQLite.\n\n## ARCHITECTURE\nMCP server.\n").unwrap();
        let p = "test-adr-uaf";
        let s = Server::embedded(p, root);
        let r = rpc(&s, 99, json!({"project":p,"mode":"get"}));
        success(&r);
        check(&r, &[r#""result""#, "PURPOSE"], &[]);
    });
}
#[test]
fn unified() {
    let p = "adr-unify";
    fixture(p, "", |s| {
        let r = rpc(
            s,
            120,
            json!({"project":p,"mode":"update","content":"## PURPOSE\nUnified ADR backend.\n"}),
        );
        assert!(r.contains("updated"));
        assert!(
            read_adr(s.store(), p)
                .unwrap()
                .contains("Unified ADR backend.")
        );
        let r = rpc(s, 121, json!({"project":p,"mode":"get"}));
        success(&r);
        assert!(r.contains("Unified ADR backend."));
    });
}
#[test]
fn removed_argument() {
    let p = "adr-sections-guard";
    let original = "## PURPOSE\nOriginal ADR.\n";
    fixture(p, original, |s| {
        s.guard(false);
        let r = rpc(
            s,
            122,
            json!({"project":p,"mode":"update","sections":["PURPOSE"],"content":"## PURPOSE\nReplacement ADR.\n"}),
        );
        error(&r, "invalid_arguments");
        assert!(r.contains("No ADR write was performed"));
        s.events(&[], &[]);
        assert_eq!(read_adr(s.store(), p).unwrap(), original);
    });
}
#[test]
fn named() {
    let p = "adr-sec-named";
    fixture(p, ORIGINAL, |s| {
        s.guard(false);
        let text = changed(s, p, json!({"PATTERNS":"- Pipeline stages."}));
        s.events(&[p], &[p]);
        check(
            &text,
            &[
                "## PURPOSE\nOriginal purpose.",
                "## STACK\nC.",
                "## PATTERNS\n- Pipeline stages.",
            ],
            &[],
        );
    });
}
#[test]
fn idempotent() {
    let p = "adr-sec-idem";
    fixture(p, ORIGINAL, |s| {
        let args = json!({"PATTERNS":"- Pipeline stages."});
        let first = changed(s, p, args.clone());
        let second = changed(s, p, args);
        assert_eq!(first, second);
        assert_eq!(second.matches("- Pipeline stages.").count(), 1);
    });
}
#[test]
fn create() {
    let p = "adr-sec-new";
    fixture(p, "", |s| {
        assert_eq!(
            changed(s, p, json!({"PURPOSE":"Only entry."})),
            "## PURPOSE\nOnly entry."
        )
    });
}
#[test]
fn without_updates() {
    let p = "adr-sec-missing";
    fixture(p, UNTOUCHED, |s| {
        s.guard(false);
        let r = s.call(TOOL, json!({"project":p,"mode":"set_sections"}));
        error(&r, "missing_section_updates");
        check(&r, &["No ADR write was performed"], &["adr_hint"]);
        s.events(&[], &[]);
        assert_eq!(read_adr(s.store(), p).unwrap(), UNTOUCHED);
    });
}
#[test]
fn unwritable() {
    let p = "adr-sec-guards";
    fixture(p, UNTOUCHED, |s| {
        for (args, reason) in [
            (json!({"PURPOSE":""}), "empty_section_content"),
            (json!({"# PURPOSE":"x"}), "invalid_section_name"),
            (json!({"A\nB":"x"}), "invalid_section_name"),
            (json!({}), "invalid_section_updates"),
        ] {
            error(&update(s, p, args), reason);
        }
        assert_eq!(read_adr(s.store(), p).unwrap(), UNTOUCHED);
    });
}

#[test]
fn custom_heading() {
    let p = "adr-sec-custom";
    fixture(p, "## PURPOSE\nFoo", |s| {
        for db in ["SQLite", "SQLite", "DuckDB"] {
            let text =
                changed(s, p, json!({"DECISIONS":format!("- Chose {db}.")}));
            assert_eq!(
                text,
                format!("## PURPOSE\nFoo\n\n## DECISIONS\n- Chose {db}.")
            );
        }
    });
}
#[test]
fn preamble() {
    let p = "adr-sec-preserve";
    let original = "Notes before any heading.\n\n## Purpose\nMis-cased but real.\n\n```md\n## Example\nfenced sample\n```\n\n## STACK\nC and SQLite.\n\n## PURPOSE\nCanonical one.";
    fixture(p, original, |s| {
        assert_eq!(
            changed(s, p, json!({"STACK":"C only."})),
            original.replace("C and SQLite.", "C only.")
        );
    });
}
#[test]
fn open_fence() {
    let p = "adr-sec-fence";
    let original = "## PURPOSE\nFoo\n\n```\nunclosed sample\n\n## STACK\nBar";
    fixture(p, original, |s| {
        let r = update(s, p, json!({"STACK":"New bar."}));
        error(&r, "write_error");
        assert!(r.contains("code fence"));
        assert_eq!(read_adr(s.store(), p).unwrap(), original);
        assert!(
            s.call(TOOL, json!({"project":p,"mode":"sections"}))
                .contains("unterminated_code_fence")
        );
    });
}
#[test]
fn headings() {
    let p = "adr-sec-agree";
    let original = "Preamble.\n\n# Title\n\n## PURPOSE\nFoo\n\n### Sub\n\n```md\n## Fenced\n```\n\n## DECISIONS\nBar";
    fixture(p, original, |s| {
        let r = s.call(TOOL, json!({"project":p,"mode":"sections"}));
        check(
            &r,
            &["## PURPOSE", "## DECISIONS"],
            &["## Fenced", "# Title", "### Sub"],
        );
        assert_eq!(
            changed(s, p, json!({"DECISIONS":"New bar"})),
            original.replace("Bar", "New bar")
        );
    });
}
#[test]
fn outline() {
    let p = "adr-outline";
    let doc: String = (0..60)
        .map(|i| format!("## Decision {i:02}\nbody {i:02} BODY_TAIL_{i:02}\n"))
        .collect();
    fixture(p, &doc, |s| {
        let text = content(&s.call(TOOL, json!({"project":p})));
        check(
            &text,
            &[
                "mode: outline",
                "sections_total: 60",
                "sections_returned: 50",
                "next_section_offset: 50",
            ],
            &["BODY_TAIL_59"],
        );
        assert!(text.len() < 5000);
        let full = content(
            &s.call(TOOL, json!({"project":p,"mode":"get","format":"json"})),
        );
        check(&full, &["BODY_TAIL_59", r#""content_complete":true"#], &[]);
    });
}
#[test]
fn bad_mode() {
    let p = "adr-invalid-mode";
    fixture(p, "SECRET_ADR_BODY", |s| {
        for (mode, reason) in
            [("bogus", "invalid mode"), ("update", "content is required")]
        {
            let r = s.call(TOOL, json!({"project":p,"mode":mode}));
            error(&r, reason);
            assert!(!r.contains("SECRET_ADR_BODY"));
        }
    });
}
#[test]
fn oversized() {
    let p = "adr-sec-cap";
    let original = "## PURPOSE\nSmall.\n";
    fixture(p, original, |s| {
        let r = update(s, p, json!({"STACK":"x".repeat(8100)}));
        error(&r, "write_error");
        assert!(r.contains("exceeds"));
        assert_eq!(read_adr(s.store(), p).unwrap(), original);
    });
}
#[test]
fn advertised() {
    isolated(|_| {
        let list = Server::new().reply(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
        );
        check(
            list.split_once(TOOL).unwrap().1,
            &["set_sections", "section_updates"],
            &[],
        );
    });
}
#[test]
fn not_found() {
    isolated(|_| {
        let r = Server::new().call(
            TOOL,
            json!({"project":"cbm-no-such-project-zzz","mode":"get"}),
        );
        check(&r, &["or not indexed", "hint"], &[]);
    });
}

fn by_path(link: bool) {
    indexing(&[], |_| {
        let parent = TempDir::new();
        let root = parent.0.join("repo");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("main.py"), "def main():\n    return 'ok'\n")
            .unwrap();
        let alias = parent.0.join("repo-link");
        let project_path = if link {
            std::os::unix::fs::symlink(&root, &alias).unwrap();
            &alias
        } else {
            &root
        };
        // SAFETY: the canonical path stays live and the returned name is owned.
        let project =
            unsafe { take(cbm_project_name_from_path(path(&root).as_ptr())) };
        let s = Server::new();
        let r = s.call(
            "index_repository",
            json!({"repo_path":project_path,"mode":"fast"}),
        );
        if link {
            assert!(r.contains(&project), "{r}");
        }
        let body = if link {
            "Symlink-path normalization test."
        } else {
            "Abs-path normalization test."
        };
        let r=s.call(TOOL,json!({"project":project,"mode":"update","content":format!("## PURPOSE\n{body}\n")}));
        assert!(r.contains("updated"), "{r}");
        let r = s.call(TOOL, json!({"project":project_path,"mode":"get"}));
        check(&r, &[body], &["or not indexed"]);
        if link {
            assert!(!r.contains("no_adr"));
        }
    });
}
#[test]
fn absolute() {
    by_path(false);
}
#[test]
fn symlink() {
    by_path(true);
}

/// A record has a file of its own, so writing it leaves the index in delete
/// mode. In WAL mode the update below would fail.
#[test]
fn index_can_be_updated_during_a_read_after_a_record_was_written() {
    indexing(&[], |cache| {
        let parent = TempDir::new();
        let root = parent.0.join("shop");
        fs::create_dir_all(root.join(".codebase-memory")).unwrap();
        fs::write(root.join("pay.py"), "def fee(a):\n    return a\n").unwrap();
        fs::write(root.join(".codebase-memory/adr.md"), "## PURPOSE\nOld.\n")
            .unwrap();
        let s = Server::new();
        let index = || {
            let r = s.call(
                "index_repository",
                json!({"repo_path":root,"name":"shop","mode":"fast"}),
            );
            assert!(r.contains("indexed"), "{r}");
        };
        index();
        let db = rusqlite::Connection::open_with_flags(
            cache.join("shop.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut query = db.prepare("SELECT id FROM nodes").unwrap();
        let mut rows = query.query([]).unwrap();
        assert!(rows.next().unwrap().is_some());

        // The first read moves the old file into the store.
        let get = json!({"project":"shop","mode":"get"});
        check(&s.call(TOOL, get.clone()), &["Old."], &[]);
        fs::remove_file(root.join(".codebase-memory/adr.md")).unwrap();
        check(&s.call(TOOL, get.clone()), &["Old."], &[]);
        let r = s.call(
            TOOL,
            json!({"project":"shop","mode":"update","content":"## PURPOSE\nNew.\n"}),
        );
        assert!(r.contains("updated"), "{r}");
        fs::write(root.join("pay.py"), "def fee(a):\n    return a + 1\n")
            .unwrap();
        index();
        check(&s.call(TOOL, get), &["New."], &["Old."]);
    });
}
