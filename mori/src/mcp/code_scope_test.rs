use super::*;

#[test]
fn global_rank() {
    isolated(|root| {
        let p = "search-saturation";
        let s = Server::embedded(p, root);
        let mut noise = String::new();
        for i in 1..=500 {
            noise.push_str(&format!(
                "int COMPLETE_SCAN_NEEDLE_noise_{i} = {i};\n"
            ));
        }
        noise.push_str("int sentinel = 0;\n");
        fs::write(root.join("b_noise.c"), noise).unwrap();
        s.node(
            p,
            "Variable",
            "sentinel",
            "search-saturation.sentinel",
            "b_noise.c",
            501..=501,
        );
        for (file, name, label) in [
            ("a_low.c", "low", "Function"),
            ("z_high.c", "high", "Route"),
        ] {
            fs::write(
                root.join(file),
                format!("int COMPLETE_SCAN_NEEDLE_{name} = 1;\n"),
            )
            .unwrap();
            s.node(p, label, name, &format!("{p}.{name}"), file, 1..=1);
        }
        let mut args = json!({"pattern":"COMPLETE_SCAN_NEEDLE","project":p,"result_limit":1,"raw_limit":1,"max_output_tokens":10000,"format":"json"});
        for _ in 0..3 {
            let r = inner(&s.call("search_code", args.clone()));
            assert_eq!(r["total_grep_matches"], 502);
            assert_eq!(r["total_relation"], "eq");
            assert!(r.get("scan_saturated").is_none());
            assert_eq!(r["total_results"], 2);
            assert_eq!(r["rows"][0][0], "search-saturation.high");
            assert_eq!(r["raw_match_count"], 500);
            assert_eq!(r["raw_next_offset"], 1);
        }
        args["raw_offset"] = json!(499);
        let r = inner(&s.call("search_code", args));
        assert_eq!(r["raw_matches"]["rows"][0][0], "b_noise.c");
        assert_eq!(r["raw_matches"]["rows"][0][1], 500);
        assert_ne!(r["raw_has_more"], true);
    });
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    pub(super) fn cbm_mcp_server_set_search_scan_command_for_test(
        s: Handle,
        command: Text,
    );
}

#[test]
fn partial_failure() {
    isolated(|root| {
        let p = "search-incomplete";
        let cmd = c(&format!(
            "printf '{}/partial.c:1:NEVER_SCANNED\\n'; exit 2",
            root.display()
        ));
        let s = Server::embedded(p, root);
        fs::write(
            root.join("partial.c"),
            "int never_scanned(void) { return 0; }\n",
        )
        .unwrap();
        s.node(
            p,
            "Function",
            "never_scanned",
            "search-incomplete.never_scanned",
            "partial.c",
            1..=1,
        );
        // SAFETY: the server borrows the command until it is dropped.
        unsafe {
            cbm_mcp_server_set_search_scan_command_for_test(s.0, cmd.as_ptr())
        };
        let r = s.call(
            "search_code",
            json!({"pattern":"NEVER_SCANNED","project":p,"format":"json"}),
        );
        error(&r, "search failed");
        assert!(!r.contains("total_grep_matches"));
    });
}

#[test]
fn canonical_files() {
    isolated(|root| {
        let p = "search-folder-scope";
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/main.c"), "int FOLDER_SCOPE_NEEDLE = 1;\n")
            .unwrap();
        let s = Server::embedded(p, root);
        s.node(p, "Folder", "src", "search-folder-scope.src", "src", 0..=0);
        s.node(
            p,
            "Function",
            "len",
            "builtins.len",
            "<python-builtins>",
            1..=1,
        );
        s.node(
            p,
            "File",
            "main.c",
            "search-folder-scope.src.main.c",
            "src/main.c",
            0..=0,
        );
        s.node(
            p,
            "Variable",
            "FOLDER_SCOPE_NEEDLE",
            "search-folder-scope.src.FOLDER_SCOPE_NEEDLE",
            "src/main.c",
            1..=1,
        );
        let r = s.call(
            "search_code",
            json!({"pattern":"FOLDER_SCOPE_NEEDLE","project":p,"format":"json"}),
        );
        success(&r);
        assert!(r.contains("search-folder-scope.src.FOLDER_SCOPE_NEEDLE"));
    });
}

