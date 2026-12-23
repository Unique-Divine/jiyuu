use super::*;

fn preview(
    content: &[u8],
    offset: Option<usize>,
    matched: Option<(usize, usize)>,
) -> RawMatch {
    RawMatch::new(c"a".to_owned(), 1, content, offset, matched)
}

#[test]
fn a_preview_centres_the_match_and_keeps_characters_whole() {
    let line = "é".repeat(2000);
    let row = preview(line.as_bytes(), None, Some((2000, 2002)));
    assert!(row.content.to_str().is_ok());
    assert!(row.start <= 2000 && row.end() >= 2002);
    assert!(row.truncated());

    // Pages that follow each other return the whole line.
    let (mut offset, mut joined) = (0, Vec::new());
    while offset < line.len() {
        let row = preview(line.as_bytes(), Some(offset), None);
        assert_eq!(row.start, offset);
        joined.extend_from_slice(row.content.as_bytes());
        offset = row.end();
    }
    assert_eq!(joined, line.as_bytes());

    // A longer match is shown from its start.
    let row = preview(line.as_bytes(), None, Some((100, 3000)));
    assert_eq!(row.start, 100);
    let row = preview(b"short", Some(99), None);
    assert_eq!((row.start, row.end(), row.truncated()), (5, 5, true));
}

#[test]
fn malformed_bytes_are_not_joined_into_characters() {
    assert_eq!(split_character("aé".as_bytes(), 2), Some((1, 3)));
    assert_eq!(split_character("😀".as_bytes(), 3), Some((0, 4)));
    assert_eq!(split_character(b"\x80\x80\x80\x80", 3), None);
    assert_eq!(split_character(b"\xe2\x82", 1), None);
    assert_eq!(split_character(b"\xc3\xa9\xa9", 2), None);
    assert_eq!(split_character(b"abc", 3), None);
}

#[cfg(not(windows))]
#[test]
fn records_split_at_the_first_two_separators() {
    assert_eq!(
        split_record(b"a/b.c:12:x: y\r\n"),
        Some((&b"a/b.c"[..], &b"12"[..], &b"x: y"[..]))
    );
    assert_eq!(split_record(b"a:1:\n").unwrap().2, b"");
    assert_eq!(split_record(b"a:1:x\0y\n").unwrap().2, b"x");
    assert!(split_record(b"a:1\0:x\n").is_none());
    assert!(split_record(b"\n").is_none());
}
