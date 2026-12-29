use super::*;

const SNAPSHOT: &str = "0123456789abcdef0123456789abcdef";

fn cursors() -> Cursors<'static> {
    let mut query = QueryHash::new();
    query.add(b"question");
    Cursors {
        snapshot: SNAPSHOT,
        query,
    }
}

fn decode(token: &str) -> Result<c_int, &'static CStr> {
    let token = std::ffi::CString::new(token).unwrap();
    cursors().decode('c', &token)
}

#[test]
fn an_encoded_cursor_gives_its_offset_back() {
    assert_eq!(decode(&cursors().encode('c', 41)), Ok(41));
    assert_eq!(decode(&cursors().encode('i', 41)), Err(UNRECOGNIZED));
}

#[test]
fn the_offset_is_read_as_strtol_reads_it() {
    let token = cursors().encode('c', 7);
    let start = token.strip_suffix('7').unwrap();
    for offset in ["7", "+7", " \t\n7", "007"] {
        assert_eq!(decode(&format!("{start}{offset}")), Ok(7), "{offset:?}");
    }
    for offset in ["", "0", "-7", "+-7", "7 ", "7.1", "2147483648", "é"] {
        assert_eq!(
            decode(&format!("{start}{offset}")),
            Err(UNRECOGNIZED),
            "{offset:?}"
        );
    }
}

#[test]
fn another_question_is_reported_before_another_state() {
    let token = cursors().encode('c', 7);
    let state = token.replace(SNAPSHOT, &"0".repeat(32));
    assert_eq!(decode(&state), Err(OTHER_SNAPSHOT));
    let hash = format!("{:016x}", cursors().query.0);
    let both = state.replace(&hash, &"0".repeat(16));
    assert_eq!(decode(&both), Err(OTHER_QUERY));
}
