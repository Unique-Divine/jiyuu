use super::*;
use crate::protocol::native::{
    Request, Response, cbm_jsonrpc_format_error, cbm_jsonrpc_format_response,
    cbm_jsonrpc_parse, cbm_jsonrpc_request_free,
};

struct Parsed(Request);
impl Drop for Parsed {
    fn drop(&mut self) {
        // SAFETY: this guard owns the parser's output, including on failure.
        unsafe {
            cbm_jsonrpc_request_free(&mut self.0);
        }
    }
}
fn parse(text: &CStr, status: i32) -> Parsed {
    let mut out = Parsed(Request::default());
    // SAFETY: the input is terminated and the request is writable.
    assert_eq!(
        unsafe { cbm_jsonrpc_parse(text.as_ptr(), &mut out.0) },
        status
    );
    out
}
impl Parsed {
    fn method(&self, method: &CStr) {
        // SAFETY: the parser owns each non-null field until drop.
        assert_eq!(
            unsafe { crate::request::optional(self.0.method) },
            Some(method)
        );
    }
    fn version(&self) {
        // SAFETY: the parsed version is live until drop.
        assert_eq!(
            unsafe { crate::request::optional(self.0.version) },
            Some(c"2.0")
        );
    }
    fn string_id(&self, id: &CStr) {
        // SAFETY: the parser retains the ID for this request.
        assert_eq!(unsafe { crate::request::optional(self.0.string) }, Some(id));
    }
}
#[test]
fn request() {
    let req=parse(cr#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,0);
    req.version();
    req.method(c"initialize");
    assert_eq!(req.0.id, 1);
    assert!(req.0.has_id && !req.0.params.is_null());
}
#[test]
fn notification() {
    let req = parse(
        cr#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        0,
    );
    req.method(c"notifications/initialized");
    assert!(!req.0.has_id);
}
#[test]
fn invalid() {
    parse(c"not json", -1);
}
#[test]
fn call() {
    let req=parse(cr#"{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"search_graph","arguments":{"label":"Function","limit":5}}}"#,0);
    req.method(c"tools/call");
    assert_eq!(req.0.id, 42);
    assert!(!req.0.params.is_null());
}
#[test]
fn literal_id() {
    let req = parse(
        cr#"{"jsonrpc":"2.0","id":"init-abc","method":"initialize"}"#,
        0,
    );
    assert!(req.0.has_id);
    req.string_id(c"init-abc");
    parse(cr#"{"jsonrpc":"2.0","id":"xyz","method":"ping"}"#, 0)
        .string_id(c"xyz");
}
fn format(id: i64, string: Text, result: &CStr) -> String {
    let response = Response {
        id,
        string,
        result: result.as_ptr(),
        error: null(),
        code: 0,
    };
    // SAFETY: the response borrows terminated strings and returns owned JSON.
    unsafe { take(cbm_jsonrpc_format_response(&response)) }
}
#[test]
fn echo_id() {
    let reply = format(0, c"init-abc".as_ptr(), cr#"{"ok":true}"#);
    assert!(
        reply.contains(r#""id":"init-abc""#) && !reply.contains(r#""id":0"#)
    );
}
#[test]
fn result() {
    let reply = format(1, null(), cr#"{"name":"codebase-memory-mcp"}"#);
    for part in [r#""jsonrpc":"2.0""#, r#""id":1"#, r#""result""#] {
        assert!(reply.contains(part));
    }
}
#[test]
fn failure() {
    // SAFETY: the static message is terminated. The caller owns the returned JSON.
    let reply = unsafe {
        take(cbm_jsonrpc_format_error(
            5,
            -32600,
            c"Invalid Request".as_ptr(),
        ))
    };
    for part in [r#""id":5"#, r#""error""#, "-32600", "Invalid Request"] {
        assert!(reply.contains(part));
    }
}
#[test]
fn empty() {
    parse(c"", -1);
}
#[test]
fn default_version() {
    let req = parse(cr#"{"id":1,"method":"initialize","params":{}}"#, 0);
    req.version();
    req.method(c"initialize");
    assert!(req.0.has_id);
}
#[test]
fn missing_method() {
    parse(cr#"{"jsonrpc":"2.0","id":1,"params":{}}"#, -1);
}
#[test]
fn numeric_string() {
    let req = parse(cr#"{"jsonrpc":"2.0","id":"99","method":"tools/list"}"#, 0);
    assert!(req.0.has_id);
    req.string_id(c"99");
    req.method(c"tools/list");
}
#[test]
fn no_params() {
    let req = parse(cr#"{"jsonrpc":"2.0","id":5,"method":"tools/list"}"#, 0);
    assert!(req.0.params.is_null());
    assert_eq!(req.0.id, 5);
}
#[test]
fn whitespace() {
    let req = parse(
        cr#"  { "jsonrpc" : "2.0" , "id" : 7 , "method" : "ping" }  "#,
        0,
    );
    assert_eq!(req.0.id, 7);
    req.method(c"ping");
}
#[test]
fn array() {
    parse(c"[1,2,3]", -1);
}
