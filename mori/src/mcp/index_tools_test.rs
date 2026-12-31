use super::*;
use crate::{
    mcp_server::hooks::{
        cbm_mcp_server_set_config, cbm_mcp_server_set_index_executor,
    },
    settings::ffi::{
        Config, cbm_config_close, cbm_config_delete, cbm_config_open,
        cbm_config_set,
    },
    store_bfs_ffi::{
        Traversal, cbm_store_bfs_with_edge_limit, cbm_store_traverse_free,
    },
};

#[test]
fn edge_limit() {
    isolated(|_| {
        let p = "trace-edge-budget";
        let s = Server::embedded(p, Path::new("/tmp/trace-edge-budget"));
        let hub = s.node(
            p,
            "Function",
            "hub",
            "trace-edge-budget.hub",
            "src/hub.c",
            1..=3,
        );
        for i in 0..2 {
            let name = format!("callee_{i}");
            let id = s.node(
                p,
                "Function",
                &name,
                &format!("{p}.{name}"),
                "src/callee.c",
                i + 1..=i + 2,
            );
            s.edge(p, hub, id, "CALLS");
        }
        for limit in [0, 1] {
            let mut out = Traversal::default();
            // SAFETY: the store, type array and output remain live during traversal.
            let rc = unsafe {
                cbm_store_bfs_with_edge_limit(
                    s.store(),
                    hub,
                    c"outbound".as_ptr(),
                    [c"CALLS".as_ptr()].as_ptr(),
                    1,
                    1,
                    10,
                    limit,
                    &mut out,
                )
            };
            assert_eq!(rc, 0);
            assert_eq!(out.n, 2);
            assert_eq!(out.m, limit);
            assert_eq!(out.edges_truncated, limit == 1);
            assert!(!out.truncated);
            // SAFETY: this fixture owns the traversal and releases it once.
            unsafe { cbm_store_traverse_free(&mut out) };
        }
    });
}

pub(super) fn project(root: &Path) -> String {
    // SAFETY: the path is live through the call, which returns an owned string.
    unsafe { take(cbm_project_name_from_path(path(root).as_ptr())) }
}
fn index(s: &Server, args: Value) -> Value {
    let r = s.call("index_repository", args);
    success(&r);
    let result = inner(&r);
    assert_eq!(result["status"], "indexed");
    result
}

#[test]
fn nested_functions() {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |_| {
        let repo = TempDir::new();
        fs::write(repo.0.join("service.js"),"export class Client { buscar(id) { return id; } }\nexport function factory({ client }) {\n  function inner(id) {\n    return client.buscar(id);\n  }\n  return { inner };\n}\n").unwrap();
        let s = Server::new();
        let r = index(&s, json!({"repo_path":repo.0,"mode":"full"}));
        assert_eq!(r["skipped_count"], 0);
        let p = project(&repo.0);
        for (name, relation) in [("inner", "unknown"), ("factory", "eq")] {
            let r=inner(&s.call("trace_path",json!({"project":p,"function_name":name,"direction":"outbound","format":"json"})));
            assert_eq!(r["callees_total_relation"], relation);
        }
    });
}

#[test]
fn missing_path() {
    isolated(|_| {
        assert!(Server::new().reply(r#"{"jsonrpc":"2.0","id":30,"method":"tools/call","params":{"name":"index_repository","arguments":{}}}"#).contains("required"))
    });
}

fn adr(relative: bool) {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |_| {
        let repo = TempDir::new();
        let (source, marker) = if relative {
            (
                "def main():\n    return helper()\n\ndef helper():\n    return 1\n",
                "Dot-path ADR marker.",
            )
        } else {
            (
                "def main():\n    return 'ok'\n",
                "Store-backed ADR metadata.",
            )
        };
        fs::write(repo.0.join("main.py"), source).unwrap();
        let p = project(&repo.0);
        let s = Server::new();
        let run = || {
            let cwd = std::env::current_dir().unwrap();
            if relative {
                std::env::set_current_dir(&repo.0).unwrap();
            }
            let root = if relative { Path::new(".") } else { &repo.0 };
            let reply = s.call(
                "index_repository",
                json!({"repo_path":root,"mode":"fast"}),
            );
            if relative {
                std::env::set_current_dir(cwd).unwrap();
                assert!(reply.contains(&p));
                assert_ne!(inner(&reply)["project"], "root");
            }
            assert_eq!(inner(&reply)["status"], "indexed");
            reply
        };
        run();
        assert!(s.call("manage_adr",json!({"project":p,"mode":"update","content":format!("## PURPOSE\n{marker}\n")})).contains("updated"));
        let reply = run();
        assert_eq!(inner(&reply)["adr_present"], true);
        if !relative {
            assert!(!reply.contains("adr_hint"));
        }
        check(
            &s.call("manage_adr", json!({"project":p,"mode":"get"})),
            &[marker],
            &["no_adr"],
        );
    });
}
#[test]
fn stored_adr() {
    adr(false);
}
#[test]
fn dot() {
    adr(true);
}

#[test]
fn by_name() {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |_| {
        let repo = TempDir::new();
        fs::write(repo.0.join("main.py"), "def main():\n    return 'ok'\n")
            .unwrap();
        let p = project(&repo.0);
        let s = Server::new();
        index(&s, json!({"repo_path":repo.0,"mode":"fast"}));
        let r = index(&s, json!({"project":p,"mode":"fast"}));
        assert!(!r.to_string().contains("repo_path is required"));
    });
}

