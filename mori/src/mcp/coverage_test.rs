use super::*;
use crate::store_coverage_ffi::{Meta, Row};
use sha2::{Digest, Sha256};

const TOOL: &str = "check_index_coverage";
const PROJECT: &str = "test-project";
const READ: &str = "read_source_and_reindex";
const BEST: &str = "use_graph_with_best_effort_caveat";

pub(super) fn hash(
    s: &Server,
    p: &str,
    file: &str,
    value: &str,
    time: i64,
    size: i64,
) {
    unsafe extern "C" {
        fn cbm_store_upsert_file_hash(
            s: Handle,
            p: Text,
            file: Text,
            hash: Text,
            mtime: i64,
            size: i64,
        ) -> i32;
    }
    // SAFETY: the store copies these strings during the call.
    let rc = unsafe {
        cbm_store_upsert_file_hash(
            s.store(),
            c(p).as_ptr(),
            c(file).as_ptr(),
            c(value).as_ptr(),
            time,
            size,
        )
    };
    assert_eq!(rc, 0);
}
unsafe extern "C" {
    pub(super) fn cbm_store_coverage_replace_ex(
        s: Handle,
        p: Text,
        rows: *const Row,
        n: i32,
        meta: *const Meta,
    ) -> i32;
}
pub(super) fn replace(s: &Server, p: &str, records: &[(&str, &str, &str)]) {
    let strings: Vec<_> = records
        .iter()
        .map(|&(file, kind, detail)| [file, kind, detail].map(c))
        .collect();
    let rows: Vec<_> = strings
        .iter()
        .map(|fields| Row {
            fields: fields.each_ref().map(|v| v.as_ptr()),
        })
        .collect();
    // SAFETY: strings and rows outlive the transaction.
    let rc = unsafe {
        cbm_store_coverage_replace_ex(
            s.store(),
            c(p).as_ptr(),
            rows.as_ptr(),
            rows.len() as i32,
            null(),
        )
    };
    assert_eq!(rc, 0);
}

