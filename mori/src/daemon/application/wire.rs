//! The bytes a thin client and the daemon application exchange.
//!
//! A request starts with one kind byte. Lengths are big-endian `u32`.

use std::ffi::{CStr, CString};

pub(super) const SET_CONTEXT: u8 = 1;
pub(super) const MCP: u8 = 2;
pub(super) const TOOL: u8 = 3;
pub(super) const HOOK_AUGMENT: u8 = 4;
pub(super) const SET_UI_CONFIG: u8 = 5;
pub(super) const UI_READINESS_PROOF: u8 = 6;

pub(super) const UI_ENABLED: u8 = 1 << 0;
pub(super) const UI_PORT: u8 = 1 << 1;

pub(super) const PROFILE_ALL: u8 = 0;
const PROFILE_SCOUT: u8 = 2;

pub(super) const DIGEST_LEN: usize = 32;
const CONTEXT_HEADER: usize = 19;
const TOOL_HEADER: usize = 5;
const UI_CONFIG_LEN: usize = 7;

/// `CBM_DAEMON_RUNTIME_APPLICATION_PAYLOAD_MAX`.
pub(super) const PAYLOAD_MAX: usize =
    crate::ipc::MAX_FRAME_PAYLOAD as usize - 16;

fn get_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// Text is never empty and never holds a NUL.
fn text(bytes: &[u8]) -> Option<CString> {
    if bytes.is_empty() {
        return None;
    }
    CString::new(bytes).ok()
}

fn optional_text(bytes: &[u8]) -> Option<Option<CString>> {
    if bytes.is_empty() {
        Some(None)
    } else {
        text(bytes).map(Some)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Context {
    pub(super) root: CString,
    pub(super) allowed: Option<CString>,
    pub(super) profile: u8,
    pub(super) event: Option<CString>,
    pub(super) dialect: Option<CString>,
}

/// `None` when the profile is unknown, a restricted profile carries a hook, or
/// the request does not fit one frame.
pub(super) fn encode_context(
    root: &CStr,
    allowed: Option<&CStr>,
    profile: i32,
    event: Option<&CStr>,
    dialect: Option<&CStr>,
) -> Option<Vec<u8>> {
    let profile = u8::try_from(profile)
        .ok()
        .filter(|&value| value <= PROFILE_SCOUT)?;
    let bytes = |value: Option<&'_ CStr>| {
        value
            .map(|text| text.to_bytes().to_vec())
            .unwrap_or_default()
    };
    let root = root.to_bytes();
    let (allowed_bytes, event, dialect) =
        (bytes(allowed), bytes(event), bytes(dialect));
    if profile != PROFILE_ALL && !(event.is_empty() && dialect.is_empty()) {
        return None;
    }
    let total = CONTEXT_HEADER
        + root.len()
        + allowed_bytes.len()
        + event.len()
        + dialect.len();
    if total > PAYLOAD_MAX {
        return None;
    }
    let mut request = Vec::with_capacity(total);
    request.push(SET_CONTEXT);
    request.extend((root.len() as u32).to_be_bytes());
    request.push(u8::from(allowed.is_some()));
    request.extend((allowed_bytes.len() as u32).to_be_bytes());
    request.push(profile);
    request.extend((event.len() as u32).to_be_bytes());
    request.extend((dialect.len() as u32).to_be_bytes());
    for part in [root, &allowed_bytes, &event, &dialect] {
        request.extend(part);
    }
    Some(request)
}

pub(super) fn decode_context(request: &[u8]) -> Option<Context> {
    if request.len() < CONTEXT_HEADER {
        return None;
    }
    let allowed_present = match request[5] {
        0 => false,
        1 => true,
        _ => return None,
    };
    let profile = request[10];
    let lengths = [
        get_u32(request, 1)?,
        get_u32(request, 6)?,
        get_u32(request, 11)?,
        get_u32(request, 15)?,
    ];
    let expected = CONTEXT_HEADER as u64
        + lengths.iter().map(|&length| u64::from(length)).sum::<u64>();
    let [root, allowed, event, dialect] = lengths.map(|n| n as usize);
    if expected != request.len() as u64
        || (!allowed_present && allowed != 0)
        || profile > PROFILE_SCOUT
        || (profile != PROFILE_ALL && (event != 0 || dialect != 0))
    {
        return None;
    }
    let (root, rest) = request[CONTEXT_HEADER..].split_at(root);
    let (allowed, rest) = rest.split_at(allowed);
    let (event, dialect) = rest.split_at(event);
    Some(Context {
        root: text(root)?,
        allowed: if allowed_present {
            Some(text(allowed)?)
        } else {
            None
        },
        profile,
        event: optional_text(event)?,
        dialect: optional_text(dialect)?,
    })
}

/// A request that is one kind byte and text.
pub(super) fn encode_text(kind: u8, message: &CStr) -> Option<Vec<u8>> {
    let message = message.to_bytes();
    if message.is_empty() || message.len() + 1 > PAYLOAD_MAX {
        return None;
    }
    Some([&[kind], message].concat())
}

pub(super) fn decode_text(request: &[u8]) -> Option<CString> {
    text(request.get(1..)?)
}

pub(super) fn encode_tool(tool: &CStr, args: &CStr) -> Option<Vec<u8>> {
    let (tool, args) = (tool.to_bytes(), args.to_bytes());
    if tool.is_empty()
        || args.is_empty()
        || TOOL_HEADER + tool.len() + args.len() > PAYLOAD_MAX
    {
        return None;
    }
    let length = (tool.len() as u32).to_be_bytes();
    Some([&[TOOL], &length[..], tool, args].concat())
}

pub(super) fn decode_tool(request: &[u8]) -> Option<(CString, CString)> {
    let length = get_u32(request, 1)? as usize;
    let payload = &request[TOOL_HEADER..];
    if length >= payload.len() {
        return None;
    }
    let (tool, args) = payload.split_at(length);
    Some((text(tool)?, text(args)?))
}

/// A masked change to the saved UI configuration.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct UiConfig {
    pub(super) enabled: Option<bool>,
    pub(super) port: Option<u16>,
}

