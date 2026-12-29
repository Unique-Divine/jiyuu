use super::*;
fn within(root: &Path, file: &Path) -> bool {
    unsafe extern "C" {
        fn cbm_path_within_root(root: Text, file: Text) -> bool;
    }
    // SAFETY: both paths live for the duration of the check.
    unsafe { cbm_path_within_root(path(root).as_ptr(), path(file).as_ptr()) }
}
#[test]
fn within_root() {
    let dir = TempDir::new();
    let root = &dir.0;
    let inside = root.join("inside.c");
    #[cfg(unix)]
    {
        fs::write(&inside, "int x;\n").unwrap();
        let hosts = Path::new("/etc/hosts");
        assert!(within(root, &inside));
        assert!(!within(root, &root.join("../../../../etc/hosts")));
        assert!(!within(root, hosts));
        assert!(within(Path::new("/"), hosts));
    }
    #[cfg(windows)]
    {
        let outside = TempDir::new();
        let target = outside.0.join("outside.c");
        fs::write(&inside, "int inside;\n").unwrap();
        fs::write(&target, "int outside;\n").unwrap();
        let junction = root.join("escape");
        assert!(
            std::process::Command::new("cmd.exe")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(&junction)
                .arg(&outside.0)
                .status()
                .unwrap()
                .success()
        );
        assert!(within(root, &inside));
        assert!(!within(root, &target));
        assert!(!within(root, &junction.join("outside.c")));
        let leaf = root.file_name().unwrap().to_str().unwrap();
        let alias = root.with_file_name(
            if leaf.starts_with(|c: char| c.is_ascii_lowercase()) {
                leaf.to_ascii_uppercase()
            } else {
                leaf.to_ascii_lowercase()
            },
        );
        assert!(within(&alias, &inside));
        let drive = root.ancestors().last().unwrap();
        assert!(drive.has_root());
        assert!(within(drive, &inside));
        fs::remove_dir(junction).unwrap();
    }
}
#[test]
fn broad() {
    isolated(|_| {
        let s = Server::new();
        for (repo, reason) in [("/etc", "too broad"), ("/", "cannot be indexed")]
        {
            let reply = s.call("index_repository", json!({"repo_path":repo}));
            assert!(reply.contains(reason), "{reply}");
        }
    });
}
#[test]
fn allowed() {
    let dir = TempDir::new();
    isolated_with_env(&[("CBM_ALLOWED_ROOT", dir.0.to_str().unwrap())], |_| {
        let allowed = std::env::var("CBM_ALLOWED_ROOT").unwrap();
        let reply=Server::new().reply(&json!({"jsonrpc":"2.0","id":88,"method":"tools/call","params":{"name":"index_repository","arguments":{"repo_path":format!("{allowed}/../..")}}}).to_string());
        assert!(reply.contains("outside the allowed root"), "{reply}");
    });
}
#[test]
fn session() {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |cache| {
        let root = TempDir::new();
        let repo = root.0.join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(repo.join("main.py"), "def main():\n    return 1\n").unwrap();
        let s = Server::new();
        let session = path(&root.0);
        // SAFETY: the server copies the session paths.
        assert!(unsafe {
            super::cross_test::cbm_mcp_server_set_session_context(
                s.0.cast(),
                session.as_ptr(),
                session.as_ptr(),
            )
        });
        let reply=s.reply(r#"{"jsonrpc":"2.0","id":89,"method":"tools/call","params":{"name":"index_repository","arguments":{"repo_path":"repo","mode":"fast"}}}"#);
        check(
            &reply,
            &[],
            &["outside the allowed root", r#""isError":true"#],
        );
        assert!(
            cache
                .join(format!("{}.db", super::index_tools_test::project(&repo)))
                .is_file()
        );
    });
}
#[test]
fn requires_daemon() {
    isolated(|_| {
        let s = Server::new();
        for flag in ["async", "status"] {
            error(
                &s.call(
                    "index_repository",
                    json!({"repo_path":"/nonexistent-2144",(flag):true}),
                ),
                "daemon",
            );
        }
    });
}
#[test]
fn schema() {
    isolated(|_| {
        let reply = Server::new()
            .reply(r#"{"jsonrpc":"2.0","id":2144,"method":"tools/list"}"#);
        check(
            &reply,
            &[
                r#""async":{"type":"boolean""#,
                r#""status":{"type":"boolean""#,
                "per-call deadline",
                "poll with status:true",
            ],
            &[],
        );
    });
}
