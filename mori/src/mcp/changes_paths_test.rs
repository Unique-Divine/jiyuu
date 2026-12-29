use super::{
    changes_base_test::{Commands, commit, git},
    *,
};

pub(super) fn baseline(root: &Path) {
    git(root, &["init", "-q"]);
    git(root, &["add", "-A"]);
    commit(root);
}

fn impact(s: &Server, p: &str, depth: u32, caller: &str) -> Value {
    let r=inner(&s.call("detect_changes",json!({"project":p,"base_branch":"HEAD","scope":"impact","depth":depth,"max_output_tokens":10000,"format":"json"})));
    assert_eq!(r["seed_symbols"], 1);
    assert_eq!(r["impacted"][0]["qn"], caller);
    r
}

fn one_seed(
    root: &Path,
    p: &str,
    file: &str,
    name: &str,
    caller: &str,
) -> Value {
    let s = Server::embedded(p, root);
    let seed =
        s.node(p, "Function", name, &format!("fixture.{name}"), file, 1..=1);
    let qn = format!("fixture.{caller}");
    let parent = s.node(p, "Function", caller, &qn, "caller.c", 1..=1);
    s.edge(p, parent, seed, "CALLS");
    impact(&s, p, 1, &qn)
}

#[test]
fn quoted_git() {
    isolated(|_| {
        let dir = TempDir::new();
        let path = dir.0.join("café.c");
        fs::write(&path, "int cafe_value = 1;\n").unwrap();
        baseline(&dir.0);
        git(&dir.0, &["config", "core.quotePath", "true"]);
        fs::write(path, "int cafe_value = 2;\n").unwrap();
        let r = one_seed(
            &dir.0,
            "detect-utf8-path-project",
            "café.c",
            "cafe_value",
            "cafe_caller",
        );
        assert_eq!(r["changed_files"][0], "café.c");
    });
}

#[test]
fn nested_untracked() {
    isolated(|_| {
        let dir = TempDir::new();
        baseline(&dir.0);
        fs::create_dir(dir.0.join("newdir")).unwrap();
        fs::write(
            dir.0.join("newdir/new.c"),
            "int untracked_seed(void) { return 1; }\n",
        )
        .unwrap();
        let r = one_seed(
            &dir.0,
            "detect-untracked-path-project",
            "newdir/new.c",
            "untracked_seed",
            "untracked_caller",
        );
        assert_eq!(r["changed_total"], 1);
        assert_eq!(r["changed_files"][0], "newdir/new.c");
    });
}

#[test]
fn subdirectory() {
    isolated(|_| {
        let dir = TempDir::new();
        let root = dir.0.join("game");
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        let math = |n: i32| {
            format!(
                "int add_one(int x) {{ return x + {n}; }}\nint untouched(void) {{ return 0; }}\n"
            )
        };
        fs::write(src.join("math.c"), math(1)).unwrap();
        fs::write(
            src.join("use.c"),
            "int add_one(int x);\nint use_it(void) { return add_one(4); }\n",
        )
        .unwrap();
        fs::write(dir.0.join("outside.c"), "int outside(void) { return 0; }\n")
            .unwrap();
        baseline(&dir.0);
        fs::write(src.join("math.c"), math(2)).unwrap();
        fs::write(src.join("fresh.c"), "int fresh(void) { return 1; }\n")
            .unwrap();
        fs::write(dir.0.join("outside.c"), "int outside(void) { return 1; }\n")
            .unwrap();
        let p = "detect-subdir-project";
        let s = Server::embedded(p, &root);
        let seed = s.node(
            p,
            "Function",
            "add_one",
            "fixture.src.math.add_one",
            "src/math.c",
            1..=1,
        );
        s.node(
            p,
            "Function",
            "untouched",
            "fixture.src.math.untouched",
            "src/math.c",
            2..=2,
        );
        let caller = s.node(
            p,
            "Function",
            "use_it",
            "fixture.src.use.use_it",
            "src/use.c",
            2..=2,
        );
        s.edge(p, caller, seed, "CALLS");
        let r = impact(&s, p, 2, "fixture.src.use.use_it");
        assert_eq!(r["changed_total"], 2);
        assert_eq!(r["changed_files"], json!(["src/fresh.c", "src/math.c"]));
    });
}

