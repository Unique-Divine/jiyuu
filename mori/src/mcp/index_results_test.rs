use super::*;
use crate::index_supervision::worker::{Violation, WorkerResult};

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Facts {
    existed: bool,
    published: bool,
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mem_budget() -> usize;
    fn cbm_mem_set_budget_for_tests(n: usize);
    fn cbm_mcp_supervised_result_disposition(
        status: i32,
        r: *const WorkerResult,
    ) -> i32;
    fn cbm_mcp_index_request_facts_begin(args: Text, facts: *mut Facts);
    fn cbm_mcp_index_request_facts_record(
        facts: *mut Facts,
        r: *const WorkerResult,
    );
    fn cbm_mcp_index_worker_resource_response(
        args: Text,
        r: *const WorkerResult,
        facts: *const Facts,
    ) -> *mut c_char;
}

fn generation(repo: &Path, second: bool) {
    for i in 0..64 {
        let mut body =
            format!("package main\n\nfunc F{i:02}() int {{\n\treturn {i}\n}}\n");
        if second {
            body.push_str(&format!(
                "\nfunc G{i:02}() int {{\n\treturn F{i:02}() + 1\n}}\n"
            ));
        }
        fs::write(repo.join(format!("f{i:02}.go")), body).unwrap();
    }
}

#[test]
fn memory_budget() {
    indexing(
        &[("CBM_INDEX_SUPERVISOR", "0"), ("CBM_WORKERS", "4")],
        |cache| {
            let dir = TempDir::new();
            generation(&dir.0, false);
            let s = Server::new();
            let index =
                || s.call("index_repository", json!({"repo_path":dir.0}));
            let first = inner(&index());
            assert_eq!(first["status"], "indexed");
            let n = first["nodes"].as_u64().unwrap();
            assert!(n > 0);
            let p = first["project"].as_str().unwrap();
            let size =
                || fs::metadata(cache.join(format!("{p}.db"))).unwrap().len();
            let before = size();
            assert!(before > 0);
            generation(&dir.0, true);
            // SAFETY: this isolated child alone changes the process memory budget.
            let result = unsafe {
                let saved = cbm_mem_budget();
                cbm_mem_set_budget_for_tests(1024 * 1024);
                let r = index();
                cbm_mem_set_budget_for_tests(saved);
                r
            };
            error(&result, "over_memory_budget");
            let r = inner(&result);
            assert_eq!(r["status"], "error");
            assert_eq!(r["reason"], "over_memory_budget");
            assert_eq!(r["previous_index"], "preserved");
            check(
                r["hint"].as_str().unwrap(),
                &["CBM_MEM_BUDGET_MB", "STOPPED"],
                &[],
            );
            assert_eq!(r["budget_mb"], 1);
            for key in ["peak_rss_mb", "suggested_budget_mb"] {
                assert!(r[key].as_u64().unwrap() > 1);
            }
            assert_eq!(size(), before);
            let status = content(&s.call("index_status", json!({"project":p})));
            assert_eq!(
                status
                    .split_once("\nnodes: ")
                    .unwrap()
                    .1
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap(),
                n
            );
        },
    );
}

fn blank() -> WorkerResult {
    // SAFETY: all fields are numeric, boolean or nullable pointers.
    unsafe { std::mem::zeroed() }
}

fn disposition(status: i32, result: &WorkerResult) -> i32 {
    // SAFETY: the live result is borrowed for classification only.
    unsafe { cbm_mcp_supervised_result_disposition(status, result) }
}

#[test]
fn unsafe_terminal() {
    let mut r = blank();
    r.tree_quiesced = true;
    r.response = cr#"{"status":"indexed"}"#.as_ptr().cast_mut();
    assert_eq!(disposition(0, &r), 1);
    r.cancellation_requested = true;
    assert_eq!(disposition(0, &r), 4);
    r.cancellation_requested = false;
    r.tree_quiesced = false;
    assert_eq!(disposition(0, &r), 4);
    r.tree_quiesced = true;
    r.supervision_failed = true;
    assert_eq!(disposition(0, &r), 4);
    r.supervision_failed = false;
    r.outcome = 2;
    r.response = null_mut();
    assert_eq!(disposition(0, &r), 3);
    assert_eq!(disposition(-1, &r), 0);
}

