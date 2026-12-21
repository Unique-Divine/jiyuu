//! Borrowed views of a parsed hook document.
//!
//! The tree keeps member order and duplicate keys, so a lookup returns the
//! first member with that name, and a string keeps its embedded NUL bytes.

use std::ffi::CStr;

use crate::hooks::node::Node;

pub(super) struct Doc(Node);

impl Doc {
    pub(super) fn read(bytes: &[u8]) -> Option<Self> {
        Node::parse_strict(bytes).map(Self)
    }

    pub(super) fn root(&self) -> Value<'_> {
        Value(Some(&self.0))
    }
}

/// A value that may be absent. Every accessor accepts an absent value and a
/// value of another type.
#[derive(Clone, Copy)]
pub(super) struct Value<'doc>(Option<&'doc Node>);

impl<'doc> Value<'doc> {
    pub(super) fn missing(self) -> bool {
        self.0.is_none()
    }

    pub(super) fn is_object(self) -> bool {
        matches!(self.0, Some(Node::Object(_)))
    }

    pub(super) fn get(self, key: &CStr) -> Self {
        let Some(Node::Object(members)) = self.0 else {
            return Self(None);
        };
        Self(members.iter().find_map(|(name, value)| {
            (name.as_bytes() == key.to_bytes()).then_some(value)
        }))
    }

    pub(super) fn at(self, index: usize) -> Self {
        Self(self.items().get(index))
    }

    pub(super) fn len(self) -> usize {
        self.items().len()
    }

    pub(super) fn is_array(self) -> bool {
        matches!(self.0, Some(Node::Array(_)))
    }

    pub(super) fn elements(self) -> impl Iterator<Item = Self> {
        self.items().iter().map(|item| Self(Some(item)))
    }

    fn items(self) -> &'doc [Node] {
        match self.0 {
            Some(Node::Array(items)) => items,
            _ => &[],
        }
    }

    pub(super) fn raw_string(self) -> Option<&'doc [u8]> {
        match self.0 {
            Some(Node::String(text)) => Some(text.as_bytes()),
            _ => None,
        }
    }

    pub(super) fn string(self) -> Option<&'doc [u8]> {
        self.raw_string().map(c_prefix)
    }

    pub(super) fn field(self, key: &CStr) -> Option<&'doc [u8]> {
        self.get(key).string()
    }

    pub(super) fn boolean(self) -> Option<bool> {
        match self.0 {
            Some(&Node::Bool(value)) => Some(value),
            _ => None,
        }
    }

    pub(super) fn integer(self) -> Option<i64> {
        match self.0 {
            Some(&Node::Signed(value)) => Some(value),
            // yyjson returns the same bits for an integer above i64::MAX.
            Some(&Node::Unsigned(value)) => Some(value as i64),
            _ => None,
        }
    }
}

pub(super) fn c_prefix(bytes: &[u8]) -> &[u8] {
    bytes.split(|&byte| byte == 0).next().unwrap_or_default()
}

pub(super) fn quote(bytes: &[u8]) -> Option<String> {
    // Match the default yyjson writer, including uppercase Unicode escapes.
    use std::fmt::Write;
    let text = std::str::from_utf8(bytes).ok()?;
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for ch in text.chars() {
        match ch {
            '"' => quoted.push_str(r#"\""#),
            '\\' => quoted.push_str(r"\\"),
            '\x08' => quoted.push_str(r"\b"),
            '\t' => quoted.push_str(r"\t"),
            '\n' => quoted.push_str(r"\n"),
            '\x0c' => quoted.push_str(r"\f"),
            '\r' => quoted.push_str(r"\r"),
            '\0'..='\x1f' => {
                let _ = write!(quoted, "\\u{:04X}", ch as u32);
            }
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    Some(quoted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups_match_the_yyjson_accessors() {
        let doc = Doc::read(
            br#"{"a":1,"a":2,"s":"x\u0000y","n":18446744073709551615,
                "list":[true,{"k":"v"},-3,1.5],"a\u0000b":7}"#,
        )
        .unwrap();
        let root = doc.root();
        assert!(root.is_object());
        // The first of two members with one name wins.
        assert_eq!(root.get(c"a").integer(), Some(1));
        assert_eq!(root.get(c"s").raw_string(), Some(&b"x\0y"[..]));
        assert_eq!(root.field(c"s"), Some(&b"x"[..]));
        assert_eq!(root.get(c"n").integer(), Some(-1));
        assert!(root.get(c"missing").missing());
        assert!(root.get(c"a").get(c"b").missing());

        let list = root.get(c"list");
        assert!(list.is_array());
        assert_eq!(list.len(), 4);
        assert_eq!(list.elements().count(), 4);
        assert_eq!(list.at(0).boolean(), Some(true));
        assert_eq!(list.at(1).field(c"k"), Some(&b"v"[..]));
        assert_eq!(list.at(2).integer(), Some(-3));
        assert_eq!(list.at(3).integer(), None);
        assert!(list.at(4).missing());
        assert_eq!(root.len(), 0);
        assert_eq!(root.at(0).boolean(), None);
    }

    #[test]
    fn only_strict_json_is_read() {
        for rejected in [
            &b""[..],
            b" ",
            b"{\"a\":1,}",
            b"{\"a\":1} x",
            b"// c\n{}",
            b"{\"a\":01}",
            b"{\"a\":1e999}",
            b"\"\\ud800\"",
            b"\"\xff\"",
            b"\xef\xbb\xbf{}",
        ] {
            assert!(Doc::read(rejected).is_none(), "{rejected:?}");
        }
        assert!(Doc::read(b" {\"a\":[]} \n").is_some());
    }
}
