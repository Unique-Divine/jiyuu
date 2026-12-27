use super::coverage_test::{cbm_store_coverage_replace_ex, indexed};
use super::*;
use crate::store_coverage_ffi::{Meta, Row};

const TOOL: &str = "index_status";
const PROJECT: &str = "test-project";
const FRESH: &str = "fresh-project";

fn metadata(s: &Server, p: &str, row: Option<&Row>, meta: &Meta) {
    // SAFETY: both inputs are borrowed through the transaction, with zero or one row.
    let rc = unsafe {
        cbm_store_coverage_replace_ex(
            s.store(),
            c(p).as_ptr(),
            row.map_or(null(), std::ptr::from_ref),
            i32::from(row.is_some()),
            meta,
        )
    };
    assert_eq!(rc, 0);
}
fn status(s: &Server) -> Value {
    inner(&s.call(TOOL, json!({"project":PROJECT,"format":"json"})))
}
#[test]
fn sampled_total() {
    snippet(|s, _| {
        let row = Row {
            fields: [
                c"generated/ignored-0000.js".as_ptr(),
                c"not_indexed_file".as_ptr(),
                c"gitignore".as_ptr(),
            ],
        };
        let generation = indexed(s);
        let mut meta = Meta {
            fields: [
                null(),
                generation.as_ptr(),
                c"fast".as_ptr(),
                c"2026-08-12T00:00:00Z".as_ptr(),
                c"truncated".as_ptr(),
            ],
            version: 1,
            hashes: true,
            stored: 1,
            total: 2500,
            ..Meta::default()
        };
        metadata(s, PROJECT, Some(&row), &meta);
        let brief = &status(s)["not_indexed"];
        assert_eq!(brief["files_count"], 2500);
        assert_eq!(brief["files_omitted"], 2500);
        assert_eq!(brief["truncated"], true);
        assert!(
            brief
                .get("files")
                .is_none_or(|files| files.as_array().unwrap().is_empty())
        );
        let text = content(&s.call(
            TOOL,
            json!({"project":PROJECT,"diagnostics":"full","format":"json"}),
        ));
        let full: Value = serde_json::from_str(&text).unwrap();
        let sample = &full["not_indexed"];
        assert_eq!(sample["files_count"], 2500);
        assert_eq!(sample["files_omitted"], 2499);
        assert_eq!(sample["files"].as_array().unwrap().len(), 1);
        assert!(text.contains("generated/ignored-0000.js"));
        meta.fields[1] = c"stale-generation".as_ptr();
        meta.total = 4000;
        metadata(s, PROJECT, Some(&row), &meta);
        let stale = &status(s)["not_indexed"];
        assert_eq!(stale["files_count"], 1);
        assert_eq!(stale["files_count_relation"], "gte");
        assert_eq!(stale["files_omitted"], 1);
    });
}
#[test]
fn unreadable_count() {
    snippet(|s, _| {
        assert_eq!(status(s)["status"], "ready");
        // SAFETY: the server owns this fixture database for both status requests.
        let db = unsafe {
            rusqlite::Connection::from_handle(store_api::get_db(s.store()))
        }
        .unwrap();
        db.execute_batch("DROP TABLE nodes; DROP TABLE edges;")
            .unwrap();
        let v = status(s);
        assert_eq!(v["status"], "error");
        for key in ["nodes", "edges"] {
            assert!(v[key].as_i64().unwrap_or_default() >= 0);
        }
        check(
            v["hint"].as_str().unwrap(),
            &["could not be read"],
            &["Project is empty"],
        );
    });
}