#[test]
fn missing_reply() {
    let mut r = blank();
    r.tree_quiesced = true;
    r.response_missing = true;
    let phase = "incremental.edge_snapshot";
    let log = "/cache/logs/.worker-log-abc123";
    for (buf, text) in [
        (r.last_phase.as_mut_slice(), phase),
        (r.worker_log.as_mut_slice(), log),
    ] {
        for (slot, b) in buf.iter_mut().zip(text.bytes()) {
            *slot = c_char::from_ne_bytes([b]);
        }
    }
    assert_eq!(disposition(0, &r), 0);
    let failure = |args: &CStr, result: &WorkerResult| {
        let reply = crate::index_repository::no_response(args, Some(result));
        // SAFETY: take consumes the owned reply exactly once.
        unsafe { take(reply.into_raw()) }
    };
    let reply = failure(cr#"{"repo_path":"/work/repo","mode":"full"}"#, &r);
    error(&reply, "no_response");
    let data = inner(&reply);
    assert_eq!(data["status"], "error");
    assert_eq!(data["reason"], "no_response");
    assert_eq!(data["last_phase"], phase);
    assert_eq!(data["worker_log"], log);
    assert_eq!(data["repo_path"], "/work/repo");
    r.response_rejected = true;
    let reply = failure(c"", &r);
    error(&reply, "malformed_response");
    assert_eq!(inner(&reply)["reason"], "malformed_response");
    assert!(reply.contains(log));
    r.response_rejected = false;
    r.last_phase[0] = 0;
    r.worker_log[0] = 0;
    let r = inner(&failure(c"", &r));
    assert_eq!(r["last_phase"], "unknown");
    assert_eq!(r["worker_log"], "unavailable");
}

#[test]
fn preservation() {
    indexing(&[("CBM_INDEX_SUPERVISOR", "0")], |_| {
        let repo = TempDir::new();
        fs::write(repo.0.join("main.c"), "int main(void) { return 0; }\n")
            .unwrap();
        let args = json!({"repo_path":repo.0,"name":"RequestFactsFixture"});
        let raw = c(&args.to_string());
        let begin = || {
            let mut facts = Facts::default();
            // SAFETY: the output is writable and the request remains live.
            unsafe {
                cbm_mcp_index_request_facts_begin(raw.as_ptr(), &mut facts)
            };
            facts
        };
        let before = begin();
        assert!(!before.existed);
        assert_eq!(
            inner(&Server::new().call("index_repository", args))["status"],
            "indexed"
        );
        let facts = begin();
        assert!(facts.existed && !facts.published);
        let mut limited = blank();
        limited.outcome = 4;
        limited.tree_quiesced = true;
        limited.violation = Violation {
            resource: 4,
            observed: 1001,
            limit: 1000,
        };
        let mut crashed = blank();
        crashed.outcome = 2;
        crashed.publication_committed = true;
        let mut recovered = facts;
        // SAFETY: the facts slot is writable and both worker records are live.
        unsafe {
            cbm_mcp_index_request_facts_record(&mut recovered, &limited);
            assert!(!recovered.published);
            cbm_mcp_index_request_facts_record(&mut recovered, &crashed);
        }
        assert!(recovered.published);
        for (state, expected) in [
            (Some(&facts), true),
            (Some(&recovered), false),
            (Some(&before), false),
            (None, false),
        ] {
            // SAFETY: the response borrows these inputs and returns an owned string.
            let reply = unsafe {
                take(cbm_mcp_index_worker_resource_response(
                    raw.as_ptr(),
                    &limited,
                    state.map_or(null(), std::ptr::from_ref),
                ))
            };
            assert_eq!(inner(&reply)["serving_index_preserved"], expected);
        }
    });
}

#[test]
fn restart_cap() {
    for (input, expected) in [
        (Some("7"), 7),
        (None, 100),
        (Some("0"), 0),
        (Some("abc"), 100),
        (Some("5x"), 100),
        (Some(" 5"), 100),
        (Some("5 "), 100),
        (Some(""), 100),
    ] {
        if std::env::var_os("MORI_TOOL_TEST_DIR").is_some() {
            if std::env::var("CBM_INDEX_MAX_RESTARTS").ok().as_deref() == input {
                assert_eq!(crate::index_repository::restart_cap(), expected);
                return;
            }
        } else {
            let env = input.map(|v| ("CBM_INDEX_MAX_RESTARTS", v));
            isolated_with_env(env.as_slice(), |_| unreachable!());
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Facts>() == 2);
    assert!(size_of::<WorkerResult>() == 4288);
    assert!(std::mem::offset_of!(WorkerResult, violation) == 4248);
    assert!(std::mem::offset_of!(WorkerResult, response) == 4280);
};
