//! A JSON tree that keeps member order and duplicate keys, as yyjson does.
//!
//! `serde_json::Value` sorts object members unless another crate turns on
//! `preserve_order`, and it drops duplicate keys. Hook edits rewrite a whole
//! event array, foreign entries included, so both would change user data.

use std::fmt;
use std::io;

use serde::de::{
    Deserialize, Deserializer, Error as _, MapAccess, SeqAccess, Visitor,
};
use serde::ser::{Error as _, Serialize, SerializeMap, Serializer};
use serde_json::ser::{CharEscape, Formatter, PrettyFormatter};
use serde_json::value::RawValue;

use super::{HookError, HookResult};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Node {
    Null,
    Bool(bool),
    Signed(i64),
    Unsigned(u64),
    /// The number as the document spelled it. Printing a parsed `f64` would
    /// change the digits of a foreign entry's number, and for some its value.
    Real(String),
    String(String),
    Array(Vec<Node>),
    Object(Vec<(String, Node)>),
}

/// C compares strings with `strcmp`, which stops at an embedded NUL.
pub(super) fn c_str(text: &str) -> &str {
    text.split('\0').next().unwrap_or_default()
}

impl Node {
    /// The first member named `key`. `None` for anything but an object.
    pub(super) fn get(&self, key: &str) -> Option<&Node> {
        match self {
            Self::Object(members) => members
                .iter()
                .find_map(|(name, value)| (name == key).then_some(value)),
            _ => None,
        }
    }

    pub(super) fn get_mut(&mut self, key: &str) -> Option<&mut Node> {
        match self {
            Self::Object(members) => members
                .iter_mut()
                .find_map(|(name, value)| (name == key).then_some(value)),
            _ => None,
        }
    }

    pub(super) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(c_str(text)),
            _ => None,
        }
    }

    pub(super) fn as_array(&self) -> Option<&Vec<Node>> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    pub(super) fn as_array_mut(&mut self) -> Option<&mut Vec<Node>> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    pub(super) fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }

    pub(super) fn str(text: &str) -> Self {
        Self::String(text.to_owned())
    }

    /// Parse a document the way the C did: strict JSON plus comments and
    /// trailing commas.
    pub(super) fn parse(document: &[u8]) -> HookResult<Self> {
        serde_json::from_slice(&strip_jsonc(document)?).map_err(|_| HookError)
    }

    /// Parse strict JSON, as yyjson does with no read flags.
    pub(crate) fn parse_strict(document: &[u8]) -> Option<Self> {
        serde_json::from_slice(document).ok()
    }

    /// Pretty-print with four spaces, as `YYJSON_WRITE_PRETTY` does.
    pub(super) fn pretty(&self) -> HookResult<Vec<u8>> {
        let mut out = Vec::new();
        let formatter = YyjsonPretty(PrettyFormatter::with_indent(b"    "));
        let mut serializer =
            serde_json::Serializer::with_formatter(&mut out, formatter);
        self.serialize(&mut serializer).map_err(|_| HookError)?;
        Ok(out)
    }
}

