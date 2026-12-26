//! JSON-RPC preserves the first duplicate member and the request ID's type.
use super::{Value, json, text};
use crate::compact::encode;

// Include parsing, rendering and recursive drop on the same stack. Ordinary
// requests stay on the daemon thread, whose stack is only 256 KiB.
pub(super) fn with_json<T: Send>(
    raw: &[u8],
    f: impl FnOnce(Option<Value>) -> T + Send,
) -> Option<T> {
    let mut depth = 0usize;
    let mut string = false;
    let mut escaped = false;
    for byte in raw {
        if escaped {
            escaped = false;
            continue;
        }
        match *byte {
            b'\\' if string => escaped = true,
            b'"' => string = !string,
            b'{' | b'[' if !string => depth += 1,
            b'}' | b']' if !string => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth > 16 {
            return std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .stack_size(32 * 1024 * 1024)
                    .spawn_scoped(scope, || f(json::parse(raw)))
                    .ok()?
                    .join()
                    .ok()
            });
        }
    }
    Some(f(json::parse(raw)))
}

pub(super) fn bytes(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    json::write_value(&mut out, v);
    out
}

#[derive(Default)]
pub(crate) struct Request {
    pub version: String,
    pub method: String,
    pub id: i64,
    pub string: Option<String>,
    pub has_id: bool,
    pub params: Option<Vec<u8>>,
}

pub(crate) fn request(raw: &[u8]) -> Option<Request> {
    with_json(raw, |root| {
        let root = root?;
        let id = root.get("id");
        Some(Request {
            version: root
                .get("jsonrpc")
                .and_then(text)
                .unwrap_or("2.0")
                .to_owned(),
            method: text(root.get("method")?)?.to_owned(),
            // yyjson_get_int narrows even a 64-bit ID before storing it.
            id: id
                .and_then(Value::integer)
                .map_or(-1, |n| i64::from(n as i32)),
            string: id.and_then(text).map(str::to_owned),
            has_id: id.is_some(),
            params: root.get("params").map(bytes),
        })
    })?
}

pub(crate) fn response(
    id: i64,
    string: Option<&[u8]>,
    error: Option<&[u8]>,
    result: Option<&[u8]>,
) -> Option<Vec<u8>> {
    let mut out = br#"{"jsonrpc":"2.0","id":"#.to_vec();
    if let Some(s) = string {
        let s = str::from_utf8(s)
            .map(std::borrow::Cow::Borrowed)
            .unwrap_or_else(|_| encode(s));
        json::write_str(&mut out, s.as_bytes());
    } else {
        out.extend_from_slice(id.to_string().as_bytes());
    }
    if let Some(raw) = error.or(result) {
        with_json(raw, |value| {
            if let Some(v) = value {
                out.extend_from_slice(if error.is_some() {
                    br#","error":"#
                } else {
                    br#","result":"#
                });
                json::write_value(&mut out, &v);
            }
        })?;
    } else {
        out.extend_from_slice(br#","result":null"#);
    }
    out.push(b'}');
    Some(out)
}

pub(super) fn error(code: i32, message: &[u8]) -> Vec<u8> {
    let mut out = format!(r#"{{"code":{code},"message":"#).into_bytes();
    json::write_str(&mut out, encode(message).as_bytes());
    out.push(b'}');
    out
}

pub(super) fn result(raw: &[u8], failed: bool) -> Option<Vec<u8>> {
    with_json(raw, |payload| {
        let mut out = br#"{"content":[{"type":"text","text":"#.to_vec();
        let wire = encode(raw);
        json::write_str(&mut out, wire.as_bytes());
        out.extend_from_slice(b"}]");
        if let Some(v @ Value::Object(_)) = payload {
            out.extend_from_slice(br#","structuredContent":"#);
            json::write_value(&mut out, &v);
        } else if failed {
            out.extend_from_slice(br#","structuredContent":{"error":"#);
            json::write_str(&mut out, wire.as_bytes());
            out.push(b'}');
        }
        out.extend_from_slice(if failed {
            br#","isError":true}"#
        } else {
            br#","isError":false}"#
        });
        out
    })
}

fn normalize(value: &mut Value) {
    fn escape(s: &mut String) {
        if let std::borrow::Cow::Owned(encoded) = encode(s.as_bytes()) {
            *s = encoded;
        }
    }
    match value {
        Value::Str(s) => escape(s),
        Value::Array(items) => items.iter_mut().for_each(normalize),
        Value::Object(fields) => {
            for (name, v) in fields {
                escape(name);
                normalize(v);
            }
        }
        _ => {}
    }
}

pub(super) fn notice(raw: &[u8], notice: &[u8]) -> Option<Vec<u8>> {
    let (payload, failed) = with_json(raw, |doc| {
        let doc = doc?;
        let Value::Array(content) = doc.get("content")? else {
            return None;
        };
        Some((
            text(content.first()?.get("text")?)?.to_owned(),
            matches!(doc.get("isError"), Some(Value::Bool(true))),
        ))
    })??;
    let rewritten = with_json(payload.as_bytes(), |doc| {
        if let Some(Value::Object(mut items)) = doc {
            let notice = str::from_utf8(notice)
                .map(std::borrow::Cow::Borrowed)
                .unwrap_or_else(|_| encode(notice));
            items.push(("notice".into(), Value::Str(notice.into_owned())));
            let mut obj = Value::Object(items);
            normalize(&mut obj);
            bytes(&obj)
        } else {
            [payload.as_bytes(), b"\n\n", notice].concat()
        }
    })?;
    result(&rewritten, failed)
}
