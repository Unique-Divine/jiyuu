//! Route a parsed request and retain its scope until serialization completes.
use std::ffi::CStr;

pub(crate) trait Dispatch {
    type Reply;
    fn parse(&mut self) -> Option<(std::ffi::CString, Option<i64>)>;
    fn error(&mut self, id: i64, code: i32, message: &CStr) -> Self::Reply;
    fn begin(&mut self) -> bool;
    fn timer(&mut self);
    fn method(&mut self, method: &CStr);
    fn cancel(&mut self);
    fn trace(&mut self);
    fn finish(&mut self, error: Option<&CStr>, unexpected: bool) -> Self::Reply;
    fn end(&mut self);
    fn free(&mut self);
}

pub(crate) fn handle_request<D: Dispatch>(dispatch: &mut D) -> Option<D::Reply> {
    let Some((method, id)) = dispatch.parse() else {
        return Some(dispatch.error(0, -32700, c"Parse error"));
    };
    let Some(id) = id else {
        if method.as_c_str() == c"notifications/cancelled" {
            dispatch.cancel();
        }
        dispatch.trace();
        dispatch.free();
        return None;
    };
    if !dispatch.begin() {
        dispatch.free();
        return Some(dispatch.error(
            id,
            -32603,
            c"Request cancellation scope unavailable",
        ));
    }
    dispatch.timer();
    let error = match method.to_bytes() {
        b"initialize"
        | b"ping"
        | b"resources/list"
        | b"resources/templates/list"
        | b"prompts/list"
        | b"prompts/get"
        | b"tools/list"
        | b"tools/call" => {
            dispatch.method(&method);
            None
        }
        _ => Some(c"{\"code\":-32601,\"message\":\"Method not found\"}"),
    };
    dispatch.trace();
    let reply = dispatch.finish(
        error,
        error.is_some() && method.as_c_str() != c"server/discover",
    );
    dispatch.end();
    dispatch.free();
    Some(reply)
}

#[cfg(test)]
#[path = "methods_tests.rs"]
mod tests;
