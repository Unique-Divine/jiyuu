//! A JSON tree that keeps member order and duplicate keys, as yyjson does.
//!
//! `serde_json::Value` sorts object members unless another crate turns on
//! `preserve_order`, and it drops duplicate keys. Hook edits rewrite a whole
//! event array, foreign entries included, so both would change user data.

use std::fmt;
use std::io;

use serde::de::{
    self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor,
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
        read(&strip_jsonc(document)?).ok_or(HookError)
    }

    /// Parse strict JSON, as yyjson does with no read flags.
    pub(crate) fn parse_strict(document: &[u8]) -> Option<Self> {
        read(document)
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
                // The same line ends as `trivia` of `config_json_like`,
                // which makes the byte edits `Node` indexes pick.
                let end = (at..document.len())
                    .find(|&end| {
                        matches!(
                            document[end..],
                            [b'\n' | b'\r', ..] | [0xe2, 0x80, 0xa8 | 0xa9, ..]
                        )
                    })
                    .unwrap_or(document.len());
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

/// The number tokens of a document, in order. A visitor only sees a real
/// after it became an `f64`, so the reader takes each number's text here.
///
/// Only position ties a text to its value: the reader must call the visitor
/// once per number token, in document order. `serde_json` feature
/// `arbitrary_precision` breaks that, because it delivers every number as a
/// map, so it must stay off for the whole build (Cargo unifies features
/// across the workspace). Comments never reach the scanner: `strip_jsonc`
/// blanks them first.
struct Numbers<'a> {
    document: &'a [u8],
    at: usize,
}

impl<'a> Iterator for Numbers<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let document = self.document;
        while let Some(&byte) = document.get(self.at) {
            match byte {
                b'"' => {
                    self.at += 1;
                    while document.get(self.at).is_some_and(|&b| b != b'"') {
                        self.at +=
                            if document[self.at] == b'\\' { 2 } else { 1 };
                    }
                    self.at += 1;
                }
                b'-' | b'0'..=b'9' => {
                    let start = self.at;
                    let len = document[start..]
                        .iter()
                        .position(|b| {
                            !matches!(
                                b,
                                b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E'
                            )
                        })
                        .unwrap_or(document.len() - start);
                    self.at = start + len;
                    return Some(&document[start..self.at]);
                }
                _ => self.at += 1,
            }
        }
        None
    }
}

/// Read one document in a single pass. One `serde_json` reader covers the
/// whole tree, so its limit of 128 nesting levels holds and deep input is
/// an error, not a stack overflow.
fn read(document: &[u8]) -> Option<Node> {
    let mut numbers = Numbers { document, at: 0 };
    let mut reader = serde_json::Deserializer::from_slice(document);
    let node = NodeSeed(&mut numbers).deserialize(&mut reader).ok()?;
    reader.end().ok()?;
    Some(node)
}

struct NodeSeed<'n, 'a>(&'n mut Numbers<'a>);

impl<'de> DeserializeSeed<'de> for NodeSeed<'_, '_> {
    type Value = Node;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Node, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl NodeSeed<'_, '_> {
    /// Step past the number the reader just delivered, returning its text.
    fn number<E: de::Error>(&mut self) -> Result<String, E> {
        self.0
            .next()
            .and_then(|text| std::str::from_utf8(text).ok())
            .map(str::to_owned)
            .ok_or_else(|| E::custom("number text not found"))
    }
}

impl<'de> Visitor<'de> for NodeSeed<'_, '_> {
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

    fn visit_i64<E: de::Error>(mut self, value: i64) -> Result<Node, E> {
        self.number().map(|_| Node::Signed(value))
    }

    fn visit_u64<E: de::Error>(mut self, value: u64) -> Result<Node, E> {
        self.number().map(|_| Node::Unsigned(value))
    }

    fn visit_f64<E: de::Error>(mut self, _: f64) -> Result<Node, E> {
        self.number().map(Node::Real)
    }

    fn visit_str<E>(self, value: &str) -> Result<Node, E> {
        Ok(Node::str(value))
    }

