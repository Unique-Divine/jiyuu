use super::*;
use crate::protocol::native::{
    cbm_mcp_cancel_request_matches, cbm_mcp_get_string_arg, cbm_mcp_text_result,
};

unsafe extern "C" {
    fn cbm_mcp_get_tool_name(params: Text) -> *mut c_char;
    fn cbm_mcp_get_arguments(params: Text) -> *mut c_char;
    fn cbm_mcp_get_int_arg(params: Text, key: Text, default: i32) -> i32;
    fn cbm_mcp_get_bool_arg(params: Text, key: Text) -> bool;
}
fn result(payload: &CStr, failed: bool) -> Value {
    // SAFETY: the result owns its bytes independently of the borrowed payload.
    let raw = unsafe { take(cbm_mcp_text_result(payload.as_ptr(), failed)) };
    serde_json::from_str(&raw).unwrap()
}
#[test]
fn object_result() {
    let v = result(cr#"{"total":5}"#, false);
    assert_eq!(v["content"][0]["type"], "text");
    assert!(v["content"][0]["text"].as_str().unwrap().contains("total"));
    assert_eq!(v["structuredContent"], json!({"total":5}));
    assert_eq!(v["isError"], false);
}
#[test]
fn plain_text() {
    let v = result(c"plain text", false);
    assert!(v.get("structuredContent").is_none());
    assert_eq!(v["content"][0]["text"], "plain text");
    assert_eq!(v["isError"], false);
}
#[test]
fn invalid_utf8() {
    for (input, expected) in [
        (c"name\xff", "@bytes:6e616d65ff"),
        (c"@bytes:6e616d65ff", "@utf8:@bytes:6e616d65ff"),
    ] {
        assert_eq!(result(input, false)["content"][0]["text"], expected);
    }
}
#[test]
fn cancellation() {
    for (input, id, string, expected) in [
        (r#"{"requestId":7}"#, 7, None, true),
        (r#"{"requestId":8}"#, 7, None, false),
        (r#"{"requestId":"call-1"}"#, -1, Some(c"call-1"), true),
        (r#"{"requestId":"call-2"}"#, -1, Some(c"call-1"), false),
        (r#"{"requestId":7}"#, -1, Some(c"7"), false),
        ("{}", 7, None, false),
    ] {
        // SAFETY: both inputs remain valid for the comparison.
        assert_eq!(
            unsafe {
                cbm_mcp_cancel_request_matches(
                    c(input).as_ptr(),
                    id,
                    string.map_or(null(), CStr::as_ptr),
                )
            },
            expected
        );
    }
}
#[test]
fn error_result() {
    let v = result(c"something failed", true);
    assert_eq!(v["structuredContent"], json!({"error":"something failed"}));
    assert_eq!(v["isError"], true);
}
fn name(raw: &str) -> Option<String> {
    // SAFETY: each getter returns null or an allocation transferred to the caller.
    unsafe {
        let p = cbm_mcp_get_tool_name(c(raw).as_ptr());
        (!p.is_null()).then(|| take(p))
    }
}
fn args(raw: &str) -> Option<String> {
    // SAFETY: the parameters live through the call and the returned string is owned.
    unsafe {
        let p = cbm_mcp_get_arguments(c(raw).as_ptr());
        (!p.is_null()).then(|| take(p))
    }
}
fn string(raw: &str, key: &str) -> Option<String> {
    // SAFETY: both inputs live through the call and the returned string is owned.
    unsafe {
        let p = cbm_mcp_get_string_arg(c(raw).as_ptr(), c(key).as_ptr());
        (!p.is_null()).then(|| take(p))
    }
}
fn int(raw: &str, key: &str, default: i32) -> i32 {
    // SAFETY: both inputs live through the call.
    unsafe { cbm_mcp_get_int_arg(c(raw).as_ptr(), c(key).as_ptr(), default) }
}
fn flag(raw: &str, key: &str) -> bool {
    // SAFETY: both inputs live through the call.
    unsafe { cbm_mcp_get_bool_arg(c(raw).as_ptr(), c(key).as_ptr()) }
}
#[test]
fn tool_name() {
    assert_eq!(
        name(r#"{"name":"search_graph","arguments":{"label":"Function"}}"#)
            .as_deref(),
        Some("search_graph")
    );
}
#[test]
fn arguments() {
    let raw = args(
        r#"{"name":"search_graph","arguments":{"label":"Function","limit":5}}"#,
    )
    .unwrap();
    assert!(
        raw.contains(r#""label":"Function""#) && raw.contains(r#""limit":5"#)
    );
}
#[test]
fn strings() {
    let raw = r#"{"label":"Function","name_pattern":".*Order.*"}"#;
    assert_eq!(string(raw, "label").as_deref(), Some("Function"));
    assert_eq!(string(raw, "name_pattern").as_deref(), Some(".*Order.*"));
    assert_eq!(string(raw, "nonexistent"), None);
}
#[test]
fn integers() {
    let raw = r#"{"limit":10,"offset":5}"#;
    assert_eq!(int(raw, "limit", 0), 10);
    assert_eq!(int(raw, "offset", 0), 5);
    assert_eq!(int(raw, "missing", 42), 42);
    for (value, default) in [
        (4294967297_i64, 17),
        (-4294967297, 19),
        (2147483648, 23),
        (i64::MIN, 29),
    ] {
        assert_eq!(
            int(&json!({"limit":value}).to_string(), "limit", default),
            default
        );
    }
    for value in [i32::MAX, i32::MIN, -7] {
        assert_eq!(int(&json!({"limit":value}).to_string(), "limit", 0), value);
    }
}
#[test]
fn booleans() {
    let raw = r#"{"include_connected":true,"regex":false}"#;
    assert!(flag(raw, "include_connected"));
    assert!(!flag(raw, "regex"));
    assert!(!flag(raw, "missing"));
}
#[test]
fn empty_string_input() {
    assert_eq!(string("", "key"), None);
}
#[test]
fn empty_object() {
    assert_eq!(string("{}", "key"), None);
}
#[test]
fn nested_value() {
    let raw = r#"{"config":{"nested":true},"name":"hello"}"#;
    assert_eq!(string(raw, "config"), None);
    assert_eq!(string(raw, "name").as_deref(), Some("hello"));
}
#[test]
fn integer_as_string() {
    assert_eq!(string(r#"{"count":42}"#, "count"), None);
}
#[test]
fn empty_int_input() {
    assert_eq!(int("", "key", 99), 99);
}
#[test]
fn string_as_integer() {
    assert_eq!(int(r#"{"limit":"ten"}"#, "limit", 5), 5);
}
#[test]
fn bool_as_integer() {
    assert_eq!(int(r#"{"flag":true}"#, "flag", -1), -1);
}
#[test]
fn empty_flag_input() {
    assert!(!flag("", "key"));
}
#[test]
fn integer_as_flag() {
    assert!(!flag(r#"{"flag":1}"#, "flag"));
}
#[test]
fn empty_name_input() {
    assert_eq!(name(""), None);
}
#[test]
fn missing_name() {
    assert_eq!(name(r#"{"arguments":{}}"#), None);
}
#[test]
fn empty_args_input() {
    assert_eq!(args(""), None);
}
#[test]
fn missing_arguments() {
    assert_eq!(args(r#"{"name":"tool"}"#).as_deref(), Some("{}"));
}