#[test]
fn beyond_cap() {
    isolated(|dir| {
        let p = "coverage-cap-regression";
        let s = Server::embedded(p, dir);
        let paths: Vec<_> =
            (0..502).map(|i| format!("src/partial-{i:04}.c")).collect();
        let rows: Vec<_> = paths
            .iter()
            .enumerate()
            .map(|(i, file)| {
                hash(&s, p, file, "fixture", i as i64 + 1, 10);
                (
                    file.as_str(),
                    "parse_partial",
                    if i == 501 { "777-790" } else { "1-2" },
                )
            })
            .collect();
        replace(&s, p, &rows);
        check(
            &content(&s.call(
                "index_status",
                json!({"project":p,"diagnostics":"full","format":"json"}),
            )),
            &[r#""truncated":true"#],
            &["src/partial-0501.c"],
        );
        let text = content(&s.call(
            TOOL,
            json!({"project":p,"paths":["src/partial-0501.c"],"format":"json"}),
        ));
        check(
            &text,
            &[
                "src/partial-0501.c",
                r#""status":"partial""#,
                r#""start":777"#,
                r#""end":790"#,
            ],
            &[r#""detail":"777-790""#],
        );
    });
}

#[test]
fn exact_paths() {
    isolated(|dir| {
        let p = "coverage-path-page";
        let s = Server::embedded(p, dir);
        hash(&s, p, "path-00.c", "fixture", 1, 1);
        replace(&s, p, &[("path-00.c", "parse_partial", "11-19,27")]);
        let mut rows = std::ptr::null_mut();
        let mut count = 0;
        // SAFETY: both outputs are initialized by the store and freed with their reported count.
        unsafe {
            assert_eq!(
                store_api::coverage_get_path(
                    s.store(),
                    c(p).as_ptr(),
                    c"path-00.c".as_ptr(),
                    &mut rows,
                    &mut count
                ),
                0
            );
            store_api::free_coverage(rows, count);
        }
        assert_eq!(count, 1);
        let paths: Vec<_> = (0..25).map(|i| format!("path-{i:02}.c")).collect();
        let mut args = json!({"project":p,"paths":paths,"format":"json"});
        let text = content(&s.call(TOOL, args.clone()));
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["path_total"], 25);
        assert_eq!(v["path_returned"], 20);
        assert_eq!(v["path_has_more"], true);
        assert_eq!(v["path_next_offset"], 20);
        assert_eq!(v["paths"].as_array().unwrap().len(), 20);
        check(
            &text,
            &[r#""start":11"#],
            &[r#""detail":"11-19,27""#, "path-20.c"],
        );
        args["path_offset"] = json!(20);
        args["diagnostics"] = json!("full");
        let text = content(&s.call(TOOL, args));
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["path_returned"], 5);
        assert_eq!(v["path_has_more"], false);
        assert_eq!(v["paths"].as_array().unwrap().len(), 5);
        assert!(text.contains("path-20.c"));
        let full=content(&s.call(TOOL,json!({"project":p,"paths":["path-00.c"],"diagnostics":"full","format":"json"})));
        assert!(full.contains(r#""detail":"11-19,27""#));
    });
}
#[test]
fn markers() {
    isolated(|dir| {
        let p = "coverage-marker";
        let s = Server::embedded(p, dir);
        let wide = (0..300)
            .map(|i| {
                let n = i * 3 + 1;
                format!("{n}-{n}")
            })
            .collect::<Vec<_>>()
            .join(",");
        let records = [
            ("src/marked.c", "parse_partial", "3-4,9-9,+12"),
            ("src/plain.c", "parse_partial", "3-4,9-9"),
            ("src/wide.c", "parse_partial", wide.as_str()),
        ];
        for (i, (file, _, _)) in records.iter().enumerate() {
            hash(&s, p, file, "fixture", i as i64 + 1, 10);
        }
        replace(&s, p, &records);
        let query =
            |file: &str| {
                content(&s.call(
                    TOOL,
                    json!({"project":p,"paths":[file],"format":"json"}),
                ))
            };
        let truncated = r#""ranges_truncated":true"#;
        check(
            &query("src/marked.c"),
            &[r#""start":3"#, r#""start":9"#, truncated],
            &[r#""start":12"#],
        );
        check(&query("src/plain.c"), &[r#""start":3"#], &[truncated]);
        assert!(query("src/wide.c").contains(truncated));
    });
}
#[test]
fn ranges() {
    snippet(|s, _| {
        for file in ["main.go", "src/skip.c"] {
            hash(s, PROJECT, file, "", 0, 0);
        }
        replace(
            s,
            PROJECT,
            &[
                ("main.go", "parse_partial", "3-4,9"),
                ("generated", "not_indexed_dir", "excluded subtree"),
                ("src/skip.c", "oversized", "file exceeds cap"),
            ],
        );
        let text=content(&s.call(TOOL,json!({"project":PROJECT,"paths":["main.go","generated/pkg/a.c","../escape.c"],"scopes":["."],"format":"json"})));
        check(
            &text,
            &[
                r#""path":"main.go""#,
                r#""status":"partial""#,
                r#""start":3"#,
                r#""end":4"#,
                r#""start":9"#,
                "generated/pkg/a.c",
                "not_indexed_dir",
                "outside_project",
                "src/skip.c",
                "file exceeds cap",
                "best_effort",
            ],
            &[],
        );
    });
}
#[test]
fn scope_labels() {
    snippet(|s, _| {
        let labels = ["alpha/one", "bravo/two", "charl/tri"];
        let v = inner(&s.call(
            TOOL,
            json!({"project":PROJECT,"scopes":labels,"format":"json"}),
        ));
        let scopes = v["scopes"].as_array().unwrap();
        assert_eq!(scopes.len(), 3);
        for (scope, label) in scopes.iter().zip(labels) {
            assert_eq!(scope["scope"], label);
        }
    });
}

pub(super) fn indexed(s: &Server) -> CString {
    let mut out = crate::store_projects_ffi::Project::default();
    // SAFETY: copy the generation before releasing the project fields.
    unsafe {
        assert_eq!(
            store_api::get_project(
                s.store(),
                c"test-project".as_ptr(),
                &mut out
            ),
            0
        );
        assert!(!out.indexed_at.is_null());
        let value = CStr::from_ptr(out.indexed_at).to_owned();
        store_api::project_free_fields(&mut out);
        value
    }
}
fn meta(s: &Server, generation: &CStr, truncated: bool) {
    let (status, stored, total) = if truncated {
        (c"truncated", 2000, 2001)
    } else {
        (c"complete", 0, 0)
    };
    let m = Meta {
        fields: [
            null(),
            generation.as_ptr(),
            c"fast".as_ptr(),
            c"2026-07-12T00:00:00Z".as_ptr(),
            status.as_ptr(),
        ],
        stored,
        total,
        version: 1,
        hashes: true,
        ..Meta::default()
    };
    // SAFETY: metadata stays live during the call, and there are no rows.
    assert_eq!(
        unsafe {
            cbm_store_coverage_replace_ex(
                s.store(),
                c"test-project".as_ptr(),
                null(),
                0,
                &m,
            )
        },
        0
    );
}
fn info(root: &Path) -> (i64, i64) {
    let m = fs::metadata(root.join("main.go")).unwrap();
    let time = m
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    (time.as_nanos() as i64, m.len() as i64)
}
fn record(s: &Server, root: &Path, real_content: bool, real_time: bool) {
    let bytes = if real_content {
        fs::read(root.join("main.go")).unwrap()
    } else {
        b"other bytes".to_vec()
    };
    let (time, size) = info(root);
    hash(
        s,
        PROJECT,
        "main.go",
        &format!("{:x}", Sha256::digest(bytes)),
        if real_time {
            time
        } else {
            time - 1_000_000_000
        },
        size,
    );
}
fn coverage(s: &Server) -> Value {
    inner(&s.call(
        TOOL,
        json!({"project":PROJECT,"paths":["main.go"],"format":"json"}),
    ))
}
fn scoped(s: &Server) -> String {
    content(&s.call(TOOL,json!({"project":PROJECT,"paths":["main.go"],"scopes":["."],"format":"json"})))
}

#[test]
fn truncated_catalog() {
    snippet(|s, root| {
        record(s, root, true, true);
        meta(s, &indexed(s), true);
        let v: Value = serde_json::from_str(&scoped(s)).unwrap();
        let path = &v["paths"][0];
        assert_eq!(path["status"], "no_recorded_issue");
        assert_eq!(path["freshness"], "metadata_match");
        assert_eq!(path["recommended_action"], BEST);
        assert_eq!(v["scopes"][0]["status"], "coverage_unavailable");
    });
}
#[test]
fn indexer_mtime() {
    snippet(|s, root| {
        let (time, size) = info(root);
        hash(s, PROJECT, "main.go", "", time, size);
        assert_eq!(coverage(s)["paths"][0]["freshness"], "metadata_match");
        let seconds = time / 1_000_000_000 * 1_000_000_000;
        if seconds != time {
            hash(s, PROJECT, "main.go", "", seconds, size);
            assert_eq!(coverage(s)["paths"][0]["freshness"], "metadata_changed");
        }
    });
}
#[test]
fn stale_generation() {
    snippet(|s, _| {
        meta(s, c"stale-generation", false);
        check(
            &coverage(s).to_string(),
            &[
                r#""generation_matches":false"#,
                r#""status":"coverage_unavailable""#,
                r#""recommended_action":"read_source_and_reindex""#,
            ],
            &[],
        );
    });
}
#[test]
fn changed_metadata() {
    snippet(|s, _| {
        meta(s, &indexed(s), false);
        hash(s, PROJECT, "main.go", "fixture", 0, 0);
        check(
            &coverage(s).to_string(),
            &[
                r#""generation_matches":true"#,
                r#""freshness":"metadata_changed""#,
                r#""recommended_action":"read_source_and_reindex""#,
            ],
            &[],
        );
    });
}
#[test]
fn verified_content() {
    snippet(|s, root| {
        meta(s, &indexed(s), false);
        for (bytes, time, freshness, action) in [
            (false, true, "content_changed", READ),
            (true, true, "metadata_match", BEST),
            (true, false, "content_match", BEST),
            (false, false, "metadata_changed", READ),
        ] {
            record(s, root, bytes, time);
            let path = &coverage(s)["paths"][0];
            assert_eq!(path["freshness"], freshness);
            assert_eq!(path["recommended_action"], action);
            assert_eq!(path["content_verified"], true);
        }
        let (time, size) = info(root);
        for (mtime, len, freshness) in
            [(0, 0, "metadata_changed"), (time, size, "metadata_match")]
        {
            hash(s, PROJECT, "main.go", "fixture", mtime, len);
            let path = &coverage(s)["paths"][0];
            assert_eq!(path["freshness"], freshness);
            assert_ne!(path["content_verified"], true);
            if len != 0 {
                assert_eq!(path["recommended_action"], READ);
            }
        }
    });
}
fn order(s: &Server) -> Value {
    inner(&s.call("get_code_snippet",json!({"project":PROJECT,"qualified_name":"test-project.cmd.server.main.ProcessOrder","format":"json"})))
}
#[test]
fn drift() {
    snippet(|s, root| {
        record(s, root, false, true);
        let v = order(s);
        assert!(!v["source"].as_str().unwrap().contains("func"));
        assert_eq!(v["source_drift"], true);
        assert_eq!(v["freshness"], "content_changed");
        assert_eq!(v["recommended_action"], "reindex_then_retry");
        assert_eq!(v["content_verified"], true);
        for time in [false, true] {
            record(s, root, true, time);
            let v = order(s);
            assert!(v["source"].as_str().unwrap().contains("func ProcessOrder"));
            assert!(v.get("source_drift").is_none());
            assert_eq!(v["content_verified"], true);
        }
        hash(s, PROJECT, "main.go", "", 0, 0);
        let v = order(s);
        assert!(v["source"].as_str().unwrap().contains("func ProcessOrder"));
        assert_ne!(v["content_verified"], true);
    });
}
#[test]
fn captured_bytes() {
    unsafe extern "C" fn rewrite(ctx: Handle, _: Text) {
        // SAFETY: the caller retains this path until the hook is removed.
        let file = unsafe { &*ctx.cast::<std::path::PathBuf>() };
        let _ = fs::write(
            file,
            "package main\n\n// a\n// b\n// c\n// d\nfunc Intruder() {\n}\n",
        );
    }
    unsafe extern "C" {
        fn cbm_mcp_server_set_snippet_capture_test_hook(
            s: Handle,
            hook: Option<unsafe extern "C" fn(Handle, Text)>,
            ctx: Handle,
        );
    }
    snippet(|s, root| {
        record(s, root, true, true);
        let mut file = root.join("main.go");
        // SAFETY: only this synchronous request uses the installed callback.
        let v = unsafe {
            cbm_mcp_server_set_snippet_capture_test_hook(
                s.0,
                Some(rewrite),
                std::ptr::from_mut(&mut file).cast(),
            );
            let v = order(s);
            cbm_mcp_server_set_snippet_capture_test_hook(
                s.0,
                None,
                std::ptr::null_mut(),
            );
            v
        };
        assert_eq!(v["content_verified"], true);
        check(
            v["source"].as_str().unwrap(),
            &["func ProcessOrder"],
            &["Intruder"],
        );
        assert_eq!(order(s)["source_drift"], true);
    });
}

#[test]
fn publication() {
    snippet(|s, root| {
        meta(s, c"coverage-run-1", false);
        record(s, root, true, true);
        let generation = || {
            let mut buf = [0; 96];
            // SAFETY: the buffer is writable and the generation is terminated on success.
            unsafe {
                assert_eq!(
                    store_api::generation(
                        s.store(),
                        buf.as_mut_ptr(),
                        buf.len()
                    ),
                    0
                );
                CStr::from_ptr(buf.as_ptr()).to_str().unwrap().to_owned()
            }
        };
        let before = generation();
        let v = coverage(s);
        assert!(v["paths"].get(0).is_some());
        assert_eq!(v["metadata"]["store_generation"], before);
        assert_eq!(order(s)["store_generation"], before);
        upsert(s.store(), PROJECT, root);
        let after = generation();
        assert_ne!(after, before);
        let v = coverage(s);
        assert!(v["paths"].get(0).is_some());
        assert_eq!(v["metadata"]["store_generation"], after);
        assert_eq!(v["metadata"]["generation"], "coverage-run-1");
    });
}
#[test]
fn lookup_error() {
    snippet(|s, _| {
        meta(s, &indexed(s), false);
        // SAFETY: the fixture owns the connection through this schema change.
        let db = unsafe {
            rusqlite::Connection::from_handle(store_api::get_db(s.store()))
        }
        .unwrap();
        db.execute_batch(
            "ALTER TABLE index_coverage RENAME COLUMN detail TO broken_detail;",
        )
        .unwrap();
        check(
            &scoped(s),
            &[
                r#""coverage_lookup":"error""#,
                r#""status":"coverage_unavailable""#,
            ],
            &[r#""status":"no_recorded_issue""#],
        );
    });
}
#[test]
fn parse_gap() {
    isolated(|dir| {
        let p = "coverage-priority";
        let s = Server::embedded(p, dir);
        hash(&s, p, "mixed.js", "fixture", 0, 0);
        for (kind, status) in [
            ("parse_partial", "partial"),
            ("parse_unusable", "unusable"),
            ("oversized", "skipped"),
            ("not_indexed_file", "excluded"),
        ] {
            replace(
                &s,
                p,
                &[
                    ("mixed.js", "unresolved_calls", "[]"),
                    ("mixed.js", kind, "1-2"),
                ],
            );
            let v = inner(&s.call(
                TOOL,
                json!({"project":p,"paths":["mixed.js"],"format":"json"}),
            ));
            assert_eq!(v["paths"][0]["status"], status);
            assert_eq!(v["paths"][0]["coverage"].as_array().unwrap().len(), 2);
        }
    });
}
