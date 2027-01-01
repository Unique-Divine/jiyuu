use super::*;

fn scan_text(pattern: &CStr, use_regex: bool, text: &[u8]) -> String {
    let mut output = Vec::new();
    let mut records = Records {
        output: &mut output,
        written: 0,
        limit: 0,
    };
    scan_file(
        &mut Interrupt::new(std::ptr::null_mut(), u64::MAX),
        &mut records,
        &Patterns::new(pattern, use_regex).unwrap(),
        b"f",
        &mut text.to_vec(),
    )
    .unwrap();
    String::from_utf8(output)
        .unwrap()
        .replace(FIELD_SEPARATOR as char, "|")
}

#[test]
fn reports_each_matching_line_once_with_its_number() {
    let text = b"foo foo\n\nbar\nx foo";
    assert_eq!(scan_text(c"foo", false, text), "f|1|foo foo\nf|4|x foo\n");
    // Each line of the pattern is a pattern, and an empty one matches all.
    assert_eq!(scan_text(c"bar\nx", false, text), "f|3|bar\nf|4|x foo\n");
    assert_eq!(scan_text(c"zzz\n", false, b"a\nb\n"), "f|1|a\nf|2|b\n");
    assert_eq!(scan_text(c"^x|r$", true, text), "f|3|bar\nf|4|x foo\n");
    // `.` and `$` do not cross a line.
    assert_eq!(scan_text(c"foo.*bar", true, text), "");
    assert_eq!(scan_text(c"foo", false, b""), "");
}

#[test]
fn finds_and_reports_text_that_is_not_utf8_as_the_index_has_it() {
    let text = b"one\nGr\xf6\xdfe \x93x\x94\nlast";
    for (pattern, regex) in [(c"Größe", false), (c"^Gr.*“x”$", true)] {
        assert_eq!(scan_text(pattern, regex, text), "f|2|Größe “x”\n");
    }
    assert_eq!(scan_text(c"last", false, text), "f|3|last\n");
}

#[test]
fn stops_at_the_first_nul_after_the_probe() {
    assert_eq!(scan_text(c"foo", false, b"foo\n\0"), "");
    let mut text = b"foo\n".repeat(BINARY_PROBE / 4);
    text.extend_from_slice(b"foo\nfoo \0 foo\nfoo\n");
    let records = scan_text(c"foo", false, &text);
    assert_eq!(records.lines().count(), BINARY_PROBE / 4 + 1);
}

#[test]
fn checks_the_deadline_within_one_large_file() {
    let mut output = Vec::new();
    let mut records = Records {
        output: &mut output,
        written: 0,
        limit: 0,
    };
    let scanned = scan_file(
        &mut Interrupt::new(std::ptr::null_mut(), 0),
        &mut records,
        &Patterns::new(c"foo", false).unwrap(),
        b"f",
        &mut b"foo\n".repeat(CHECK_EVERY + 1),
    );
    assert_eq!(scanned, Err(Cause::Deadline));
}

#[test]
fn stops_once_the_output_passes_its_limit() {
    let mut output = Vec::new();
    let mut records = Records {
        output: &mut output,
        written: 0,
        limit: 8,
    };
    assert_eq!(records.write(b"f", 1, b"foo"), Ok(()));
    assert_eq!(records.write(b"f", 2, b""), Err(Cause::OutputLimit));
}