/// Blank out `//` and `/* */` comments and the comma before a closing
/// bracket, leaving every other byte in place for the strict parser.
fn strip_jsonc(document: &[u8]) -> HookResult<Vec<u8>> {
    let mut out = document.to_vec();
    // The last two bytes that were neither whitespace nor comment, with the
    // position of the newer one.
    let mut previous = None;
    let mut last: Option<(usize, u8)> = None;
    let mut at = 0;
    while at < document.len() {
        let byte = document[at];
        match byte {
            b'"' => {
                at += 1;
                while at < document.len() && document[at] != b'"' {
                    at += if document[at] == b'\\' { 2 } else { 1 };
                }
            }
            b'/' if document.get(at + 1) == Some(&b'/') => {
                let end = document[at..]
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(document.len(), |offset| at + offset);
                out[at..end].fill(b' ');
                at = end;
                continue;
            }
            b'/' if document.get(at + 1) == Some(&b'*') => {
                let end = document[at + 2..]
                    .windows(2)
                    .position(|pair| pair == b"*/")
                    .map(|offset| at + offset + 4)
                    .ok_or(HookError)?;
                out[at..end].fill(b' ');
                at = end;
                continue;
            }
            b' ' | b'\t' | b'\n' | b'\r' => {
                at += 1;
                continue;
            }
            b']' | b'}' => {
                if let Some((comma, b',')) = last
                    && !matches!(previous, None | Some(b'[' | b'{' | b','))
                {
                    out[comma] = b' ';
                }
            }
            _ => {}
        }
        previous = last.map(|(_, byte)| byte);
        last = Some((at, byte));
        at += 1;
    }
    Ok(out)
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Node, E> {
        Ok(Node::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Node, E> {
        Ok(Node::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Node, E> {
        Ok(Node::Signed(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Node, E> {
        Ok(Node::Unsigned(value))
    }

    // `Node::deserialize` fills in the source text.
    fn visit_f64<E>(self, _: f64) -> Result<Node, E> {
        Ok(Node::Real(String::new()))
    }

    fn visit_str<E>(self, value: &str) -> Result<Node, E> {
        Ok(Node::str(value))
    }

    fn visit_string<E>(self, value: String) -> Result<Node, E> {
        Ok(Node::String(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Node::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut members = Vec::new();
        while let Some(member) = map.next_entry()? {
            members.push(member);
        }
        Ok(Node::Object(members))
    }
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        // Take the value's source first: a visitor only sees a real after
        // it became an `f64`. Each nesting level reads its text once more,
        // which is fine for settings files.
        let raw = <&RawValue>::deserialize(deserializer)?;
        let node = serde_json::Deserializer::from_str(raw.get())
            .deserialize_any(NodeVisitor)
            .map_err(D::Error::custom)?;
        Ok(match node {
            Node::Real(_) => Node::Real(raw.get().to_owned()),
            node => node,
        })
    }
}

impl Serialize for Node {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(value) => serializer.serialize_bool(*value),
            Self::Signed(value) => serializer.serialize_i64(*value),
            Self::Unsigned(value) => serializer.serialize_u64(*value),
            Self::Real(text) => serde_json::from_str::<&RawValue>(text)
                .map_err(S::Error::custom)?
                .serialize(serializer),
            Self::String(value) => serializer.serialize_str(value),
            Self::Array(items) => serializer.collect_seq(items),
            Self::Object(members) => {
                let mut map = serializer.serialize_map(Some(members.len()))?;
                for (name, value) in members {
                    map.serialize_entry(name, value)?;
                }
                map.end()
            }
        }
    }
}

/// `PrettyFormatter`, except control characters are escaped with the
/// uppercase hex digits yyjson writes.
struct YyjsonPretty(PrettyFormatter<'static>);

macro_rules! forward {
    ($($name:ident($($arg:ident: $kind:ty),*);)*) => {$(
        fn $name<W: ?Sized + io::Write>(
            &mut self,
            writer: &mut W,
            $($arg: $kind),*
        ) -> io::Result<()> {
            self.0.$name(writer, $($arg),*)
        }
    )*};
}

impl Formatter for YyjsonPretty {
    forward! {
        begin_array();
        end_array();
        begin_array_value(first: bool);
        end_array_value();
        begin_object();
        end_object();
        begin_object_key(first: bool);
        begin_object_value();
        end_object_value();
    }

    fn write_char_escape<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        escape: CharEscape,
    ) -> io::Result<()> {
        match escape {
            CharEscape::AsciiControl(byte) => write!(writer, "\\u{byte:04X}"),
            other => self.0.write_char_escape(writer, other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_comments_and_trailing_commas_only() {
        let node = Node::parse(
            b"// lead\n{ /* a */ \"b\": [1, 2, /* x */ ], \"s\": \"//, ]\", }\n",
        )
        .unwrap();
        assert_eq!(
            node.get("b"),
            Some(&Node::Array(vec![Node::Unsigned(1), Node::Unsigned(2)]))
        );
        assert_eq!(node.get("s").and_then(Node::as_str), Some("//, ]"));
        for bad in [
            &b"{\"a\": 1 /* open"[..],
            b"[,]",
            b"[1,,]",
            b"{,}",
            b"{'a': 1}",
            b"",
            b"{} x",
        ] {
            assert!(
                Node::parse(bad).is_err(),
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn pretty_keeps_member_order_and_duplicates() {
        let node =
            Node::parse(b"[{\"z\":1,\"a\":-2,\"z\":1.5,\"e\":[],\"o\":{}}]")
                .unwrap();
        assert_eq!(
            String::from_utf8(node.pretty().unwrap()).unwrap(),
            "[\n    {\n        \"z\": 1,\n        \"a\": -2,\n        \
             \"z\": 1.5,\n        \"e\": [],\n        \"o\": {}\n    }\n]"
        );
    }

    #[test]
    fn reals_print_as_the_document_spelled_them() {
        let source = "[\n    9007199254740993.0,\n    0.000001,\n    \
                      1.50,\n    -0.0,\n    1E+2,\n    18446744073709551616\n]";
        let node = Node::parse(source.as_bytes()).unwrap();
        assert_eq!(String::from_utf8(node.pretty().unwrap()).unwrap(), source);
        assert!(Node::parse(b"[1e999]").is_err());
    }

    #[test]
    fn pretty_escapes_like_yyjson() {
        let node = Node::str("a\u{1f}\n\"\\/\u{7f}é");
        assert_eq!(
            String::from_utf8(node.pretty().unwrap()).unwrap(),
            "\"a\\u001F\\n\\\"\\\\/\u{7f}é\""
        );
    }

    #[test]
    fn strings_compare_up_to_an_embedded_nul() {
        let node = Node::parse(b"\"abc\\u0000xyz\"").unwrap();
        assert_eq!(node.as_str(), Some("abc"));
    }
}
