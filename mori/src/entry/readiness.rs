//! The browser readiness probe must match the proof from authenticated IPC.

const HEX_LEN: usize = 64;

pub(super) fn hex_encode(bytes: &[u8; 32]) -> [u8; HEX_LEN + 1] {
    let mut encoded = [0; HEX_LEN + 1];
    let hex = b"0123456789abcdef";
    for (index, byte) in bytes.iter().enumerate() {
        encoded[2 * index] = hex[usize::from(byte >> 4)];
        encoded[2 * index + 1] = hex[usize::from(byte & 0x0f)];
    }
    encoded
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|part| part == needle)
}

pub(super) fn response_matches(response: &[u8], proof: &[u8; HEX_LEN]) -> bool {
    // The reference's C string searches terminate at the first embedded NUL.
    let response = response.split(|&byte| byte == 0).next().unwrap_or_default();
    let Some(index) = response.windows(4).position(|part| part == b"\r\n\r\n")
    else {
        return false;
    };
    let body = &response[index + 4..];
    response.starts_with(b"HTTP/1.1 200 ")
        && contains(response, b"\r\nContent-Type: text/plain; charset=utf-8\r\n")
        && contains(response, b"\r\nCache-Control: no-store\r\n")
        && body.len() == HEX_LEN
        && body
            .iter()
            .zip(proof)
            .fold(0u8, |difference, (left, right)| difference | (left ^ right))
            == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_requires_exact_status_headers_and_body() {
        let proof =
            *b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let mut response = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\n\r\n".to_vec();
        response.extend_from_slice(&proof);
        assert!(response_matches(&response, &proof));
        assert!(!response_matches(&response, &[b'0'; 64]));
        response.push(b'\n');
        assert!(!response_matches(&response, &proof));
        assert!(!response_matches(b"HTTP/1.1 404 Error\r\n\r\n", &proof));
    }

    #[test]
    fn digest_hex_has_a_nul_terminator() {
        let hex = hex_encode(&[0xab; 32]);
        assert_eq!(
            &hex[..64],
            b"abababababababababababababababababababababababababababababababab"
        );
        assert_eq!(hex[64], 0);
    }
}