#[test]
fn unknown_name() {
    isolated(|_| {
        assert!(
            Server::new()
                .call(
                    "index_repository",
                    json!({"project":"never-indexed-project"})
                )
                .contains("repo_path is required")
        )
    });
}

/// Go code and a README whose text matches it, but names no link.
pub(super) fn docs(repo: &Path) {
    for subject in ["User", "Server", "Cache", "Mail"] {
        let body = "package main\n\n// Parse%sConfig reads the %s config file and returns the parsed %s config.\nfunc Parse%sConfig(path string) (*%sConfig, error) {\n\treturn Load%sConfig(path)\n}\n\n// Load%sConfig loads the %s config from disk and validates it.\nfunc Load%sConfig(path string) (*%sConfig, error) {\n\tcfg := &%sConfig{}\n\tValidate%sConfig(cfg)\n\treturn cfg, nil\n}\n\n// Validate%sConfig checks the %s config for missing fields.\nfunc Validate%sConfig(cfg *%sConfig) bool {\n\treturn cfg != nil\n}\n\ntype %sConfig struct{ Name string }\n";
        fs::write(
            repo.join(format!("{subject}_config.go")),
            body.replace("%s", subject),
        )
        .unwrap();
    }
    fs::write(repo.join("README.md"),"# Mail configuration\n\nThe mail config file is parsed by ParseMailConfig, which loads the mail config from disk and validates the mail config fields before anything reads them. Missing fields fail the validation, and the parsed mail config can be written back to disk afterwards.\n").unwrap();
}

pub(super) struct Settings(pub(super) *mut Config);
impl Drop for Settings {
    fn drop(&mut self) {
        // SAFETY: the server borrowing these settings has been dropped.
        unsafe { cbm_config_close(self.0) };
    }
}
impl Settings {
    fn set(&self, value: Option<&CStr>) {
        let key = c"doc_candidates".as_ptr();
        // SAFETY: all setting strings remain live for the call.
        let rc = unsafe {
            match value {
                Some(v) => cbm_config_set(self.0, key, v.as_ptr()),
                None => cbm_config_delete(self.0, key),
            }
        };
        assert_eq!(rc, 0);
    }
}

fn configured(run: impl FnOnce(&Server, &Settings, &Path, &Path)) {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |cache| {
        let repo = TempDir::new();
        // SAFETY: the isolated cache path is borrowed only during open.
        let settings =
            Settings(unsafe { cbm_config_open(path(cache).as_ptr()) });
        assert!(!settings.0.is_null());
        let s = Server::new();
        // SAFETY: the server borrows the config until shutdown.
        cbm_mcp_server_set_config(
            unsafe { s.0.cast::<crate::mcp_server::Server>().as_mut() },
            settings.0.cast(),
        );
        run(&s, &settings, cache, &repo.0);
    });
}

