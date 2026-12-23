//! Reads the members of a JSON request body as yyjson does. Skipping a value
//! does not recurse, so a deeply nested body cannot overflow the stack.

use std::fmt;

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

/// One JSON value that yyjson would accept.
#[derive(Clone, Copy)]
pub(super) struct Json<'a>(&'a str);

pub(super) struct Members<'a>(Vec<(String, Json<'a>)>);

impl<'a> Json<'a> {
    pub(super) fn parse(body: &'a [u8]) -> Option<Self> {
        let text = std::str::from_utf8(body).ok()?;
        let value: &RawValue = serde_json::from_str(text).ok()?;
        literals_are_valid(value.get()).then_some(Self(value.get()))
    }

    pub(super) fn is_string(self) -> bool {
        self.0.starts_with('"')
    }

    /// A string up to its first NUL, as C reads it.
    pub(super) fn text(self) -> Option<String> {
        let mut text: String = self
            .is_string()
            .then(|| serde_json::from_str(self.0).ok())??;
        text.truncate(c_len(&text));
        Some(text)
    }

    /// The members of an object, or `None` for any other value.
    pub(super) fn members(self) -> Option<Members<'a>> {
        serde_json::from_str(self.0).ok()
    }
}

fn c_len(text: &str) -> usize {
    text.find('\0').unwrap_or(text.len())
}

impl<'a> Members<'a> {
    /// `yyjson_obj_get`: the first member with this exact name.
    pub(super) fn first(&self, name: &str) -> Option<Json<'a>> {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map(|entry| entry.1)
    }

    /// Every member whose name `strcmp` finds equal to `name`.
    pub(super) fn named(&self, name: &str) -> impl Iterator<Item = Json<'a>> {
        self.0
            .iter()
            .filter(move |(key, _)| &key[..c_len(key)] == name)
            .map(|entry| entry.1)
    }

    /// The member `name`, or `None` when it is missing or repeated.
    pub(super) fn unique(&self, name: &str) -> Option<Json<'a>> {
        let mut named = self.named(name);
        named.next().filter(|_| named.next().is_none())
    }
}

impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct Collect;

        impl<'de> Visitor<'de> for Collect {
            type Value = Members<'de>;

            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                let mut members = Vec::new();
                while let Some((key, value)) =
                    map.next_entry::<String, &RawValue>()?
                {
                    members.push((key, Json(value.get())));
                }
                Ok(Members(members))
            }
        }

        deserializer.deserialize_map(Collect)
    }
}

/// serde_json skips a value without looking at lone surrogates or at numbers
/// too large for a double. yyjson refuses both. `json` is otherwise valid.
fn literals_are_valid(json: &str) -> bool {
    let bytes = json.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        match bytes[at] {
            b'"' => {
                at += 1;
                while bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
                at += 1;
                if serde_json::from_str::<String>(&json[start..at]).is_err() {
                    return false;
                }
            }
            b'-' | b'0'..=b'9' => {
                while let Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') =
                    bytes.get(at)
                {
                    at += 1;
                }
                if !json[start..at].parse().is_ok_and(f64::is_finite) {
                    return false;
                }
            }
            _ => at += 1,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_what_yyjson_accepts() {
        for (body, valid) in [
            (r#" {"a":[1,-2.5e3,"\ud83d\ude00\\"]} "#, true),
            ("null", true),
            ("", false),
            ("{} x", false),
            ("{}\0", false),
            (r#"{"a":1,}"#, false),
            ("[01]", false),
            (r#""\ud800""#, false),
            (r#"{"\udc00":1}"#, false),
            ("[1e999]", false),
            ("[1e-999]", true),
        ] {
            assert_eq!(Json::parse(body.as_bytes()).is_some(), valid, "{body}");
        }
        assert!(Json::parse(b"\"\xff\"").is_none());
    }

    #[test]
    fn deep_nesting_uses_no_stack() {
        let depth = 500_000;
        let nested = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        let body = format!(r#"{{"x":{nested},"a":"b"}}"#);
        let members = Json::parse(body.as_bytes()).unwrap().members().unwrap();
        assert_eq!(members.first("a").unwrap().text().unwrap(), "b");
        assert!(Json::parse("[".repeat(depth).as_bytes()).is_none());
    }

    #[test]
    fn members_keep_duplicates_and_c_names() {
        let body = br#"{"a":1,"a":2,"b\u0000x":"y\u0000z","c":3}"#;
        let members = Json::parse(body).unwrap().members().unwrap();
        assert_eq!(members.first("a").unwrap().0, "1");
        assert!(members.unique("a").is_none());
        assert!(members.first("b").is_none());
        assert_eq!(members.unique("b").unwrap().text().unwrap(), "y");
        assert!(members.unique("c").unwrap().text().is_none());
        assert!(Json::parse(b"[1]").unwrap().members().is_none());
    }
}
