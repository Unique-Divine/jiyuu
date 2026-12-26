//! Byte keys used by the edge indexes. IMPORTS distinguishes local aliases.
use std::io::Write;

pub(super) fn key(
    out: &mut [u8],
    source: i64,
    target: Option<i64>,
    kind: &[u8],
    props: &[u8],
) {
    let Some((nul, bytes)) = out.split_last_mut() else {
        return;
    };
    *nul = 0;
    let mut tail = bytes;
    let _ = write!(tail, "{source}:");
    if let Some(id) = target {
        let _ = write!(tail, "{id}:");
    }
    let _ = tail.write_all(kind);
    if target.is_some() && kind == b"IMPORTS" {
        let field = br#""local_name":""#;
        if let Some(offset) = props.windows(field.len()).position(|w| w == field)
        {
            let name = props[offset + field.len()..]
                .split(|&c| c == b'"')
                .next()
                .unwrap_or_default();
            if name.len() + 1 > tail.len() {
                let hash = name.iter().fold(14695981039346656037u64, |h, &c| {
                    (h ^ u64::from(c)).wrapping_mul(1099511628211)
                });
                let _ = write!(tail, ":\x01{hash:016x}");
            } else {
                let _ = tail.write_all(b":");
                let _ = tail.write_all(name);
            }
        }
    }
    if let Some(end) = tail.first_mut() {
        *end = 0;
    }
}

pub(super) fn hash(key: &[u8]) -> (u64, u64) {
    let mut a = 1469598103934665603u64;
    let mut b = 0x9E3779B97F4A7C15u64;
    for &byte in key {
        a = (a ^ u64::from(byte)).wrapping_mul(1099511628211);
        b = (b ^ u64::from(byte)).wrapping_mul(0xFF51AFD7ED558CCD);
        b ^= b >> 29;
    }
    (a, b ^ (a >> 17))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn alias_overflow_uses_the_full_name() {
        let mut buf = [0; 32];
        key(
            &mut buf,
            1,
            Some(2),
            b"IMPORTS",
            br#"{"local_name":"1234567890123456789"}"#,
        );
        assert_eq!(&buf, b"1:2:IMPORTS:1234567890123456789\0");
        key(
            &mut buf,
            1,
            Some(2),
            b"IMPORTS",
            br#"{"local_name":"12345678901234567890"}"#,
        );
        assert_eq!(&buf[..13], b"1:2:IMPORTS:\x01");
    }
}
