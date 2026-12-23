use super::*;

type Add = fn(&[u8], &[u8], &mut BTreeSet<CString>) -> Option<()>;

fn paths(add: Add, output: &[u8], prefix: &str) -> Option<Vec<String>> {
    let mut files = BTreeSet::new();
    add(output, prefix.as_bytes(), &mut files)?;
    let text = |file: CString| file.into_string().unwrap();
    Some(files.into_iter().map(text).collect())
}

#[test]
fn paths_are_unique_sorted_and_inside_the_project() {
    let diff = b"sub/b\0sub/a\nb\0other\0sub/b\0sub/\0";
    assert_eq!(paths(add_diff, diff, "sub/").unwrap(), ["a\nb", "b"]);
    assert_eq!(paths(add_diff, b"", "").unwrap(), [""; 0]);
}

#[test]
fn a_record_without_its_end_is_malformed() {
    assert_eq!(paths(add_diff, b"a\0b", ""), None);
    for status in [
        "?? a",
        "??  ",
        "?a\0",
        "???a\0",
        "\0",
        "R  new\0",
        "R  new\0old",
        "R  new\0\0",
    ] {
        assert_eq!(paths(add_status, status.as_bytes(), ""), None, "{status:?}");
    }
}

#[test]
fn a_rename_has_a_second_record() {
    let status = b"R  new\0old\0 M same\0 C copy\0same\0";
    let files = paths(add_status, status, "").unwrap();
    assert_eq!(files, ["copy", "new", "same"]);
}

#[test]
fn revisions_need_three_complete_lines() {
    let id = "a".repeat(40);
    let parse = |output: String| parse_revisions(output.as_bytes());
    let revisions = parse(format!("{id}\r\n{id}\nsub/\n")).ok().unwrap();
    assert_eq!(revisions.prefix, b"sub/");
    for prefix in ["", "sub/", "sub\n"] {
        let output = format!("{id}\n{id}\n{prefix}");
        assert!(matches!(parse(output), Err(Unresolved::Prefix)));
    }
    let failed = parse(format!("{id}\nHEAD\n\n"));
    assert!(matches!(failed, Err(Unresolved::Child(Failure::Command))));
}

#[test]
fn a_default_base_is_one_complete_safe_line() {
    assert_eq!(first_line(b"origin/main\r\nx\n").unwrap(), *c"origin/main");
    let long = [&[b'x'; MAX_LINE - 2][..], b"\n"].concat();
    assert!(first_line(&long).is_some());
    let cut = [&[b'x'; MAX_LINE - 1][..], b"\n"].concat();
    for output in [&b""[..], b"\n", b"main", b"-x\n", b"a&b\n", b"m\0\n", &cut] {
        assert_eq!(first_line(output), None);
    }
}

#[test]
fn quotes_hold_an_ampersand_but_no_quote() {
    assert!(quotable(c"/srv/a & b") && !is_revision(c"a&b"));
    assert!(!quotable(c"it's") && !is_revision(c"--output=x"));
}

#[test]
fn a_command_is_whole_or_fails() {
    let fits = vec![b'a'; MAX_COMMAND - 1];
    assert_eq!(whole(fits.clone()).unwrap().into_bytes(), fits);
    assert_eq!(whole(vec![b'a'; MAX_COMMAND]), Err(Failure::Command));
}