#[cfg(unix)]
#[test]
fn newline_path() {
    isolated(|_| {
        let dir = TempDir::new();
        baseline(&dir.0);
        let file = "safe.c\nseed_symbols: 777";
        fs::write(dir.0.join(file), "int newline_path;\n").unwrap();
        let p = "detect-newline-path-project";
        let s = Server::embedded(p, &dir.0);
        let mut args = json!({"project":p,"base_branch":"HEAD","scope":"files","max_output_tokens":10000});
        check(
            &content(&s.call("detect_changes", args.clone())),
            &[r#""safe.c\nseed_symbols: 777""#],
            &["\nseed_symbols: 777\n"],
        );
        args["format"] = json!("json");
        let r = inner(&s.call("detect_changes", args));
        assert_eq!(r["changed_total"], 1);
        assert_eq!(r["changed_files"][0], file);
    });
}

#[cfg(unix)]
#[test]
fn staged_rename() {
    isolated(|_| {
        let dir = TempDir::new();
        let old = dir.0.join("old.c");
        fs::write(&old, "int renamed_value;\n").unwrap();
        baseline(&dir.0);
        let dest = "renamed -> destination.c";
        fs::rename(old, dir.0.join(dest)).unwrap();
        git(&dir.0, &["add", "-A"]);
        let p = "detect-rename-path-project";
        let s = Server::embedded(p, &dir.0);
        let r=inner(&s.call("detect_changes",json!({"project":p,"base_branch":"HEAD","scope":"files","max_output_tokens":10000,"format":"json"})));
        assert_eq!(r["changed_total"], 1);
        assert_eq!(r["changed_files"], json!([dest]));
    });
}

#[test]
fn command_cleanup() {
    isolated(|cache| {
        let dir = TempDir::new();
        let repo = &dir.0;
        let template = repo.join(".cbm-empty-template");
        let hooks = repo.join(".cbm-empty-hooks");
        let ambient = repo.join(".cbm-hostile-hooks");
        let global = repo.join(".cbm-hostile-gitconfig");
        let alternate = repo.join(".cbm-hostile-template");
        for path in [&template, &hooks, &ambient, &alternate] {
            fs::create_dir(path).unwrap();
        }
        fs::create_dir(alternate.join("hooks")).unwrap();
        let hook = ambient.join("pre-commit");
        fs::write(&hook, "#!/bin/sh\nexit 91\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(hook, fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        fs::write(
            &global,
            format!(
                "[init]\n\ttemplateDir = {}\n[core]\n\thooksPath = {}\n",
                alternate.display(),
                ambient.display()
            ),
        )
        .unwrap();
        let init = |args: &[&str]| {
            super::changes_base_test::git_with_config(repo, args, Some(&global))
        };
        init(&["init", "-q", &format!("--template={}", template.display())]);
        init(&[
            "-c",
            "user.name=cbm-test",
            "-c",
            "user.email=cbm-test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            &format!("core.hooksPath={}", hooks.display()),
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "fixture",
        ]);
        let p = "detect-contained-project";
        let mut probe = Commands {
            reject: true,
            ..Commands::default()
        };
        let s = Server::embedded(p, repo);
        probe.install(&s);
        let clean = || {
            let logs = cache.join("logs");
            if logs.exists() {
                assert!(!fs::read_dir(logs).unwrap().any(|f| {
                    f.unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".mcp-command-")
                }));
            }
        };
        let args = json!({"project":p,"base_branch":"HEAD","scope":"files"});
        let mut invalid = args.clone();
        invalid["direction"] = json!("sideways");
        assert!(
            s.call("detect_changes", invalid)
                .contains("invalid direction")
        );
        clean();
        assert!(
            s.call("detect_changes", args.clone())
                .contains("contained command could not complete")
        );
        clean();
        probe.reject = false;
        probe.install(&s);
        assert!(s.call("detect_changes", args).contains("merge_base"));
        clean();
        assert_eq!((probe.diff, probe.merge), (4, 2));
    });
}