/// Write a stand-in for `tool` into `bin`, and return the `PATH` that finds it.
pub(super) fn stand_in(bin: &TempDir, tool: &str, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let file = bin.0.join(tool);
    fs::write(&file, script).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    format!("{}:/usr/bin:/bin", bin.0.display())
}

fn with_tool(tool: &str, script: &str, run: impl FnOnce(&Path)) {
    let bin = TempDir::new();
    let path = stand_in(&bin, tool, script);
    isolated_with_env(&[("PATH", &path), ("MORI_FAKE_TOOL", tool)], run);
}

#[test]
fn busybox() {
    with_tool(
        "grep",
        r#"#!/bin/sh
for arg in "$@"; do
 case "$arg" in --include*) exit 97 ;; esac
done
if [ -x /usr/bin/grep ]; then exec /usr/bin/grep "$@"; fi
exec /bin/grep "$@"
"#,
        |root| {
            let p = "search-busybox";
            let file = "R&D-main.c";
            fs::write(root.join(file), "int BUSYBOX_GREP_NEEDLE = 1;\n")
                .unwrap();
            let s = Server::embedded(p, root);
            s.node(p, "File", file, "search-busybox.R&D-main.c", file, 0..=0);
            s.node(
                p,
                "Variable",
                "BUSYBOX_GREP_NEEDLE",
                "search-busybox.BUSYBOX_GREP_NEEDLE",
                file,
                1..=1,
            );
            let r=s.call("search_code",json!({"pattern":"BUSYBOX_GREP_NEEDLE","project":p,"file_pattern":"*R&D*.c","format":"json"}));
            success(&r);
            assert_eq!(inner(&r)["total_grep_matches"], 1);
            assert!(content(&r).contains("search-busybox.BUSYBOX_GREP_NEEDLE"));
        },
    );
}

#[test]
fn relative_paths() {
    isolated(|root| {
        let p = "search-fp-path";
        fs::create_dir_all(root.join("src/cli")).unwrap();
        let s = Server::embedded(p, root);
        for (file, name, number) in [
            ("src/main.c", "main.c", 1),
            ("src/cli/watcher.c", "watcher.c", 2),
        ] {
            fs::write(
                root.join(file),
                format!("int FP_PATH_NEEDLE = {number};\n"),
            )
            .unwrap();
            s.node(
                p,
                "File",
                name,
                &format!("{p}.{}", file.replace('/', ".")),
                file,
                0..=0,
            );
        }
        for (pattern, n) in [
            ("src/cli/*.c", 1),
            ("src/**/*.c", 2),
            ("**/cli/*.c", 1),
            ("src/cli/", 1),
            ("watcher.c", 1),
            ("*.c", 2),
            ("lib/*.c", 0),
        ] {
            let r=s.call("search_code",json!({"pattern":"FP_PATH_NEEDLE","project":p,"file_pattern":pattern,"format":"json"}));
            assert_eq!(inner(&r)["total_grep_matches"], n, "{pattern}");
            assert_eq!(
                content(&r).contains("use path_filter"),
                n == 0,
                "{pattern}"
            );
        }
    });
}

#[test]
fn discovery_failures() {
    let run = |root: &Path| {
        let p = "search-find-status";
        let file = root.join("victim.c");
        fs::write(&file, "int FALLBACK_STATUS_NEEDLE = 1;\n").unwrap();
        let s = Server::embedded(p, root);
        let search = |pattern: &str| {
            s.call("search_code",json!({"pattern":pattern,"project":p,"file_pattern":"*.c","format":"json"}))
        };
        if std::env::var_os("MORI_FAKE_TOOL").is_some() {
            error(
                &search("FALLBACK_STATUS_NEEDLE"),
                "complete result set was scanned",
            );
        } else {
            for empty in [false, true] {
                if empty {
                    fs::remove_file(&file).unwrap();
                }
                let r = search("ABSENT_FALLBACK_NEEDLE");
                success(&r);
                assert_eq!(inner(&r)["total_grep_matches"], 0);
                assert_eq!(inner(&r)["total_relation"], "eq");
            }
        }
    };
    if let Some(root) = std::env::var_os("MORI_TOOL_TEST_DIR") {
        return run(root.as_ref());
    }
    with_tool(
        "find",
        "#!/bin/sh\nprintf '%s\\000' \"$1/victim.c\"\nexit 73\n",
        run,
    );
    with_tool("sort", "#!/bin/sh\nexit 74\n", run);
    isolated(run);
}
