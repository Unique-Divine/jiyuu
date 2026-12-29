use super::*;

#[test]
fn oversized_reply() {
    // SAFETY: the request contains only integers, booleans and nullable pointers.
    let mut request: RpcRequest = unsafe { std::mem::zeroed() };
    request.has_id = true;
    request.id = 42;
    let small = cr#"{"jsonrpc":"2.0","id":42,"result":{}}"#;
    let text = CText::copy(small).unwrap();
    let original = text.as_c_str().as_ptr();
    let kept = framable(text, Some(&request)).unwrap();
    assert_eq!(kept.as_c_str().as_ptr(), original);
    assert_eq!(kept.as_c_str(), small);

    for (byte, id) in [(b'x', Some(&request)), (b'y', None)] {
        let body =
            std::ffi::CString::new(vec![byte; wire::PAYLOAD_MAX + 1]).unwrap();
        let text = CText::copy(&body).unwrap();
        let original = text.as_c_str().as_ptr();
        let replacement = framable(text, id).unwrap();
        let reply = replacement.as_c_str();
        assert_ne!(reply.as_ptr(), original);
        let reply = reply.to_str().unwrap();
        assert!(reply.len() <= wire::PAYLOAD_MAX);
        assert!(reply.contains(r#""error""#));
        if id.is_some() {
            for part in [r#""id":42"#, "-32603", "response too large", "LIMIT"] {
                assert!(reply.contains(part), "{reply}");
            }
        }
    }
}
