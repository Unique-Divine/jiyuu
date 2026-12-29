use super::*;

fn invoke(s: &Server, id: u32, args: Value) -> String {
    s.reply(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"detect_changes","arguments":args}}).to_string())
}

#[test]
fn no_project() {
    isolated(|_| {
        assert!(
            invoke(&Server::new(), 35, json!({}))
                .contains("missing required argument: project")
        )
    });
}

#[test]
fn unknown_project() {
    isolated(|_| {
        let r = Server::new().call(
            "detect_changes",
            json!({"project":"cbm-no-such-project-zzz"}),
        );
        check(&r, &["or not indexed", "hint"], &[]);
    });
}

pub(super) fn commit(repo: &Path) {
    git(
        repo,
        &[
            "-c",
            "user.name=cbm-test",
            "-c",
            "user.email=cbm-test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "fixture",
        ],
    );
}

#[test]
fn invalid_base() {
    isolated(|_| {
        let repo = TempDir::new();
        git(&repo.0, &["init", "-q"]);
        commit(&repo.0);
        let p = "detect-invalid-base-project";
        let r=Server::embedded(p,&repo.0).call("detect_changes",json!({"project":p,"base_branch":"refs/heads/cbm-base-that-does-not-exist","scope":"files","format":"json"}));
        assert_eq!(serde_json::from_str::<Value>(&r).unwrap()["isError"], true);
    });
}

fn base(
    branch: &str,
    origin: bool,
    explicit: Option<&str>,
    expected: Option<&str>,
) {
    isolated(|_| {
        let dir = TempDir::new();
        let repo = &dir.0;
        git(repo, &["init", "-q"]);
        git(
            repo,
            &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
        );
        fs::write(repo.join("base.c"), "int base_value = 1;\n").unwrap();
        git(repo, &["add", "base.c"]);
        commit(repo);
        if origin {
            let remote = format!("refs/remotes/origin/{branch}");
            git(repo, &["update-ref", &remote, "HEAD"]);
            git(repo, &["symbolic-ref", "refs/remotes/origin/HEAD", &remote]);
        }
        git(repo, &["checkout", "-q", "-b", "feature"]);
        fs::write(repo.join("feature.c"), "int feature_value = 2;\n").unwrap();
        git(repo, &["add", "feature.c"]);
        commit(repo);
        let p = "detect-default-base-project";
        let mut args = json!({"project":p,"scope":"files","format":"json"});
        if let Some(name) = explicit {
            args["base_branch"] = json!(name);
        }
        let r = Server::embedded(p, repo).call("detect_changes", args);
        if let Some(name) = expected {
            success(&r);
            let data = inner(&r);
            assert_eq!(data["base"], name);
            assert!(
                data["changed_files"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("feature.c"))
            );
        } else {
            error(&r, "origin/HEAD");
            assert!(content(&r).contains("\"main\""));
        }
    });
}

#[test]
fn remote_head() {
    base("trunk", true, None, Some("origin/trunk"));
}

#[test]
fn master() {
    base("master", false, None, Some("master"));
}

#[test]
fn explicit_base() {
    base("trunk", true, Some("trunk"), Some("trunk"));
}

#[test]
fn missing_default() {
    base("develop", false, None, None);
}

#[test]
fn option_like() {
    isolated(|_| {
        let r = invoke(
            &Server::new(),
            77,
            json!({"project":"p","base_branch":"--output=/tmp/cbm_pwn"}),
        );
        assert!(r.contains("invalid characters"));
    });
}

#[cfg(windows)]
#[test]
fn windows_branches() {
    isolated(|_| {
        let s = Server::new();
        for branch in ["topic%PATH%", "topic!name!", "topic^name"] {
            let r = invoke(&s, 78, json!({"project":"p","base_branch":branch}));
            assert!(r.contains("base_branch contains invalid characters"));
        }
    });
}

#[cfg(windows)]
#[test]
fn windows_roots() {
    isolated(|_| {
        let p = "windows-cmd-root-validation";
        let mut probe = Commands::default();
        let s = Server::new();
        // SAFETY: the server copies the project name.
        unsafe { cbm_mcp_server_set_project(s.0, c(p).as_ptr()) };
        probe.install(&s);
        for root in [
            r"C:\cbm-root-%PATH%",
            r"C:\cbm-root-!name!",
            r"C:\cbm-root-^name",
        ] {
            upsert(s.store(), p, Path::new(root));
            let r = s.call(
                "detect_changes",
                json!({"project":p,"base_branch":"main"}),
            );
            assert!(r.contains("project path contains invalid characters"));
            assert_eq!((probe.diff, probe.merge), (0, 0));
        }
    });
}

#[derive(Default)]
pub(super) struct Commands {
    pub(super) reject: bool,
    pub(super) merge: usize,
    pub(super) diff: usize,
}

impl Commands {
    pub(super) fn install(&mut self, s: &Server) {
        unsafe extern "C" fn probe(ctx: Handle, command: Text) -> bool {
            // SAFETY: the live command and probe are lent for synchronous dispatch.
            let (counts, cmd) = unsafe {
                (&mut *ctx.cast::<Commands>(), CStr::from_ptr(command))
            };
            if cmd.to_string_lossy().contains("merge-base") {
                counts.merge += 1;
                !counts.reject
            } else {
                counts.diff += 1;
                true
            }
        }
        // SAFETY: this server is live and the caller keeps the probe in place.
        unsafe {
            crate::mcp_server::hooks::cbm_mcp_server_set_command_test_hook(
                s.0.cast::<crate::mcp_server::Server>().as_mut(),
                Some(probe),
                std::ptr::from_mut(self).cast(),
            )
        };
    }
}

pub(super) fn git(repo: &Path, args: &[&str]) {
    git_with_config(repo, args, None)
}
pub(super) fn git_with_config(
    repo: &Path,
    args: &[&str],
    global: Option<&Path>,
) {
    let mut git = std::process::Command::new("git");
    if let Some(config) = global {
        git.env("GIT_CONFIG_GLOBAL", config);
    }
    let empty = repo.join(".cbm-empty-gitconfig");
    fs::write(&empty, []).unwrap();
    let result = git
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", &empty)
        .env("GIT_CONFIG_SYSTEM", &empty)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_COUNT", "0")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{args:?}: {result:?}");
}
