//! Replay a session in the trace fixture's isolated process.
use super::*;

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mcp_server_handle(
        server: *mut HookServer,
        line: *const c_char,
    ) -> *mut c_char;
    fn cbm_mcp_server_request_scope_end(server: *mut HookServer);
    fn cbm_mcp_request_cancelled(server: *const HookServer) -> bool;
}

pub(super) fn replay(dir: &Path) {
    depth_on_daemon_stack();
    let mut lines = String::new();
    // SAFETY: The child owns the environment, server and each malloc'd response.
    unsafe {
        env::set_var("CBM_CACHE_DIR", dir.join("empty"));
        let server = cbm_mcp_server_new(ptr::null());
        assert!(!server.is_null());
        assert!(!cbm_mcp_server_cancel_active(server.cast()));
        assert!(cbm_mcp_server_request_scope_begin(server));
        assert!(cbm_mcp_server_cancel_active(server.cast()));
        assert!(cbm_mcp_server_request_scope_begin(server));
        cbm_mcp_server_request_scope_end(server);
        assert!(cbm_mcp_request_cancelled(server));
        cbm_mcp_server_request_scope_end(server);
        assert!(!cbm_mcp_request_cancelled(server));

        for request in [
            "{",
            r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":"a","method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{"cursor":"invalid"}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"prompts/list"}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"prompts/get","params":{"name":"unknown"}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"list_projects","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"unknown"}"#,
            r#"{"jsonrpc":"2.0","id":4294967297,"method":"ping"}"#,
        ] {
            let line = CString::new(request).unwrap();
            let response = cbm_mcp_server_handle(server, line.as_ptr());
            let reply = if response.is_null() {
                None
            } else {
                let bytes = CStr::from_ptr(response).to_bytes();
                let text = if bytes.len() > MAX_RECORDED {
                    format!("{} bytes, sha256 {}", bytes.len(), digest(bytes))
                } else {
                    String::from_utf8(bytes.to_vec()).expect("UTF-8 response")
                };
                libc::free(response.cast());
                Some(text)
            };
            writeln!(lines, "{}", serde_json::json!([request, reply])).unwrap();
        }
        cbm_mcp_server_free(server);

        let catalog = dir.join("catalog");
        fs::create_dir(&catalog).unwrap();
        create(&catalog.join("calls.db"), graphs()["calls"]);
        env::set_var("CBM_CACHE_DIR", catalog);
        let server = cbm_mcp_server_new(ptr::null());
        assert!(!server.is_null());
        let request = r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"list_projects","arguments":{}}}"#;
        let line = CString::new(request).unwrap();
        let response = cbm_mcp_server_handle(server, line.as_ptr());
        assert!(!response.is_null());
        let reply = CStr::from_ptr(response).to_string_lossy();
        assert!(reply.contains("calls"), "{reply}");
        writeln!(lines, "{}", serde_json::json!([request, reply])).unwrap();
        libc::free(response.cast());
        cbm_mcp_server_free(server);
    }
    if env::var_os(RECORD).is_some() {
        fs::write(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../src/mcp/testdata/server.jsonl"),
            lines,
        )
        .unwrap();
    } else {
        assert_eq!(lines, include_str!("testdata/server.jsonl"));
    }
}

// Use the daemon's stack budget and exercise the complete request path,
// including disposal after a parse error and reuse of the same server.
fn depth_on_daemon_stack() {
    std::thread::Builder::new().stack_size(256 * 1024).spawn(|| {
        // SAFETY: This thread owns its server, input lines and malloc responses.
        unsafe {
            let server=cbm_mcp_server_new(ptr::null());
            assert!(!server.is_null());
            for depth in [4094,4095,5000,100000,0] {
                let mut line=String::from(r#"{"jsonrpc":"2.0","id":99,"method":"ping","params":{"x":"#);
                line.push_str(&"[".repeat(depth));
                line.push('0');
                line.push_str(&"]".repeat(depth));
                line.push_str("}}");
                let line=CString::new(line).unwrap();
                let reply=cbm_mcp_server_handle(server,line.as_ptr());
                assert!(!reply.is_null());
                let value:serde_json::Value=serde_json::from_slice(CStr::from_ptr(reply).to_bytes()).unwrap();
                libc::free(reply.cast());
                if depth>4094 {
                    assert_eq!(value["id"],0);
                    assert_eq!(value["error"]["code"],-32700);
                } else {
                    assert_eq!(value["id"],99);
                    assert_eq!(value["result"],serde_json::json!({}));
                }
            }
            cbm_mcp_server_free(server);
        }
    }).unwrap().join().unwrap();
}
