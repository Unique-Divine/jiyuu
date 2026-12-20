use serde_json::Value;

pub(super) const OK: i32 = 0;
pub(super) const FAILURE: i32 = 1;
pub(super) const QUALITY: i32 = 10;
pub(super) const TARGET: i32 = 11;

pub(super) fn mcp_result_is_error(result: Option<&[u8]>) -> bool {
    result
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .is_some_and(|value| value["isError"].as_bool() == Some(true))
}

pub(super) fn after_maintenance(status: i32, cancelled: bool) -> i32 {
    if cancelled && status == OK {
        FAILURE
    } else {
        status
    }
}

fn threshold(value: Option<&str>, default: i128) -> i128 {
    value
        .and_then(|value| value.parse::<std::ffi::c_long>().ok())
        .map_or(default, i128::from)
}

pub(super) fn grade(
    result: Option<&[u8]>,
    base: i32,
    gate: Option<&str>,
    max_unusable: Option<&str>,
    max_partial_pct: Option<&str>,
) -> i32 {
    if matches!(gate, None | Some("" | "0")) {
        return base;
    }
    let Some(payload) = result
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .and_then(|envelope| {
            serde_json::from_str::<Value>(
                envelope["content"].get(0)?["text"].as_str()?,
            )
            .ok()
        })
    else {
        return base;
    };
    if payload["status"] == "error" {
        if payload["reason"] == "target_unavailable" {
            return TARGET;
        }
        return if base == OK { FAILURE } else { base };
    }
    if base != OK {
        return base;
    }
    let int = |key: &str| payload[key].as_i64().unwrap_or(0);
    let max_unusable = threshold(max_unusable, 0);
    let max_partial_pct = threshold(max_partial_pct, 10);
    let files = int("files_indexed");
    let unusable = int("parse_unusable_count");
    let partial = int("parse_partial_count");
    if payload["status"] == "degraded"
        || (max_unusable >= 0 && i128::from(unusable) > max_unusable)
        || (max_partial_pct >= 0
            && files > 0
            && i128::from(partial) * 100 > max_partial_pct * i128::from(files))
    {
        QUALITY
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn grade_payload(
        payload: Value,
        base: i32,
        gate: Option<&str>,
        unusable: Option<&str>,
        partial: Option<&str>,
    ) -> i32 {
        let envelope =
            json!({"content":[{"text":payload.to_string()}]}).to_string();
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
                grade(
                    json!({"status":"error","reason":"pipeline_failed"}),
                    base
                ),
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
}
