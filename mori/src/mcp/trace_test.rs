use super::*;
#[test]
fn test_file() {
    isolated(|root| {
        let project = "totproj";
        let s = Server::embedded(project, root);
        let tid =
            s.node(project, "Function", "tgt", "totproj.a.tgt", "a.c", 1..=5);
        let pid = s.node(
            project,
            "Function",
            "prod_caller",
            "totproj.a.prod_caller",
            "a.c",
            10..=15,
        );
        let xid = s.node(
            project,
            "Function",
            "test_caller",
            "totproj.t.test_caller",
            "tests/test_x.c",
            1..=5,
        );
        s.edge(project, pid, tid, "CALLS");
        s.edge(project, xid, tid, "CALLS");
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":90,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"project":"totproj","function_name":"tgt","direction":"inbound"}}}"#);
        check(&content(&raw), &["callers_total: 1"], &[]);
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":91,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"project":"totproj","function_name":"tgt","direction":"inbound","include_tests":true}}}"#);
        check(&content(&raw), &["callers_total: 2"], &[]);
    });
}
#[test]
fn test_subtree() {
    isolated(|root| {
        let project = "totproj2";
        let s = Server::embedded(project, root);
        let tid =
            s.node(project, "Function", "tgt2", "totproj2.a.tgt2", "a.c", 1..=5);
        let pid = s.node(
            project,
            "Function",
            "prod_caller2",
            "totproj2.a.prod_caller2",
            "a.c",
            10..=15,
        );
        let xid = s.node(
            project,
            "Function",
            "repro_caller",
            "totproj2.t.repro_caller",
            "tests/repro/helper.c",
            1..=5,
        );
        s.edge(project, pid, tid, "CALLS");
        s.edge(project, xid, tid, "CALLS");
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":92,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"project":"totproj2","function_name":"tgt2","direction":"inbound"}}}"#);
        check(&content(&raw), &["callers_total: 1"], &[]);
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":93,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"project":"totproj2","function_name":"tgt2","direction":"inbound","include_tests":true}}}"#);
        check(&content(&raw), &["callers_total: 2"], &[]);
    });
}
#[test]
fn missing_project() {
    isolated(|_| {
        let s = Server::new();
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"function_name":"NonExistent","project":"nonexistent"}}}"#);
        check(&raw, &["not found"], &[]);
    });
}
#[test]
fn missing_function() {
    isolated(|_| {
        let s = Server::new();
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"trace_call_path","arguments":{}}}"#);
        check(&raw, &["required"], &[]);
    });
}
#[test]
fn ambiguous() {
    isolated(|root| {
        let project = "amb-proj";
        let s = Server::embedded(project, root);
        s.node(project, "Function", "amb", "amb-proj.a.amb", "a.c", 10..=20);
        s.node(project, "Function", "amb", "amb-proj.b.amb", "b.c", 10..=20);
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":61,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"function_name":"amb","project":"amb-proj"}}}"#);
        check(
            &content(&raw),
            &["ambiguous", "suggestions"],
            &["\"callees\""],
        );
    });
}
#[test]
fn macro_tie() {
    isolated(|root| {
        let project = "tie-proj";
        let s = Server::embedded(project, root);
        s.node(
            project,
            "Type",
            "state_t",
            "tie-proj.xxhash.state_t",
            "xxhash.h",
            653..=654,
        );
        s.node(
            project,
            "Macro",
            "state_t",
            "tie-proj.xxhash.state_t#macro",
            "xxhash.h",
            429..=430,
        );
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":62,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"function_name":"state_t","project":"tie-proj"}}}"#);
        check(
            &content(&raw),
            &[],
            &["ambiguous", "suggestions", "function not found"],
        );
    });
}
#[test]
fn shortest_path() {
    isolated(|root| {
        let project = "dualproj";
        let s = Server::embedded(project, root);
        let ida = s.node(
            project,
            "Function",
            "dual",
            "dualproj.a.dual",
            "a.c",
            1..=50,
        );
        let idb = s.node(
            project,
            "Function",
            "dual",
            "dualproj.b.dual",
            "b.d.ts",
            1..=1,
        );
        let idm =
            s.node(project, "Function", "mid", "dualproj.c.mid", "c.c", 1..=5);
        let idt =
            s.node(project, "Function", "tgt", "dualproj.c.tgt", "c.c", 10..=15);
        s.edge(project, ida, idm, "CALLS");
        s.edge(project, idm, idt, "CALLS");
        s.edge(project, idb, idt, "CALLS");
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":62,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"function_name":"dual","project":"dualproj","direction":"outbound","depth":3}}}"#);
        check(&content(&raw), &["dualproj.c.tgt 1"], &["dualproj.c.tgt 2"]);
    });
}
#[test]
fn definition() {
    isolated(|root| {
        let project = "pref-proj";
        let s = Server::embedded(project, root);
        s.node(project, "Module", "dup", "pref-proj.dup", "dup.x", 1..=1);
        let id_def = s.node(
            project,
            "Function",
            "dup",
            "pref-proj.src.dup",
            "src/dup.c",
            10..=50,
        );
        let id_callee = s.node(
            project,
            "Function",
            "callee",
            "pref-proj.src.callee",
            "src/dup.c",
            60..=70,
        );
        s.edge(project, id_def, id_callee, "CALLS");
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":62,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"function_name":"dup","project":"pref-proj","direction":"outbound"}}}"#);
        check(&content(&raw), &["callee"], &["ambiguous"]);
    });
}
#[test]
fn qualified_name() {
    isolated(|root| {
        let project = "qnfb-proj";
        let s = Server::embedded(project, root);
        let id_entry = s.node(
            project,
            "Function",
            "qnfb_entry",
            "qnfb-proj.src.qnfb_entry",
            "src/qnfb.c",
            1..=10,
        );
        let id_callee = s.node(
            project,
            "Function",
            "qnfb_callee",
            "qnfb-proj.src.qnfb_callee",
            "src/qnfb.c",
            20..=30,
        );
        s.edge(project, id_entry, id_callee, "CALLS");
        assert_name_miss(&s);
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":63,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"function_name":"qnfb-proj.src.qnfb_entry","project":"qnfb-proj","direction":"outbound"}}}"#);
        check(&content(&raw), &["qnfb_callee"], &["function not found"]);
    });
}
#[test]
fn depth() {
    isolated(|root| {
        let project = "depth-proj";
        let s = Server::embedded(project, root);
        let ids: Vec<_> = (0..18)
            .map(|i| {
                s.node(
                    project,
                    "Function",
                    &format!("n{i:02}"),
                    &format!("depth-proj.n{i:02}"),
                    "chain.c",
                    1..=2,
                )
            })
            .collect();
        for pair in ids.windows(2) {
            s.edge(project, pair[0], pair[1], "CALLS");
        }
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":71,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"function_name":"n00","project":"depth-proj","direction":"outbound","depth":1000}}}"#);
        check(&content(&raw), &["n15"], &["n16"]);
    });
}
#[test]
fn distinct_definitions() {
    isolated(|root| {
        let project = "ou-proj";
        let s = Server::embedded(project, root);
        let id_da = s.node(
            project,
            "Function",
            "dupreal",
            "ou-proj.a.dupreal",
            "a.c",
            10..=20,
        );
        let id_db = s.node(
            project,
            "Function",
            "dupreal",
            "ou-proj.b.dupreal",
            "b.c",
            10..=40,
        );
        let id_ca = s.node(
            project,
            "Function",
            "callerA",
            "ou-proj.a.callerA",
            "a.c",
            30..=40,
        );
        let id_cb = s.node(
            project,
            "Function",
            "callerB",
            "ou-proj.b.callerB",
            "b.c",
            50..=60,
        );
        s.edge(project, id_ca, id_da, "CALLS");
        s.edge(project, id_cb, id_db, "CALLS");
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":63,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"function_name":"dupreal","project":"ou-proj","direction":"inbound"}}}"#);
        check(
            &content(&raw),
            &["ambiguous", "suggestions"],
            &["\"callers\""],
        );
    });
}
#[test]
fn declaration_stub() {
    isolated(|root| {
        let project = "dts-proj";
        let s = Server::embedded(project, root);
        let id_impl = s.node(
            project,
            "Function",
            "sym546",
            "dts-proj.impl.sym546",
            "src/sym.ts",
            10..=30,
        );
        let id_stub = s.node(
            project,
            "Function",
            "sym546",
            "dts-proj.stub.sym546",
            "types/sym.d.ts",
            5..=5,
        );
        let id_crel = s.node(
            project,
            "Function",
            "callerRel",
            "dts-proj.callerRel",
            "src/rel.ts",
            1..=8,
        );
        let id_cali = s.node(
            project,
            "Function",
            "callerAlias",
            "dts-proj.callerAlias",
            "src/ali.ts",
            1..=8,
        );
        s.edge(project, id_crel, id_impl, "CALLS");
        s.edge(project, id_cali, id_stub, "CALLS");
        let raw=s.reply(r#"{"jsonrpc":"2.0","id":64,"method":"tools/call","params":{"name":"trace_call_path","arguments":{"function_name":"sym546","project":"dts-proj","direction":"inbound"}}}"#);
        check(
            &content(&raw),
            &["callerRel", "callerAlias"],
            &["ambiguous"],
        );
    });
}

fn assert_name_miss(s: &Server) {
    let mut rows = null_mut();
    let mut count = -1;
    // SAFETY: the fixture owns the store and releases the result array once.
    unsafe {
        assert_eq!(
            store_api::find_nodes_by_name(
                s.store(),
                c"qnfb-proj".as_ptr(),
                c"qnfb-proj.src.qnfb_entry".as_ptr(),
                &mut rows,
                &mut count
            ),
            0
        );
        store_api::free_nodes(rows, count);
    }
    assert_eq!(count, 0);
}
