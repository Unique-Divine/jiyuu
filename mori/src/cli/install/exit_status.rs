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
        .filter(|value| value.len() < 64)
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
    let int = |key: &str| {
        payload[key]
            .as_i64()
            .or_else(|| payload[key].as_u64().map(|value| value as i64))
            .unwrap_or(0) as std::ffi::c_long
    };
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
#[path = "exit_status_test.rs"]
mod tests;

// Read the opt-in gate with the same settings resolver as the C build.
#[cfg(feature = "native-engine-abi")]
pub(super) fn index_exit_status(result: Option<&[u8]>, base: i32) -> i32 {
    use std::ffi::{CStr, c_char, c_long};
    unsafe extern "C" {
        fn cbm_env_long(name: *const c_char, out: *mut c_long) -> bool;
    }
    let mut unusable = 0;
    let mut partial = 10;
    // SAFETY: the environment name and threshold names are NUL terminated.
    // The CLI reads these settings before running the gate.
    unsafe {
        let raw = libc::getenv(c"CBM_GATE".as_ptr());
        if raw.is_null() || matches!(CStr::from_ptr(raw).to_bytes(), b"" | b"0")
        {
            return base;
        }
        if !cbm_env_long(c"CBM_GATE_MAX_UNUSABLE".as_ptr(), &mut unusable) {
            unusable = 0;
        }
        if !cbm_env_long(c"CBM_GATE_MAX_PARTIAL_PCT".as_ptr(), &mut partial) {
            partial = 10;
        }
    }
    grade(
        result,
        base,
        Some("1"),
        Some(&unusable.to_string()),
        Some(&partial.to_string()),
    )
}