fn rpc(s: &Server, id: i32, args: Value) -> String {
    let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":TOOL,"arguments":args}});
    s.reply(&req.to_string())
}
#[test]
fn no_project() {
    isolated(|_| {
        assert!(rpc(&Server::new(), 15, json!({})).contains(r#""result""#))
    });
}
#[test]
fn git_metadata() {
    snippet(|s, _| {
        let text = content(&rpc(
            s,
            16,
            json!({"project":PROJECT,"verbose":true,"format":"json"}),
        ));
        check(
            &text,
            &[
                r#""root_path""#,
                r#""git""#,
                r#""is_git":false"#,
                r#""root_exists":true"#,
            ],
            &[],
        );
    });
}
fn verbose(s: &Server, p: &str) -> String {
    content(&s.call(TOOL, json!({"project":p,"verbose":true,"format":"json"})))
}
#[test]
fn missing_checkout() {
    snippet(|s, _| {
        check(
            &verbose(s, PROJECT),
            &[
                r#""freshness""#,
                r#""verdict":"unknown""#,
                r#""indexed_generation""#,
                r#""indexed_checkout_sha":null"#,
                "indexed_checkout_unavailable",
            ],
            &[],
        )
    });
}
#[test]
fn lean() {
    snippet(|s, _| {
        check(
            &status(s).to_string(),
            &[r#""status""#],
            &[
                r#""freshness""#,
                "indexed_checkout_sha",
                "status_available",
                "tracked_changes",
                "untracked_source",
            ],
        )
    });
}

pub(super) fn git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?} {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}
fn freshness(repo: &Path, sha: &str) -> String {
    let s = Server::embedded(FRESH, repo);
    let sha = c(sha);
    let meta = Meta {
        fields: [
            null(),
            c"fresh-generation".as_ptr(),
            c"fast".as_ptr(),
            c"2026-08-11T00:00:00Z".as_ptr(),
            c"complete".as_ptr(),
        ],
        version: 1,
        hashes: true,
        checkout: sha.as_ptr(),
        ..Meta::default()
    };
    metadata(&s, FRESH, None, &meta);
    verbose(&s, FRESH)
}
fn checkout(run: impl FnOnce(&Path)) {
    isolated(|_| {
        let repo = TempDir::new();
        let root = &repo.0;
        git(root, &["init", "-q"]);
        git(root, &["config", "user.email", "test@example.com"]);
        git(root, &["config", "user.name", "Test"]);
        fs::write(root.join(".keep"), "").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "init"]);
        run(root);
    });
}
fn head(repo: &Path) -> String {
    git(repo, &["rev-parse", "HEAD"])
}
fn change(repo: &Path) -> String {
    fs::write(repo.join("tracked.txt"), "v1").unwrap();
    git(repo, &["add", "-f", "--", "tracked.txt"]);
    git(repo, &["commit", "-q", "-m", "add-tracked"]);
    let sha = head(repo);
    fs::write(repo.join("tracked.txt"), "v2").unwrap();
    sha
}
#[test]
fn current() {
    checkout(|repo| {
        check(
            &freshness(repo, &head(repo)),
            &[
                r#""verdict":"current""#,
                "indexed_checkout_current",
                r#""indexed_checkout_sha":""#,
                r#""checkout_sha":""#,
                r#""recommended_action":"use_graph""#,
                r#""status_available":true"#,
                r#""tracked_changes":"#,
                r#""untracked_source":"#,
                r#""count":0"#,
            ],
            &[],
        )
    });
}
#[test]
fn mismatch() {
    checkout(|repo| {
        check(
            &freshness(repo, &"0".repeat(40)),
            &[
                r#""verdict":"stale""#,
                "indexed_checkout_mismatch",
                r#""indexed_checkout_sha":"0000000000000000000000000000000000000000""#,
                r#""checkout_sha":""#,
                r#""recommended_action":"reindex_to_match_checkout""#,
            ],
            &[],
        )
    });
}
#[test]
fn tracked() {
    checkout(|repo| {
        check(
            &freshness(repo, &change(repo)),
            &[
                r#""verdict":"stale""#,
                "tracked_changes_present",
                r#""tracked_changes":"#,
                r#""count":1"#,
                r#""paths":["tracked.txt"]"#,
                r#""truncated":false"#,
            ],
            &["indexed_checkout_current"],
        )
    });
}
#[test]
fn untracked() {
    checkout(|repo| {
        fs::write(repo.join("newfile.txt"), "n").unwrap();
        check(
            &freshness(repo, &head(repo)),
            &[
                r#""verdict":"unknown""#,
                "untracked_not_indexed",
                r#""untracked_source":"#,
                r#""count":1"#,
            ],
            &["indexed_checkout_current"],
        );
    });
}
#[test]
fn mixed() {
    checkout(|repo| {
        let sha = change(repo);
        fs::write(repo.join("untracked.txt"), "n").unwrap();
        check(
            &freshness(repo, &sha),
            &[
                r#""verdict":"stale""#,
                "tracked_changes_present",
                "untracked_not_indexed",
            ],
            &[],
        );
    });
}
#[test]
fn unavailable() {
    isolated(|_| {
        let repo = TempDir::new();
        check(
            &freshness(&repo.0, "0123456789012345678901234567890123456789"),
            &[
                r#""status_available":false"#,
                "status_unavailable",
                r#""verdict":"unknown""#,
                r#""tracked_changes":"#,
                r#""untracked_source":"#,
                r#""count":0"#,
            ],
            &["indexed_checkout_current"],
        );
    });
}
#[test]
fn sample_cap() {
    checkout(|repo| {
        let paths: Vec<_> = (0..17).map(|i| format!("u{i:02}.txt")).collect();
        for file in &paths {
            fs::write(repo.join(file), "u").unwrap();
        }
        let expected = format!(r#""paths":{}"#, json!(&paths[..16]));
        check(
            &freshness(repo, &head(repo)),
            &[
                r#""untracked_source":"#,
                r#""count":17"#,
                r#""truncated":true"#,
                &expected,
            ],
            &[],
        );
    });
}