fn rows(s: &Server, cache: &Path, repo: &Path, mut args: Value) -> i64 {
    let project_db = || {
        fs::read_dir(cache)
            .unwrap()
            .map(|f| f.unwrap().path())
            .find(|file| {
                file.extension().is_some_and(|ext| ext == "db")
                    && !matches!(
                        file.file_name().unwrap().to_str(),
                        Some("_config.db" | "activity.db")
                    )
            })
    };
    if let Some(file) = project_db() {
        for path in [
            file.with_extension("db-wal"),
            file.with_extension("db-shm"),
            file,
        ] {
            if path.exists() {
                fs::remove_file(path).unwrap();
            }
        }
    }
    args["repo_path"] = json!(repo);
    index(s, args);
    let db = Db::open(&project_db().unwrap());
    // SAFETY: the borrowed SQLite connection is dropped before db.
    let conn =
        unsafe { rusqlite::Connection::from_handle(store_api::get_db(db.0)) }
            .unwrap();
    let exists:bool=conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name='doc_link_candidates'",[],|r|r.get(0)).unwrap();
    if exists {
        conn.query_row("SELECT count(*) FROM doc_link_candidates", [], |r| {
            r.get(0)
        })
        .unwrap()
    } else {
        0
    }
}

#[test]
fn candidates() {
    configured(|s, cfg, cache, repo| {
        docs(repo);
        let count = |args| rows(s, cache, repo, args);
        assert_eq!(count(json!({"doc_candidates":false})), 0);
        assert!(count(json!({})) > 0);
        cfg.set(Some(c"false"));
        assert_eq!(count(json!({})), 0);
        assert!(count(json!({"doc_candidates":true})) > 0);
    });
}

#[test]
fn mode() {
    configured(|s, cfg, cache, repo| {
        docs(repo);
        let count = |args| rows(s, cache, repo, args);
        let moderate = json!({"mode":"moderate"});
        assert_eq!(count(moderate.clone()), 0);
        assert!(count(json!({"mode":"moderate","doc_candidates":true})) > 0);
        cfg.set(Some(c"true"));
        assert!(count(moderate.clone()) > 0);
        cfg.set(Some(c"maybe"));
        assert_eq!(count(moderate), 0);
        assert!(count(json!({})) > 0);
    });
}

#[test]
fn forwarding() {
    unsafe extern "C" fn capture(
        ctx: Handle,
        _repo: Text,
        args: Text,
        _async: bool,
    ) -> *mut c_char {
        // SAFETY: the caller lends the capture buffer and arguments for this call.
        unsafe {
            (&*ctx.cast::<Mutex<Vec<CString>>>())
                .lock()
                .unwrap()
                .push(CStr::from_ptr(args).to_owned());
            crate::protocol::native::cbm_mcp_text_result(
                cr#"{"status":"indexed"}"#.as_ptr(),
                false,
            )
        }
    }
    configured(|s, cfg, _, repo| {
        let calls = Mutex::new(Vec::<CString>::new());
        // SAFETY: the callback is cleared before its stack buffer goes out of scope.
        cbm_mcp_server_set_index_executor(
            unsafe { s.0.cast::<crate::mcp_server::Server>().as_mut() },
            Some(capture),
            std::ptr::from_ref(&calls).cast_mut().cast(),
        );
        let forwarded = |mut args: Value| {
            args["repo_path"] = json!(repo);
            s.call("index_repository", args);
        };
        let expect = |args, expected: Option<bool>| {
            forwarded(args);
            let mut calls = calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            let raw = calls.pop().unwrap();
            let data = crate::request::Arguments::parse(&raw)
                .unwrap_or_else(|_| panic!("invalid captured arguments"));
            assert_eq!(
                data.keys().filter(|key| *key == "doc_candidates").count(),
                usize::from(expected.is_some())
            );
            assert_eq!(
                data.get("doc_candidates").map(|v| v.get()),
                expected.map(|v| if v { "true" } else { "false" })
            );
        };
        expect(json!({}), None);
        expect(json!({"mode":"moderate"}), None);
        expect(json!({"doc_candidates":false}), Some(false));
        expect(json!({"mode":"fast","doc_candidates":true}), Some(true));
        expect(json!({"doc_candidates":"yes"}), None);
        cfg.set(Some(c"true"));
        expect(json!({"mode":"fast"}), Some(true));
        expect(json!({"doc_candidates":false}), Some(false));
        cfg.set(Some(c"off"));
        expect(json!({}), Some(false));
        cfg.set(Some(c"maybe"));
        expect(json!({}), None);
        cfg.set(None);
        expect(json!({}), None);
        // SAFETY: the server is live and the final call has returned.
        cbm_mcp_server_set_index_executor(
            unsafe { s.0.cast::<crate::mcp_server::Server>().as_mut() },
            None,
            null_mut(),
        );
    });
}
