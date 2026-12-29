use super::*;
#[derive(Default)]
struct Probe {
    events: Vec<&'static str>,
    method: std::ffi::CString,
    id: Option<i64>,
    deny_scope: bool,
    protocol_error: Option<String>,
    unexpected_method: bool,
    formatted_error: Option<(i64, i32, String)>,
}
impl Dispatch for Probe {
    type Reply = ();
    fn parse(&mut self) -> Option<(std::ffi::CString, Option<i64>)> {
        self.events.push("parse");
        (self.method.as_c_str() != c"invalid")
            .then(|| (self.method.clone(), self.id))
    }
    fn error(&mut self, id: i64, code: i32, message: &CStr) {
        self.events.push("error");
        self.formatted_error =
            Some((id, code, message.to_string_lossy().into_owned()));
    }
    fn begin(&mut self) -> bool {
        self.events.push("begin");
        !self.deny_scope
    }
    fn timer(&mut self) {
        self.events.push("timer");
    }
    fn method(&mut self, _: &CStr) {
        self.events.push("method");
    }
    fn cancel(&mut self) {
        self.events.push("cancel");
    }
    fn trace(&mut self) {
        self.events.push("trace");
    }
    fn finish(&mut self, error: Option<&CStr>, unexpected: bool) {
        self.events.push("finish");
        self.protocol_error = error.map(|e| e.to_string_lossy().into_owned());
        self.unexpected_method = unexpected;
    }
    fn end(&mut self) {
        self.events.push("end");
    }
    fn free(&mut self) {
        self.events.push("free");
    }
}
fn run(method: &CStr, id: Option<i64>, deny_scope: bool) -> (bool, Probe) {
    let mut probe = Probe {
        method: method.to_owned(),
        id,
        deny_scope,
        ..Default::default()
    };
    (handle_request(&mut probe).is_some(), probe)
}
#[test]
fn rejects_parse_errors_and_unavailable_scope_without_dispatch() {
    let (has_response, invalid) = run(c"invalid", None, false);
    assert!(has_response);
    assert_eq!(invalid.events, ["parse", "error"]);
    assert_eq!(
        invalid.formatted_error,
        Some((0, -32700, "Parse error".into())),
    );

    let (has_response, unavailable) = run(c"ping", Some(42), true);
    assert!(has_response);
    assert_eq!(unavailable.events, ["parse", "begin", "free", "error"]);
    assert_eq!(
        unavailable.formatted_error,
        Some((42, -32603, "Request cancellation scope unavailable".into())),
    );
}

#[test]
fn cancellation_is_dispatched_only_as_a_notification() {
    let (has_response, notification) =
        run(c"notifications/cancelled", None, false);
    assert!(!has_response);
    assert_eq!(notification.events, ["parse", "cancel", "trace", "free"]);

    let (has_response, notification) = run(c"tools/call", None, false);
    assert!(!has_response);
    assert_eq!(notification.events, ["parse", "trace", "free"]);

    let (has_response, request) =
        run(c"notifications/cancelled", Some(1), false);
    assert!(has_response);
    assert_eq!(
        request.events,
        ["parse", "begin", "timer", "trace", "finish", "end", "free"],
    );
    assert!(request.unexpected_method);
}

#[test]
fn serializes_before_closing_scope_and_preserves_discover_diagnostics() {
    let (has_response, ping) = run(c"ping", Some(1), false);
    assert!(has_response);
    assert_eq!(
        ping.events,
        [
            "parse", "begin", "timer", "method", "trace", "finish", "end",
            "free"
        ],
    );
    assert!(ping.protocol_error.is_none());

    for (method, unexpected_method) in
        [(c"server/discover", false), (c"bogus", true)]
    {
        let (has_response, probe) = run(method, Some(1), false);
        assert!(has_response);
        assert_eq!(
            probe.events,
            ["parse", "begin", "timer", "trace", "finish", "end", "free"],
        );
        assert_eq!(probe.unexpected_method, unexpected_method);
        assert_eq!(
            probe.protocol_error.as_deref(),
            Some(r#"{"code":-32601,"message":"Method not found"}"#),
        );
    }
}
