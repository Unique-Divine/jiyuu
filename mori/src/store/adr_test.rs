use super::*;
use crate::store_fixture::*;
const P: Text = c"test".as_ptr();
fn project() -> TestStore {
    let s = TestStore::memory();
    // SAFETY: Both input names are static.
    assert_eq!(
        unsafe { cbm_store_upsert_project(s.0, P, c"/tmp/test".as_ptr()) },
        0
    );
    s
}
fn save(s: &TestStore, content: &CStr) {
    // SAFETY: The content remains live until the store copies it.
    assert_eq!(unsafe { cbm_store_adr_store(s.0, P, content.as_ptr()) }, 0);
}
fn get(s: &TestStore) -> OwnedAdr {
    let mut row = OwnedAdr(Adr::default());
    // SAFETY: The wrapper owns the initialized output.
    assert_eq!(unsafe { cbm_store_adr_get(s.0, P, &mut row.0) }, 0);
    row
}
fn field(row: &OwnedAdr, i: usize) -> &CStr {
    let p = row.0.fields[i];
    assert!(!p.is_null());
    // SAFETY: The row owns the returned string.
    unsafe { CStr::from_ptr(p) }
}
#[test]
fn adr_store_and_retrieve() {
    let s = project();
    let doc =
        c"## PURPOSE\nTest project for unit tests.\n\n## STACK\n- Go: speed";
    save(&s, doc);
    let row = get(&s);
    assert_eq!(field(&row, 1), doc);
    assert_eq!(field(&row, 0), c"test");
    for i in [2, 3] {
        assert!(!field(&row, i).is_empty());
    }
}
#[test]
fn adr_restore_from_graph_if_absent_memory_is_noop() {
    let s = project();
    save(&s, c"v1");
    // SAFETY: Restore borrows a live memory store.
    assert_eq!(
        unsafe { cbm_store_adr_restore_from_graph_if_absent(s.0) },
        0
    );
    assert_eq!(field(&get(&s), 1), c"v1");
}
#[test]
fn adr_upsert() {
    let s = project();
    save(&s, c"v1");
    save(&s, c"v2");
    assert_eq!(field(&get(&s), 1), c"v2");
}
#[test]
fn adr_delete() {
    let s = project();
    save(&s, c"## PURPOSE\nTest");
    let mut row = OwnedAdr(Adr::default());
    // SAFETY: The store and output remain live for both operations.
    unsafe {
        assert_eq!(cbm_store_adr_delete(s.0, P), 0);
        assert_ne!(cbm_store_adr_get(s.0, P, &mut row.0), 0);
    }
}
#[test]
fn adr_delete_not_found() {
    let s = TestStore::memory();
    // SAFETY: The missing project is a static key.
    assert_ne!(
        unsafe { cbm_store_adr_delete(s.0, c"nonexistent".as_ptr()) },
        0
    );
}
fn parse(doc: &CStr, want: &[(&CStr, &CStr)]) {
    // SAFETY: The result owns count pairs of strings through the matching free.
    unsafe {
        let mut result = cbm_adr_parse_sections(doc.as_ptr());
        assert_eq!(result.count as usize, want.len());
        for (i, pair) in want.iter().enumerate() {
            assert!(!result.keys[i].is_null());
            assert!(!result.values[i].is_null());
            assert_eq!(
                (
                    CStr::from_ptr(result.keys[i]),
                    CStr::from_ptr(result.values[i])
                ),
                *pair
            );
        }
        cbm_adr_sections_free(&mut result);
    }
}
#[test]
fn adr_parse_sections_basic() {
    parse(
        c"## PURPOSE\nFoo\n\n## STACK\nBar",
        &[(c"PURPOSE", c"Foo"), (c"STACK", c"Bar")],
    );
}
#[test]
fn adr_parse_sections_all_six() {
    parse(c"## PURPOSE\nA\n\n## STACK\nB\n\n## ARCHITECTURE\nC\n\n## PATTERNS\nD\n\n## TRADEOFFS\nE\n\n## PHILOSOPHY\nF",&[(c"PURPOSE",c"A"),(c"STACK",c"B"),(c"ARCHITECTURE",c"C"),(c"PATTERNS",c"D"),(c"TRADEOFFS",c"E"),(c"PHILOSOPHY",c"F")]);
}
#[test]
fn adr_parse_sections_non_canonical() {
    parse(
        c"## PURPOSE\nFoo\n## CUSTOM\nStill in PURPOSE\n\n## STACK\nBar",
        &[
            (c"PURPOSE", c"Foo\n## CUSTOM\nStill in PURPOSE"),
            (c"STACK", c"Bar"),
        ],
    );
}
#[test]
fn adr_parse_sections_empty() {
    parse(c"", &[]);
}
#[test]
fn adr_parse_sections_preamble() {
    parse(c"preamble\n## PURPOSE\nFoo", &[(c"PURPOSE", c"Foo")]);
}
#[test]
fn adr_parse_sections_multiline() {
    parse(
        c"## PURPOSE\nLine 1\nLine 2\nLine 3\n\n## STACK\n- Go\n- SQLite",
        &[
            (c"PURPOSE", c"Line 1\nLine 2\nLine 3"),
            (c"STACK", c"- Go\n- SQLite"),
        ],
    );
}
fn update(s: &TestStore, key: &CStr, value: &CStr) -> Option<OwnedAdr> {
    let mut row = OwnedAdr(Adr::default());
    // SAFETY: Both inputs span one live string and the wrapper owns the output.
    let rc = unsafe {
        cbm_store_adr_update_sections(
            s.0,
            P,
            &key.as_ptr(),
            &value.as_ptr(),
            1,
            &mut row.0,
        )
    };
    (rc == 0).then_some(row)
}
#[test]
fn adr_update_sections() {
    let s = project();
    save(&s, c"## PURPOSE\nOriginal purpose\n\n## STACK\n- Go");
    let row = update(&s, c"PATTERNS", c"- Pipeline pattern").unwrap();
    parse(
        field(&row, 1),
        &[
            (c"PURPOSE", c"Original purpose"),
            (c"STACK", c"- Go"),
            (c"PATTERNS", c"- Pipeline pattern"),
        ],
    );
}
#[test]
fn adr_update_overflow() {
    let s = project();
    save(&s, c"## PURPOSE\nShort");
    assert!(
        update(&s, c"STACK", &CString::new("x".repeat(8001)).unwrap()).is_none()
    );
}
#[test]
fn adr_update_no_existing() {
    assert!(update(&project(), c"PURPOSE", c"New purpose").is_none());
}
fn valid(keys: &[&CStr]) -> bool {
    let names = keys.iter().map(|n| n.as_ptr()).collect::<Vec<_>>();
    let mut err = [0; 256];
    // SAFETY: The array spans all keys, or is null for no keys.
    unsafe {
        cbm_adr_validate_section_keys(
            if names.is_empty() {
                ptr::null()
            } else {
                names.as_ptr()
            },
            names.len() as i32,
            err.as_mut_ptr(),
            256,
        ) == 0
    }
}
#[test]
fn adr_validate_keys_valid() {
    assert!(valid(&[c"PURPOSE", c"STACK"]));
}
#[test]
fn adr_validate_keys_accepts_arbitrary_names() {
    assert!(valid(&[
        c"PURPOSE",
        c"STACKS",
        c"CUSTOM",
        c"Decisions (2026)"
    ]));
}
#[test]
fn adr_validate_keys_rejects_unroundtrippable() {
    let big = CString::new("X".repeat(127)).unwrap();
    for key in [c"", c"# PURPOSE", c"PUR\nPOSE", c" PURPOSE ", &big] {
        assert!(!valid(&[key]));
    }
}
#[test]
fn adr_validate_keys_empty() {
    assert!(valid(&[]));
}
fn edit(doc: &CStr, key: &CStr, body: &CStr) -> Option<CString> {
    // SAFETY: Inputs remain live. Copy and free the returned allocation once.
    unsafe {
        let p =
            cbm_adr_splice_section(doc.as_ptr(), key.as_ptr(), body.as_ptr());
        if p.is_null() {
            return None;
        }
        let copy = CStr::from_ptr(p).to_owned();
        libc::free(p.cast());
        Some(copy)
    }
}
#[test]
fn adr_splice_preserves_untouched_bytes() {
    assert_eq!(
        edit(c"Some preamble.\n\n## PURPOSE\nFoo", c"PURPOSE", c"New foo")
            .unwrap()
            .as_c_str(),
        c"Some preamble.\n\n## PURPOSE\nNew foo"
    );
    assert_eq!(
        edit(c"## Purpose\nFoo\n\n## STACK\nBar", c"STACK", c"New bar")
            .unwrap()
            .as_c_str(),
        c"## Purpose\nFoo\n\n## STACK\nNew bar"
    );
    assert_eq!(
        edit(
            c"## PURPOSE\nFoo\n## CUSTOM\nStill here\n\n## STACK\nBar",
            c"STACK",
            c"New bar"
        )
        .unwrap()
        .as_c_str(),
        c"## PURPOSE\nFoo\n## CUSTOM\nStill here\n\n## STACK\nNew bar"
    );
    assert_eq!(
        edit(
            c"## PURPOSE\nFoo\n\n```md\n## Example\n```\n\n## STACK\nBar",
            c"STACK",
            c"New bar"
        )
        .unwrap()
        .as_c_str(),
        c"## PURPOSE\nFoo\n\n```md\n## Example\n```\n\n## STACK\nNew bar"
    );
    assert_eq!(
        edit(c"## STACK\nBar\n\n## PURPOSE\nFoo", c"PURPOSE", c"New foo")
            .unwrap()
            .as_c_str(),
        c"## STACK\nBar\n\n## PURPOSE\nNew foo"
    );
    assert_eq!(
        edit(c"## A\nx\n\n\n## B\ny", c"A", c"z")
            .unwrap()
            .as_c_str(),
        c"## A\nz\n\n\n## B\ny"
    );
    assert_eq!(
        edit(c"## A\nx\n", c"A", c"z").unwrap().as_c_str(),
        c"## A\nz\n"
    );
}
#[test]
fn adr_splice_preserves_line_endings() {
    assert_eq!(
        edit(
            c"## PURPOSE\r\nFoo\r\n\r\n## STACK\r\nBar",
            c"STACK",
            c"New bar"
        )
        .unwrap()
        .as_c_str(),
        c"## PURPOSE\r\nFoo\r\n\r\n## STACK\r\nNew bar"
    );
    assert_eq!(
        edit(c"## A\r\nx\r\n\r\n## B\r\ny", c"A", c"z")
            .unwrap()
            .as_c_str(),
        c"## A\r\nz\r\n\r\n## B\r\ny"
    );
    assert_eq!(
        edit(c"## A\r\nx\r\n", c"A", c"z").unwrap().as_c_str(),
        c"## A\r\nz\r\n"
    );
    assert_eq!(
        edit(c"## PURPOSE\r\nFoo", c"DECISIONS", c"- New.")
            .unwrap()
            .as_c_str(),
        c"## PURPOSE\r\nFoo\r\n\r\n## DECISIONS\r\n- New."
    );
    assert_eq!(
        edit(c"## PURPOSE\r\nFoo\r\n", c"DECISIONS", c"- New.")
            .unwrap()
            .as_c_str(),
        c"## PURPOSE\r\nFoo\r\n\r\n## DECISIONS\r\n- New."
    );
    assert_eq!(
        edit(c"## PURPOSE\r\nFoo\r\n\r\n", c"DECISIONS", c"- New.")
            .unwrap()
            .as_c_str(),
        c"## PURPOSE\r\nFoo\r\n\r\n## DECISIONS\r\n- New."
    );
    assert_eq!(
        edit(c"## PURPOSE\nFoo\n", c"DECISIONS", c"- New.")
            .unwrap()
            .as_c_str(),
        c"## PURPOSE\nFoo\n\n## DECISIONS\n- New."
    );
}
#[test]
fn adr_splice_mixed_line_endings() {
    assert_eq!(
        edit(c"## PURPOSE\r\nFoo\nBar\r\n", c"DECISIONS", c"- New.")
            .unwrap()
            .as_c_str(),
        c"## PURPOSE\r\nFoo\nBar\r\n\r\n## DECISIONS\r\n- New."
    );
    assert_eq!(
        edit(c"## PURPOSE\nFoo\r\nBar\n", c"DECISIONS", c"- New.")
            .unwrap()
            .as_c_str(),
        c"## PURPOSE\nFoo\r\nBar\n\n## DECISIONS\n- New."
    );
    assert_eq!(
        edit(c"## PURPOSE\r\nFoo\n", c"DECISIONS", c"- New.")
            .unwrap()
            .as_c_str(),
        c"## PURPOSE\r\nFoo\n\n## DECISIONS\n- New."
    );
    assert_eq!(
        edit(c"## PURPOSE\r\nFoo\n\n## STACK\nBar\r\n", c"STACK", c"New")
            .unwrap()
            .as_c_str(),
        c"## PURPOSE\r\nFoo\n\n## STACK\nNew\r\n"
    );
}
#[test]
fn adr_splice_appends_arbitrary_heading() {
    assert_eq!(
        edit(c"## PURPOSE\nFoo", c"DECISIONS", c"- Chose SQLite.")
            .unwrap()
            .as_c_str(),
        c"## PURPOSE\nFoo\n\n## DECISIONS\n- Chose SQLite."
    );
    assert_eq!(
        edit(c"## PURPOSE\nFoo\n\n", c"DECISIONS", c"- Chose SQLite.")
            .unwrap()
            .as_c_str(),
        c"## PURPOSE\nFoo\n\n## DECISIONS\n- Chose SQLite."
    );
    assert_eq!(
        edit(c"", c"PURPOSE", c"Only entry.").unwrap().as_c_str(),
        c"## PURPOSE\nOnly entry."
    );
}
#[test]
fn adr_splice_matches_case_exactly() {
    assert_eq!(
        edit(
            c"## Purpose\nLower\n\n## PURPOSE\nUpper",
            c"PURPOSE",
            c"New"
        )
        .unwrap()
        .as_c_str(),
        c"## Purpose\nLower\n\n## PURPOSE\nNew"
    );
    assert_eq!(
        edit(
            c"## Purpose\nLower\n\n## PURPOSE\nUpper",
            c"Purpose",
            c"New"
        )
        .unwrap()
        .as_c_str(),
        c"## Purpose\nNew\n\n## PURPOSE\nUpper"
    );
}
fn scan(doc: &CStr) -> (i32, String) {
    unsafe extern "C" fn collect(ctx: *mut c_void, h: *const NativeHeading) {
        // SAFETY: The scanner supplies a borrowed name of len bytes and the caller owns the buffer.
        unsafe {
            let name = std::slice::from_raw_parts(
                (*h).name.cast::<u8>(),
                (*h).len as usize,
            );
            let output = &mut *ctx.cast::<String>();
            output.push('[');
            output.push_str(&String::from_utf8_lossy(name));
            output.push(']');
        }
    }
    let mut names = String::new();
    // SAFETY: The synchronous scanner borrows names through its callback.
    let rc = unsafe {
        cbm_adr_scan_headings(
            doc.as_ptr(),
            Some(collect),
            ptr::from_mut(&mut names).cast(),
        )
    };
    (rc, names)
}
fn structure(doc: &CStr) -> (i32, String) {
    let mut err = [0; 256];
    // SAFETY: The error buffer is zeroed and spans 256 bytes.
    unsafe {
        let rc = cbm_adr_check_structure(doc.as_ptr(), err.as_mut_ptr(), 256);
        (
            rc,
            CStr::from_ptr(err.as_ptr()).to_string_lossy().into_owned(),
        )
    }
}
#[test]
fn adr_splice_matches_headings_across_line_endings() {
    for doc in [c"## PURPOSE\r\nFoo\r\n\r\n## STACK\r\nBar",c"## PURPOSE\r\nFoo\r\n\r\n```md\r\n## Example\r\n```\r\n\r\n## STACK\r\nBar"]{assert_eq!(scan(doc),(0,"[PURPOSE][STACK]".to_owned()));}
    assert_ne!(structure(c"## PURPOSE\r\nFoo\r\n\r\n```\r\nopen\r\n").0, 0);
}
#[test]
fn adr_splice_is_idempotent() {
    let change =
        |doc: &CStr| edit(doc, c"DECISIONS", c"- Chose SQLite.\n").unwrap();
    let once = change(c"## PURPOSE\nFoo\n\n## STACK\nBar");
    let twice = change(&once);
    assert_eq!(once, twice);
    assert_eq!(change(&twice), once);
}
#[test]
fn adr_splice_ignores_heading_inside_fence() {
    assert_eq!(scan(c"## PURPOSE\nFoo\n\n```md\n## Example\n```\n\n### Sub\n# Title\n\n## STACK\nBar"),(0,"[PURPOSE][STACK]".to_owned()));
}
#[test]
fn adr_splice_refuses_unterminated_fence() {
    let doc = c"## PURPOSE\nFoo\n\n```\nunclosed sample\n\n## STACK\nBar";
    let (rc, msg) = structure(doc);
    assert_ne!(rc, 0);
    assert!(msg.contains("code fence"));
    let (rc, names) = scan(doc);
    assert_ne!(rc, 0);
    assert!(names.is_empty());
    assert!(edit(doc, c"STACK", c"New bar").is_none());
    assert_eq!(structure(c"## A\n```\nx\n```\n").0, 0);
}
