use super::*;
use std::ptr::null;

const SEVEN: &CStr = cr#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#;

#[test]
fn exact_notification() {
    // SAFETY: all messages are static C strings.
    unsafe {
        assert!(cbm_daemon_frontend_is_cancellation_notification(
            SEVEN.as_ptr()
        ));
        assert!(cbm_daemon_frontend_is_cancellation_notification(cr#"{ "params": {}, "method": "notifications/cancelled", "jsonrpc": "2.0" }"#.as_ptr()));
    }
}

#[test]
fn exact_request_id() {
    let matches = |msg: &CStr, id, string| {
        // SAFETY: all inputs are terminated strings or null.
        unsafe {
            cbm_daemon_frontend_cancellation_matches_request(
                msg.as_ptr(),
                id,
                string,
            )
        }
    };
    assert!(matches(SEVEN, 7, null()));
    assert!(!matches(cr#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":8}}"#,7,null()));
    assert!(matches(cr#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"request-7"}}"#,-1,c"request-7".as_ptr()));
    assert!(!matches(SEVEN, -1, c"7".as_ptr()));
    assert!(!matches(
        cr#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{}}"#,
        7,
        null()
    ));
    assert!(!matches(cr#"{"jsonrpc":"2.0","id":9,"method":"notifications/cancelled","params":{"requestId":7}}"#,7,null()));
}

#[test]
fn cancelled_index_offers_async() {
    // SAFETY: all messages are terminated strings or null.
    unsafe {
        let reply = cancelled_message(cr#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"index_repository","arguments":{"repo_path":"/r"}}}"#.as_ptr()).to_str().unwrap();
        for part in ["Request cancelled", "async: true", "status: true"] {
            assert!(reply.contains(part));
        }
        assert!(!reply.contains(['"', '\\']));
        for msg in [cr#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"search_graph","arguments":{}}}"#.as_ptr(), c"not json".as_ptr(),null()] {
            assert_eq!(cancelled_message(msg),c"Request cancelled");
        }
    }
}

#[test]
fn ignores_embedded_method() {
    for msg in [
        cr#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_graph","arguments":{"query":"notifications/cancelled"}}}"#,
        cr#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"method":"notifications/cancelled"}}"#
    ] {
        // SAFETY: the message is a static C string.
        assert!(!unsafe {cbm_daemon_frontend_is_cancellation_notification(msg.as_ptr())});
    }
}

#[test]
fn rejects_non_notifications() {
    for msg in [
        cr#"{"jsonrpc":"2.0","id":3,"method":"notifications/cancelled"}"#
            .as_ptr(),
        cr#"{"jsonrpc":"2.0","method":"notifications/cancelled-extra"}"#
            .as_ptr(),
        cr#"{"jsonrpc":"2.0","method":"prefix/notifications/cancelled"}"#
            .as_ptr(),
        cr#"{"jsonrpc":"2.0","params":{"method":"notifications/cancelled"}}"#
            .as_ptr(),
        c"not-json".as_ptr(),
        null(),
    ] {
        // SAFETY: each input is a static C string or null.
        assert!(!unsafe {
            cbm_daemon_frontend_is_cancellation_notification(msg)
        });
    }
}
