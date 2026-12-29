//! An ordered JSON value that reads and writes like yyjson with no flags, so
//! replies match the former C producers byte for byte: objects keep key
//! order and duplicates, reals print in yyjson's style, and control
//! characters escape with uppercase hex.

/// A JSON value. Strings hold bytes: writing one that is not UTF-8 fails,
/// as the yyjson writer did.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum J {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Real(f64),
    Str(Vec<u8>),
    Arr(Vec<J>),
    Obj(Obj),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Obj(pub(crate) Vec<(Vec<u8>, J)>);

impl Obj {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Append `key` even when present, as `yyjson_mut_obj_add_*` did.
    pub(crate) fn put(&mut self, key: &str, value: impl Into<J>) -> &mut Self {
        self.0.push((key.as_bytes().to_vec(), value.into()));
        self
    }

    /// `yyjson_mut_obj_add_strcpy`: a missing string adds nothing.
    pub(crate) fn put_str(
        &mut self,
        key: &str,
        value: Option<Vec<u8>>,
    ) -> &mut Self {
        if let Some(value) = value {
            self.put(key, J::Str(value));
        }
        self
    }

    /// The first value under `key`, as `yyjson_obj_get` finds it.
    pub(crate) fn get(&self, key: &str) -> Option<&J> {
        self.0
            .iter()
            .find(|(name, _)| name == key.as_bytes())
            .map(|(_, value)| value)
    }

    pub(crate) fn get_mut(&mut self, key: &str) -> Option<&mut J> {
        self.0
            .iter_mut()
            .find(|(name, _)| name == key.as_bytes())
            .map(|(_, value)| value)
    }
}

impl From<bool> for J {
    fn from(value: bool) -> Self {
        J::Bool(value)
    }
}

impl From<i64> for J {
    fn from(value: i64) -> Self {
        J::Int(value)
    }
}

impl From<i32> for J {
    fn from(value: i32) -> Self {
        J::Int(value.into())
    }
}

impl From<&str> for J {
    fn from(value: &str) -> Self {
        J::Str(value.as_bytes().to_vec())
    }
}

impl From<Vec<J>> for J {
    fn from(value: Vec<J>) -> Self {
        J::Arr(value)
    }
}

impl From<Obj> for J {
    fn from(value: Obj) -> Self {
        J::Obj(value)
    }
}

impl J {
    pub(crate) fn obj(&self) -> Option<&Obj> {
        match self {
            J::Obj(obj) => Some(obj),
            _ => None,
        }
    }

    pub(crate) fn obj_mut(&mut self) -> Option<&mut Obj> {
        match self {
            J::Obj(obj) => Some(obj),
            _ => None,
        }
    }

    /// `yyjson_obj_get` on any value: only objects have members.
    pub(crate) fn get(&self, key: &str) -> Option<&J> {
        self.obj()?.get(key)
    }

    /// `yyjson_arr_size`: 0 for anything but an array.
    pub(crate) fn len(&self) -> usize {
        match self {
            J::Arr(items) => items.len(),
            _ => 0,
        }
    }

    /// `yyjson_get_int`: integers only, anything else is 0.
    pub(crate) fn int(value: Option<&J>) -> i64 {
        match value {
            Some(J::Int(value)) => *value,
            Some(J::Uint(value)) => *value as i64,
            _ => 0,
        }
    }

    /// `yyjson_get_num`: any number as a double, anything else is 0.
    pub(crate) fn num(value: Option<&J>) -> f64 {
        match value {
            Some(J::Int(value)) => *value as f64,
            Some(J::Uint(value)) => *value as f64,
            Some(J::Real(value)) => *value,
            _ => 0.0,
        }
    }

    /// `yyjson_get_str`, cut at a NUL as C read it.
    pub(crate) fn str(value: Option<&J>) -> Option<&[u8]> {
        match value {
            Some(J::Str(bytes)) => bytes.split(|&byte| byte == 0).next(),
            _ => None,
        }
    }

    /// Compact JSON, or `None` where `yyjson_mut_write` failed: a string
    /// that is not UTF-8, or a real that is not finite.
    pub(crate) fn write(&self) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        write(self, &mut out)?;
        Some(out)
    }

    /// Read one JSON document, rejecting what `yyjson_read` with no flags
    /// rejected.
    pub(crate) fn parse(text: &[u8]) -> Option<J> {
        let mut parser = Parser { text, at: 0 };
        let value = parser.value(0)?;
        parser.space();
        (parser.at == text.len()).then_some(value)
    }

    /// As [`J::parse`], but `None` for an array or an object.
    pub(crate) fn parse_scalar(text: &str) -> Option<J> {
        (!text.starts_with(['[', '{']))
            .then(|| J::parse(text.as_bytes()))
            .flatten()
    }
}