/// `None` for an empty or unknown mask, a port out of range, or a value in a
/// field the mask leaves out.
pub(super) fn encode_ui_config(
    mask: u8,
    enabled: bool,
    port: i32,
) -> Option<[u8; UI_CONFIG_LEN]> {
    let port = u32::try_from(port).ok()?;
    let mut request = [0; UI_CONFIG_LEN];
    request[..3].copy_from_slice(&[SET_UI_CONFIG, mask, u8::from(enabled)]);
    request[3..].copy_from_slice(&port.to_be_bytes());
    decode_ui_config(&request).map(|_| request)
}

pub(super) fn decode_ui_config(request: &[u8]) -> Option<UiConfig> {
    let &[_, mask, enabled, ref port @ ..] = request else {
        return None;
    };
    let port = u32::from_be_bytes(port.try_into().ok()?);
    if mask == 0 || mask & !(UI_ENABLED | UI_PORT) != 0 {
        return None;
    }
    let enabled = match (mask & UI_ENABLED != 0, enabled) {
        (true, value @ 0..=1) => Some(value == 1),
        (false, 0) => None,
        _ => return None,
    };
    let port = match (mask & UI_PORT != 0, port) {
        (true, 1..=0xffff) => Some(port as u16),
        (false, 0) => None,
        _ => return None,
    };
    Some(UiConfig { enabled, port })
}

pub(super) fn encode_readiness(
    challenge: &[u8; DIGEST_LEN],
) -> [u8; 1 + DIGEST_LEN] {
    let mut request = [UI_READINESS_PROOF; 1 + DIGEST_LEN];
    request[1..].copy_from_slice(challenge);
    request
}

