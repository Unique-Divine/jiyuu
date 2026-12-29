use super::*;

const BUILD: &[u8; 64] = &[b'a'; 64];

#[test]
fn hello_request_layout() {
    let request = encode_hello_request(1, b"1.2.3", BUILD).unwrap();
    assert_eq!(request[..9], *b"\0\0\0\x011.2.3");
    assert!(request[9..68].iter().all(|byte| *byte == 0));
    assert_eq!(request[68..132], *BUILD);
    assert_eq!(request[132], 0);
    let (protocol, version, build) = decode_hello_request(&request).unwrap();
    assert_eq!(protocol, 1);
    assert_eq!(text(&version), b"1.2.3");
    assert_eq!(text(&build), BUILD);
}

#[test]
fn hello_request_refuses_bad_fields() {
    assert!(encode_hello_request(1, b"", BUILD).is_none());
    assert!(encode_hello_request(1, b"1", b"").is_none());
    assert!(encode_hello_request(1, &[b'1'; 63], BUILD).is_some());
    assert!(encode_hello_request(1, &[b'1'; 64], BUILD).is_none());
    assert!(encode_hello_request(1, b"1", &[b'a'; 65]).is_none());

    let request = encode_hello_request(1, b"1", BUILD).unwrap();
    for length in 0..request.len() {
        assert!(decode_hello_request(&request[..length]).is_none());
    }
    let with = |at: usize, byte: u8| {
        let mut request = request;
        request[at] = byte;
        decode_hello_request(&request)
    };
    assert_eq!(with(3, 2).unwrap().0, 2, "another protocol still decodes");
    assert!(with(4, 0).is_none(), "empty version");
    assert!(with(67, b'x').is_none(), "bytes after the terminator");
    assert!(with(132, b'x').is_none(), "no terminator");
}

#[test]
fn hello_response_round_trip() {
    let answer = HelloResponse {
        connect_status: 2,
        hello_status: 3,
        client_id: 0x0102_0304_0506_0708,
        process_id: 9,
        conflict_status: 3,
        active_version: text_field(b"1").unwrap(),
        active_build: text_field(BUILD).unwrap(),
        requested_version: [0; VERSION_CAP],
        requested_build: text_field(b"b").unwrap(),
        message: text_field(b"why").unwrap(),
    };
    let bytes = answer.encode();
    assert_eq!(bytes[8..16], [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(bytes[286..290], *b"why\0");
    let decoded = HelloResponse::decode(&bytes).unwrap();
    assert_eq!(decoded.encode(), bytes);
    assert_eq!(text(&decoded.requested_version), b"");

    assert!(HelloResponse::decode(&bytes[1..]).is_none());
    let mut unterminated = bytes;
    unterminated[286..].fill(b'x');
    assert!(HelloResponse::decode(&unterminated).is_none());
}

#[test]
fn activation_layout() {
    let hello = encode_hello_request(1, b"1", BUILD).unwrap();
    let mut request = encode_activation_request(Activation::Update, &hello);
    assert_eq!(request[..4], [0, 0, 0, 2]);
    assert_eq!(
        decode_activation_request(&request).unwrap().0,
        Activation::Update
    );
    assert!(decode_activation_request(&hello).is_none());
    assert!(decode_activation_request(&[]).is_none());
    request[7] = 2;
    assert!(decode_activation_request(&request).is_none(), "another ABI");
    request[7] = 1;
    for action in [0, 4] {
        request[3] = action;
        assert!(decode_activation_request(&request).is_none());
    }

    let answer = ActivationResponse {
        accepted: true,
        clients: 2,
        connections: 3,
    };
    let mut bytes = answer.encode();
    assert_eq!(ActivationResponse::decode(&bytes), Some(answer));
    bytes[7] = 2;
    assert!(ActivationResponse::decode(&bytes).is_none());
}

#[test]
fn control_request_needs_a_full_fingerprint() {
    let request = encode_control_request(BUILD).unwrap();
    assert!(decode_control_request(&request).is_some());
    assert!(decode_control_request(&request[..64]).is_none());
    assert!(decode_control_request(&[b'a'; 65]).is_none());
    assert!(decode_control_request(&[0; 65]).is_none());
    assert!(encode_control_request(&BUILD[..63]).is_none());
}

#[test]
fn control_answers_cap_their_client_list() {
    let clients = Clients::collect(70_000, 1..=20);
    assert_eq!(clients.committed, u16::MAX);
    assert_eq!(clients.listed, 8);
    assert_eq!(clients.pids, [1, 2, 3, 4, 5, 6, 7, 8]);

    let stop = StopResponse {
        accepted: false,
        busy: true,
        clients,
    };
    let mut bytes = stop.encode();
    assert_eq!(bytes[..5], [1, 2, 0xff, 0xff, 8]);
    assert_eq!(StopResponse::decode(&bytes), Some(stop));
    bytes[4] = 200;
    assert_eq!(StopResponse::decode(&bytes).unwrap().clients.listed, 8);
    assert!(StopResponse::decode(&[0; STOP_RESPONSE_SIZE]).is_none());

    let status = StatusResponse {
        permanent: true,
        stopping: true,
        daemon_pid: 7,
        clients,
        build: text_field(BUILD).unwrap(),
        version: text_field(b"1.2.3").unwrap(),
    };
    let bytes = status.encode();
    assert_eq!(bytes[..9], [1, 3, 0xff, 0xff, 0, 0, 0, 7, 8]);
    assert_eq!(StatusResponse::decode(&bytes), Some(status));
    assert!(StatusResponse::decode(&[0; STATUS_RESPONSE_SIZE]).is_none());
}

#[test]
fn application_frames() {
    let request = encode_application_request(5, b"body").unwrap();
    assert_eq!(request, b"\0\0\0\0\0\0\0\x05\0\0\0\x04body");
    assert_eq!(
        decode_application_request(&request),
        Some((5, b"body".as_slice()))
    );
    for length in 0..request.len() {
        assert!(decode_application_request(&request[..length]).is_none());
    }
    assert!(encode_application_request(0, b"").is_none());
    assert!(decode_application_request(&[0; 12]).is_none(), "token zero");
    let huge = vec![0; APPLICATION_PAYLOAD_MAX + 1];
    assert!(encode_application_request(1, &huge).is_none());
    assert!(encode_application_response(1, 1, &huge).is_none());

    let answer = encode_application_response(5, application::OK, b"x").unwrap();
    assert_eq!(
        decode_application_response(&answer, 5),
        Some((application::OK, b"x".as_slice()))
    );
    assert!(decode_application_response(&answer, 6).is_none());
    assert!(decode_application_response(&answer[..16], 5).is_none());
    assert!(decode_application_response(&answer[..15], 5).is_none());
    let decodes = |status, body: &[u8]| {
        let answer = encode_application_response(5, status, body).unwrap();
        decode_application_response(&answer, 5).is_some()
    };
    assert!(!decodes(application::TRANSPORT_ERROR, b""));
    assert!(decodes(application::CANCELLED, b""));
    assert!(!decodes(application::CANCELLED, b"x"));
    assert!(!decodes(application::CANCELLED + 1, b""));
}