fn write(value: &J, out: &mut Vec<u8>) -> Option<()> {
    match value {
        J::Null => out.extend_from_slice(b"null"),
        J::Bool(true) => out.extend_from_slice(b"true"),
        J::Bool(false) => out.extend_from_slice(b"false"),
        J::Int(value) => out.extend_from_slice(value.to_string().as_bytes()),
        J::Uint(value) => out.extend_from_slice(value.to_string().as_bytes()),
        J::Real(value) => out.extend_from_slice(real(*value)?.as_bytes()),
        J::Str(bytes) => string(bytes, out)?,
        J::Arr(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write(item, out)?;
            }
            out.push(b']');
        }
        J::Obj(Obj(members)) => {
            out.push(b'{');
            for (index, (key, item)) in members.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                string(key, out)?;
                out.push(b':');
                write(item, out)?;
            }
            out.push(b'}');
        }
    }
    Some(())
}

pub(crate) fn string(bytes: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let text = std::str::from_utf8(bytes).ok()?;
    out.push(b'"');
    for byte in text.bytes() {
        match byte {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\x08' => out.extend_from_slice(b"\\b"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\x0c' => out.extend_from_slice(b"\\f"),
            b'\r' => out.extend_from_slice(b"\\r"),
            0..0x20 => {
                out.extend_from_slice(format!("\\u{byte:04X}").as_bytes())
            }
            _ => out.push(byte),
        }
    }
    out.push(b'"');
    Some(())
}

/// A double as yyjson writes it: shortest digits, `.0` on whole numbers,
/// plain notation while the point sits within (-6, 21] digits.
pub(crate) fn real(value: f64) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let magnitude = value.abs();
    if magnitude == 0.0 {
        return Some(format!("{sign}0.0"));
    }
    if (1.0..9_007_199_254_740_992.0).contains(&magnitude)
        && magnitude.fract() == 0.0
    {
        return Some(format!("{sign}{}.0", magnitude as u64));
    }
    // `{:e}` gives the shortest round-trip digits as `d.ddde±x`.
    let scientific = format!("{magnitude:e}");
    let (mantissa, exponent) = scientific.split_once('e')?;
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let exponent: i32 = exponent.parse().ok()?;
    let point = exponent + 1;
    let body = if -6 < point && point <= 21 {
        if point > 0 {
            let point = point as usize;
            if digits.len() > point {
                format!("{}.{}", &digits[..point], &digits[point..])
            } else {
                format!("{digits}{}.0", "0".repeat(point - digits.len()))
            }
        } else {
            format!("0.{}{digits}", "0".repeat((-point) as usize))
        }
    } else if digits.len() == 1 {
        format!("{digits}e{exponent}")
    } else {
        format!("{}.{}e{exponent}", &digits[..1], &digits[1..])
    };
    Some(format!("{sign}{body}"))
}

