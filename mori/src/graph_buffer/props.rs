//! Property rules shared by worker merge and direct inserts.
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use std::ffi::CStr;

pub(super) fn definition(label: &[u8]) -> bool {
    matches!(
        label,
        b"Function"
            | b"Method"
            | b"Class"
            | b"Interface"
            | b"Enum"
            | b"Struct"
            | b"Trait"
            | b"Type"
            | b"Macro"
    )
}

pub(super) fn rank(label: &[u8], props: &[u8]) -> i32 {
    let marker = br#""source":"graphql_schema""#;
    match label {
        b"Macro" => 0,
        b"Route" if props.windows(marker.len()).any(|w| w == marker) => 2,
        _ => 1,
    }
}

pub(super) fn confidence(props: &CStr) -> f64 {
    let field = br#""confidence":"#;
    let Some(i) = props
        .to_bytes()
        .windows(field.len())
        .position(|w| w == field)
    else {
        return -1.0;
    };
    let mut end = std::ptr::null_mut();
    // SAFETY: the matched prefix ends within the terminated byte string.
    unsafe {
        let value = props.as_ptr().add(i + field.len());
        let n = libc::strtod(value, &mut end);
        if std::ptr::eq(value, end) { -1.0 } else { n }
    }
}

pub(super) fn replace(old: Option<&CStr>, new: Option<&CStr>) -> bool {
    let Some(new) = new.filter(|s| *s != c"{}") else {
        return false;
    };
    let Some(old) = old.filter(|s| *s != c"{}") else {
        return true;
    };
    let (a, b) = (confidence(new), confidence(old));
    a > b || (a == b && new > old)
}

// Preserve field order and raw numeric spelling (e.g. importance 0.000000).
pub(super) struct Object<'a>(pub(super) Vec<(String, &'a RawValue)>);
impl<'de> Deserialize<'de> for Object<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Object<'de>;
            fn expecting(
                &self,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                f.write_str("a property object")
            }
            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                let mut fields = Vec::new();
                while let Some(pair) = map.next_entry()? {
                    fields.push(pair);
                }
                Ok(Object(fields))
            }
        }
        d.deserialize_map(Fields)
    }
}

impl Object<'_> {
    pub(super) fn string(&self, key: &str) -> Option<String> {
        let (_, raw) = self.0.iter().find(|(name, _)| name == key)?;
        serde_json::from_str(raw.get()).ok()
    }

    fn with_field(&self, key: &str, value: Option<&str>) -> Option<String> {
        let mut out = String::from("{");
        for (name, raw) in &self.0 {
            if name == key {
                continue;
            }
            out.push_str(&serde_json::to_string(name).ok()?);
            out.push(':');
            out.push_str(raw.get());
            out.push(',');
        }
        if let Some(value) = value {
            out.push_str(&serde_json::to_string(key).ok()?);
            out.push(':');
            out.push_str(value);
        } else if out.len() > 1 {
            out.pop();
        }
        out.push('}');
        Some(out)
    }
}

pub(super) fn swift(first: &[u8], second: &[u8]) -> Option<String> {
    if ![first, second]
        .iter()
        .all(|p| p.windows(7).any(|w| w == br#""swift_"#))
    {
        return None;
    }
    let left: Object = serde_json::from_slice(first).ok()?;
    let right: Object = serde_json::from_slice(second).ok()?;
    let target = left
        .string("swift_extension")
        .or_else(|| right.string("swift_extension"))?;
    let decl = if left.string("swift_type_path").is_some() {
        &left
    } else {
        &right
    };
    if decl.string("swift_type_path")? != target {
        return None;
    }
    decl.with_field(
        "swift_extension",
        Some(&serde_json::to_string(&target).ok()?),
    )
}

#[derive(PartialOrd, Ord, PartialEq, Eq, serde::Serialize)]
pub(super) struct Span<'a> {
    pub file_path: &'a str,
    pub start_line: i32,
    pub end_line: i32,
}
pub(super) fn variants(
    props: &[u8],
    own: Option<Span<'_>>,
    spans: &mut Vec<Span<'_>>,
) -> Option<String> {
    spans.sort_unstable();
    spans.dedup();
    let only_own = spans.as_slice() == own.as_slice();
    if only_own && !props.windows(10).any(|s| s == br#""variants""#) {
        return None;
    }
    let obj: Object =
        serde_json::from_slice(props).unwrap_or_else(|_| Object(Vec::new()));
    let value = if only_own {
        None
    } else {
        Some(serde_json::to_string(spans).ok()?)
    };
    obj.with_field("variants", value.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_order_and_number_spelling() {
        let mut spans = vec![Span {
            file_path: "a",
            start_line: 1,
            end_line: 2,
        }];
        assert_eq!(
            variants(br#"{"z":0.000000,"x":true}"#, None, &mut spans).as_deref(),
            Some(
                r#"{"z":0.000000,"x":true,"variants":[{"file_path":"a","start_line":1,"end_line":2}]}"#
            )
        );
    }
}