pub(super) fn decode_readiness(request: &[u8]) -> Option<&[u8; DIGEST_LEN]> {
    request.get(1..)?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_round_trips_every_field() {
        for (allowed, profile, event, dialect) in [
            (None, 0, None, None),
            (Some(c"/a"), 0, Some(c"PreToolUse"), Some(c"copilot")),
            (Some(c"/a"), 2, None, None),
        ] {
            let request =
                encode_context(c"/root", allowed, profile, event, dialect)
                    .unwrap();
            assert_eq!(
                decode_context(&request).unwrap(),
                Context {
                    root: c"/root".into(),
                    allowed: allowed.map(CStr::to_owned),
                    profile: profile as u8,
                    event: event.map(CStr::to_owned),
                    dialect: dialect.map(CStr::to_owned),
                }
            );
        }
    }

    #[test]
    fn context_layout_is_fixed() {
        assert_eq!(
            encode_context(c"/r", Some(c"/ab"), 0, Some(c"e"), Some(c"dd"))
                .unwrap(),
            b"\x01\0\0\0\x02\x01\0\0\0\x03\0\0\0\0\x01\0\0\0\x02/r/abedd"
        );
    }

    #[test]
    fn context_refuses_what_the_daemon_would() {
        assert_eq!(encode_context(c"/r", None, 3, None, None), None);
        assert_eq!(encode_context(c"/r", None, -1, None, None), None);
        assert_eq!(encode_context(c"/r", None, 1, Some(c"e"), None), None);
        let good = encode_context(c"/r", None, 0, None, None).unwrap();
        for length in 0..good.len() {
            assert_eq!(decode_context(&good[..length]), None);
        }
        // Lengths that only add up when they wrap.
        let mut wrapped = good.clone();
        wrapped[1..5].fill(0xff);
        wrapped[6..10].fill(0xff);
        assert_eq!(decode_context(&wrapped), None);
    }

    #[test]
    fn payload_limit_is_inclusive() {
        let fits = CString::new(vec![b'x'; PAYLOAD_MAX - 1]).unwrap();
        assert_eq!(encode_text(MCP, &fits).unwrap().len(), PAYLOAD_MAX);
        let over = CString::new(vec![b'x'; PAYLOAD_MAX]).unwrap();
        assert_eq!(encode_text(MCP, &over), None);
        assert_eq!(encode_tool(c"tool", &fits), None);
        assert_eq!(encode_context(&fits, None, 0, None, None), None);
    }

    #[test]
    fn tool_needs_a_name_and_arguments() {
        let request = encode_tool(c"t", c"{}").unwrap();
        assert_eq!(request, b"\x03\0\0\0\x01t{}");
        assert_eq!(decode_tool(&request), Some((c"t".into(), c"{}".into())));
        for bad in [
            &b"\x03\0\0\0"[..],
            b"\x03\0\0\0\x01",
            b"\x03\0\0\0\x01t",
            b"\x03\0\0\0\0t{}",
            b"\x03\xff\xff\xff\xfft{}",
            b"\x03\0\0\0\x01t{\0",
        ] {
            assert_eq!(decode_tool(bad), None, "{bad:?}");
        }
        assert_eq!(encode_tool(c"", c"{}"), None);
        assert_eq!(encode_tool(c"t", c""), None);
    }

    #[test]
    fn ui_config_is_canonical() {
        let both = UI_ENABLED | UI_PORT;
        assert_eq!(
            encode_ui_config(both, true, 9749).unwrap(),
            [5, 3, 1, 0, 0, 0x26, 0x15]
        );
        assert_eq!(
            decode_ui_config(&[5, UI_PORT, 0, 0, 0, 0xff, 0xff]),
            Some(UiConfig {
                enabled: None,
                port: Some(65535)
            })
        );
        for (mask, enabled, port) in [
            (0, false, 0),
            (4, false, 0),
            (UI_ENABLED, true, 1),
            (UI_PORT, true, 1),
            (UI_PORT, false, 0),
            (UI_PORT, false, -1),
            (UI_PORT, false, 65536),
        ] {
            assert_eq!(encode_ui_config(mask, enabled, port), None);
        }
        assert_eq!(decode_ui_config(&[5, UI_ENABLED, 2, 0, 0, 0, 0]), None);
        assert_eq!(decode_ui_config(&[5, UI_ENABLED, 1, 0, 0, 0]), None);
        assert_eq!(decode_ui_config(&[5, UI_ENABLED, 1, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn readiness_challenge_is_one_digest() {
        let request = encode_readiness(&[7; DIGEST_LEN]);
        assert_eq!(request[0], UI_READINESS_PROOF);
        assert_eq!(decode_readiness(&request), Some(&[7; DIGEST_LEN]));
        assert_eq!(decode_readiness(&request[..DIGEST_LEN]), None);
        assert_eq!(decode_readiness(&[]), None);
    }
}