/// Deep enough for any stored properties; deeper input fails to parse
/// instead of overflowing the stack.
const MAX_DEPTH: usize = 512;

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.text.get(self.at) {
            self.at += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn eat(&mut self, literal: &[u8]) -> Option<()> {
        self.text[self.at..].starts_with(literal).then(|| {
            self.at += literal.len();
        })
    }

    fn value(&mut self, depth: usize) -> Option<J> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.space();
        match self.peek()? {
            b'n' => self.eat(b"null").map(|()| J::Null),
            b't' => self.eat(b"true").map(|()| J::Bool(true)),
            b'f' => self.eat(b"false").map(|()| J::Bool(false)),
            b'"' => self.string().map(J::Str),
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                self.space();
                if self.peek()? == b']' {
                    self.at += 1;
                    return Some(J::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.space();
                    match self.peek()? {
                        b',' => self.at += 1,
                        b']' => {
                            self.at += 1;
                            return Some(J::Arr(items));
                        }
                        _ => return None,
                    }
                }
            }
            b'{' => {
                self.at += 1;
                let mut members = Vec::new();
                self.space();
                if self.peek()? == b'}' {
                    self.at += 1;
                    return Some(J::Obj(Obj(members)));
                }
                loop {
                    self.space();
                    if self.peek()? != b'"' {
                        return None;
                    }
                    let key = self.string()?;
                    self.space();
                    self.eat(b":")?;
                    members.push((key, self.value(depth + 1)?));
                    self.space();
                    match self.peek()? {
                        b',' => self.at += 1,
                        b'}' => {
                            self.at += 1;
                            return Some(J::Obj(Obj(members)));
                        }
                        _ => return None,
                    }
                }
            }
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.at;
        while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
            self.at += 1;
        }
        self.at - start
    }

    fn number(&mut self) -> Option<J> {
        let start = self.at;
        let negative = self.peek() == Some(b'-');
        self.at += usize::from(negative);
        let first = self.peek()?;
        if self.digits() == 0
            || (first == b'0' && self.at - start > 1 + usize::from(negative))
        {
            return None;
        }
        let mut real = false;
        if self.peek() == Some(b'.') {
            self.at += 1;
            real = true;
            if self.digits() == 0 {
                return None;
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.at += 1;
            real = true;
            if let Some(b'+' | b'-') = self.peek() {
                self.at += 1;
            }
            if self.digits() == 0 {
                return None;
            }
        }
        let text = std::str::from_utf8(&self.text[start..self.at]).ok()?;
        if !real {
            if negative {
                if let Ok(value) = text.parse::<i64>() {
                    return Some(J::Int(value));
                }
            } else if let Ok(value) = text.parse::<u64>() {
                return Some(J::Uint(value));
            }
        }
        let value: f64 = text.parse().ok()?;
        value.is_finite().then_some(J::Real(value))
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits = self.text.get(self.at..self.at + 4)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let value =
            u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
        self.at += 4;
        Some(value)
    }

    fn string(&mut self) -> Option<Vec<u8>> {
        self.at += 1;
        let mut out = Vec::new();
        loop {
            let byte = self.peek()?;
            self.at += 1;
            match byte {
                b'"' => break,
                0..0x20 => return None,
                b'\\' => {
                    let escape = self.peek()?;
                    self.at += 1;
                    let ch = match escape {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\x08',
                        b'f' => '\x0c',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let high = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&high) {
                                self.eat(b"\\u")?;
                                let low = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&low) {
                                    return None;
                                }
                                0x10000
                                    + ((high - 0xD800) << 10)
                                    + (low - 0xDC00)
                            } else {
                                high
                            };
                            char::from_u32(code)?
                        }
                        _ => return None,
                    };
                    let mut buf = [0; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                _ => out.push(byte),
            }
        }
        std::str::from_utf8(&out).ok()?;
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reals_print_like_yyjson() {
        for (value, text) in [
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1.0, "1.0"),
            (0.5, "0.5"),
            (0.85, "0.85"),
            (-2.25, "-2.25"),
            (0.001, "0.001"),
            (0.000001, "0.000001"),
            (1e-7, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (1e16, "10000000000000000.0"),
            (1e20, "100000000000000000000.0"),
            (1e21, "1e21"),
            (1.25e22, "1.25e22"),
            (123.456, "123.456"),
            (0.30000000000000004, "0.30000000000000004"),
        ] {
            assert_eq!(real(value).as_deref(), Some(text), "{value}");
        }
        assert_eq!(real(f64::NAN), None);
    }

    #[test]
    fn values_round_trip_in_order_with_duplicates() {
        let text = br#"{"b":1,"a":[true,null,-3,1.50,1e2,"x\u001fy\/"],"b":{}}"#;
        let value = J::parse(text).unwrap();
        assert_eq!(
            value.write().unwrap(),
            br#"{"b":1,"a":[true,null,-3,1.5,100.0,"x\u001Fy/"],"b":{}}"#
        );
        assert_eq!(J::int(value.get("b")), 1);
        for bad in [
            &b"{"[..],
            b"[1,]",
            b"01",
            b"1.",
            b"\"\x01\"",
            b"NaN",
            b"1e400",
            b"{} x",
            b"\"\\ud800\"",
        ] {
            assert_eq!(J::parse(bad), None, "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn writing_rejects_invalid_utf8() {
        assert_eq!(J::Str(b"\xff".to_vec()).write(), None);
        assert_eq!(
            J::Str("é\u{2028}".into()).write().unwrap(),
            "\"é\u{2028}\"".as_bytes()
        );
    }
}