    fn visit_string<E>(self, value: String) -> Result<Node, E> {
        Ok(Node::String(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(NodeSeed(&mut *self.0))? {
            items.push(item);
        }
        Ok(Node::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut members = Vec::new();
        while let Some(name) = map.next_key::<String>()? {
            let value = map.next_value_seed(NodeSeed(&mut *self.0))?;
            members.push((name, value));
        }
        Ok(Node::Object(members))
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

    // The editor in `config_json_like` ends a `//` comment at these
    // bytes, so `Node` must count the same elements.
    #[test]
    fn a_line_comment_ends_at_a_lone_cr() {
        assert_eq!(
            Node::parse(b"[1, // c\r2,\n3]"),
            Ok(Node::Array(vec![
                Node::Unsigned(1),
                Node::Unsigned(2),
                Node::Unsigned(3)
            ]))
        );
        // A deliberate difference from the C: yyjson ends a comment at CR
        // or LF only, so it read this file. Here the comment ends at
        // U+2028 too, as the byte editor reads it, and the strict parser
        // then refuses the file. It fails closed, with nothing written.
        assert!(Node::parse("[1, // c\u{2028}2,\n3]".as_bytes()).is_err());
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
    fn reals_keep_their_text_among_other_tokens() {
        let source = b"{\"1.5\":\"-2.50 \\\" 3e1\",\"t\":[true,-7,2.50 ,\n1e2],\"n\":null}";
        let node = Node::parse_strict(source).unwrap();
        assert_eq!(
            node.get("t"),
            Some(&Node::Array(vec![
                Node::Bool(true),
                Node::Signed(-7),
                Node::Real("2.50".to_owned()),
                Node::Real("1e2".to_owned()),
            ]))
        );
        assert_eq!(node.get("1.5").and_then(Node::as_str), Some("-2.50 \" 3e1"));
        for bad in [&b"1.0 2.0"[..], b"[1.0,]", b"1.", b"-", b"1e", b"01"] {
            assert!(Node::parse_strict(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn numbers_in_comments_and_keys_do_not_shift_the_reals() {
        let node = Node::parse(
            b"// 9.5\n{\"k\\\" 8.25\": /* 7.75, -1e3 */ 1.50, // 6.5\n \
              \"3.25\\\\\": [2.0, 4], }",
        )
        .unwrap();
        assert_eq!(
            node,
            Node::Object(vec![
                ("k\" 8.25".to_owned(), Node::Real("1.50".to_owned())),
                (
                    "3.25\\".to_owned(),
                    Node::Array(vec![
                        Node::Real("2.0".to_owned()),
                        Node::Unsigned(4)
                    ])
                ),
            ])
        );
    }

    // With `arbitrary_precision` a `Number` keeps its text and prints
    // "1.50". `Numbers` needs the feature off; see its comment.
    #[test]
    fn serde_json_arbitrary_precision_is_off() {
        let number: serde_json::Number = serde_json::from_str("1.50").unwrap();
        assert_eq!(
            number.to_string(),
            "1.5",
            "serde_json feature arbitrary_precision must stay off"
        );
    }

    /// `serde_json` refuses the 128th open container.
    const MAX: usize = 127;

    fn nested(open: &str, close: &str, depth: usize) -> Vec<u8> {
        [open.repeat(depth), "1.5".to_owned(), close.repeat(depth)]
            .concat()
            .into_bytes()
    }

    #[test]
    fn nesting_past_the_limit_is_an_error() {
        for (open, close) in [("[", "]"), ("{\"a\":", "}")] {
            assert!(Node::parse(&nested(open, close, MAX)).is_ok(), "{open}");
            assert!(Node::parse_strict(&nested(open, close, MAX)).is_some());
            assert!(Node::parse(&nested(open, close, MAX + 1)).is_err());
            assert!(Node::parse_strict(&nested(open, close, MAX + 1)).is_none());
        }
    }

    // A small stack proves the limit stops the descent: without it this
    // overflows long before 100,000 levels.
    #[test]
    fn very_deep_input_is_an_error_on_a_small_stack() {
        std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                for (open, close) in [("[", "]"), ("{\"a\":", "}")] {
                    let closed = nested(open, close, 100_000);
                    let open_only = open.repeat(100_000).into_bytes();
                    for input in [closed, open_only] {
                        assert!(Node::parse(&input).is_err());
                        assert!(Node::parse_strict(&input).is_none());
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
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
