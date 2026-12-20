use super::*;
use serde_json::json;

fn grade_payload(
    payload: Value,
    base: i32,
    gate: Option<&str>,
    unusable: Option<&str>,
    partial: Option<&str>,
) -> i32 {
    let envelope = json!({"content":[{"text":payload.to_string()}]}).to_string();
    grade(Some(envelope.as_bytes()), base, gate, unusable, partial)
}

#[test]
fn cli_raw_mcp_result_preserves_tool_error_status() {
    assert!(mcp_result_is_error(Some(
        br#"{"content":[],"isError":true}"#
    )));
    for result in [
        br#"{"content":[],"isError":false}"#.as_slice(),
        br#"{"content":[{"text":"\"isError\":true"}]}"#,
        br#"{"isError":"true"}"#,
        b"not-json",
    ] {
        assert!(!mcp_result_is_error(Some(result)));
    }
    assert!(!mcp_result_is_error(None));
}

#[test]
fn cli_maintenance_cancellation_forces_failure_status() {
    assert_eq!(after_maintenance(0, false), 0);
    assert_eq!(after_maintenance(7, false), 7);
    assert_eq!(after_maintenance(0, true), 1);
    assert_eq!(after_maintenance(7, true), 7);
}

#[test]
fn quality_and_target_contract() {
    assert_eq!([OK, FAILURE, QUALITY, TARGET], [0, 1, 10, 11]);
    let grade =
        |payload, base| grade_payload(payload, base, Some("1"), None, None);
    assert_eq!(grade(json!({"status":"ok","files_indexed":4}), OK), OK);
    assert_eq!(
        grade(
            json!({"status":"ok","files_indexed":5,"parse_unusable_count":1}),
            OK
        ),
        QUALITY
    );
    for (partial, expected) in [(20, QUALITY), (10, OK), (11, QUALITY)] {
        assert_eq!(
            grade(
                json!({"status":"ok","files_indexed":100,"parse_partial_count":partial}),
                OK
            ),
            expected
        );
    }
    assert_eq!(grade(json!({"status":"degraded"}), OK), QUALITY);
    assert_eq!(
        grade(
            json!({"status":"error","reason":"target_unavailable"}),
            FAILURE
        ),
        TARGET
    );
    for base in [OK, FAILURE] {
        assert_eq!(
            grade(json!({"status":"error","reason":"pipeline_failed"}), base),
            FAILURE
        );
    }
    assert_eq!(
        grade(json!({"status":"ok","files_indexed":9}), FAILURE),
        FAILURE
    );
    assert_eq!(
        grade(json!({"status":"ok","parse_partial_count":20}), OK),
        OK
    );
    assert_eq!(
        grade(
            json!({"status":"ok","files_indexed":0,"parse_partial_count":20}),
            OK
        ),
        OK
    );
}

#[test]
fn gate_and_thresholds() {
    let payload =
        json!({"status":"ok","files_indexed":100,"parse_partial_count":20});
    for gate in [None, Some(""), Some("0")] {
        assert_eq!(grade_payload(payload.clone(), OK, gate, None, None), OK);
    }
    for bad in [
        "abc",
        "1O",
        "50pct",
        " 50",
        "50 ",
        "",
        "5e1",
        "50.0",
        "99999999999999999999999",
    ] {
        assert_eq!(
            grade_payload(payload.clone(), OK, Some("1"), None, Some(bad)),
            QUALITY
        );
    }
    for max in ["50", "-1"] {
        assert_eq!(
            grade_payload(payload.clone(), OK, Some("1"), None, Some(max)),
            OK
        );
    }
    assert_eq!(
        grade_payload(
            json!({"status":"degraded"}),
            OK,
            Some("1"),
            Some("-1"),
            Some("-1")
        ),
        QUALITY
    );
    assert_eq!(
        grade_payload(
            json!({"status":"ok","parse_unusable_count":3}),
            OK,
            Some("1"),
            Some("5"),
            None
        ),
        OK
    );
}

#[test]
fn silence_preserves_base_status() {
    for input in [
        None,
        Some(b"".as_slice()),
        Some(b"not json at all"),
        Some(br#"{"content":[]}"#),
        Some(br#"{"content":[{"text":"plain text"}]}"#),
    ] {
        for base in [OK, FAILURE] {
            assert_eq!(grade(input, base, Some("1"), None, None), base);
        }
    }
}

#[test]
fn cli_index_exit_gate_off_keeps_base_status() {
    let quality = json!({"status":"ok","files_indexed":10,
        "parse_partial_count":5,"parse_unusable_count":1});
    let target = json!({"status":"error","reason":"target_unavailable"});
    let on = Some("1");
    assert_eq!(grade_payload(quality.clone(), OK, on, None, None), QUALITY);
    assert_eq!(
        grade_payload(target.clone(), FAILURE, on, None, None),
        TARGET
    );
    assert_eq!(grade_payload(target, FAILURE, None, None, None), FAILURE);
    for gate in [None, Some("0"), Some("")] {
        assert_eq!(grade_payload(quality.clone(), OK, gate, None, None), OK);
    }
}

#[test]
fn cli_index_exit_thresholds_and_missing_denominator() {
    let on = Some("1");
    let three_unusable = json!({"status":"ok","files_indexed":50,
        "parse_partial_count":0,"parse_unusable_count":3});
    assert_eq!(
        grade_payload(three_unusable.clone(), OK, on, None, None),
        QUALITY
    );
    assert_eq!(grade_payload(three_unusable, OK, on, Some("5"), None), OK);
    let noisy = json!({"status":"ok","files_indexed":100,
        "parse_partial_count":99,"parse_unusable_count":7});
    assert_eq!(grade_payload(noisy, OK, on, Some("-1"), Some("-1")), OK);
    assert_eq!(
        grade_payload(
            json!({"status":"ok","parse_unusable_count":1}),
            OK,
            on,
            None,
            None
        ),
        QUALITY
    );
}
