use super::*;

#[test]
fn byte_identity() {
    for (value, expected) in [
        (c"evil\x01name\xffend", "@bytes:6576696c016e616d65ff656e64"),
        (c"@bytes:ff", "@utf8:@bytes:ff"),
        (c"bär_ok", "bär_ok"),
    ] {
        let mut sb = Buffer::default();
        // SAFETY: the buffer starts empty and finish transfers a terminated allocation.
        unsafe {
            cbm_tree_cell_str(&mut sb, value.as_ptr(), true);
            let output = cbm_sb_finish(&mut sb);
            assert!(!output.is_null());
            let bytes = CStr::from_ptr(output).to_bytes().to_owned();
            libc::free(output.cast());
            assert_eq!(bytes, expected.as_bytes());
        }
    }
}
#[test]
fn embedded_nul() {
    let raw = b"a\0b";
    let mut output = null_mut();
    let mut len = 0;
    // SAFETY: the encoder uses the explicit byte count and writes both outputs.
    assert!(unsafe {
        cbm_output_encode_text(
            raw.as_ptr().cast(),
            raw.len(),
            &mut output,
            &mut len,
        )
    });
    assert!(output.is_null());
    assert_eq!(len, raw.len());
}
#[test]
fn metadata() {
    let input = r##"{"projects":[{"name":"alpha","nodes":10},{"name":"beta","nodes":20}],"total":2,"has_more":false,"nested":{"warning":"keep me"}}"##;
    let expected = "projects: 2  (cols: name nodes)\n  alpha 10\n  beta 20\ntotal: 2\nhas_more: false\nnested:\n  warning: \"keep me\"\n";
    assert_eq!(json::tree(input.as_bytes()).unwrap(), expected);
}
#[test]
fn multiline() {
    let input = r##"{"source":"int main(void) {\n\treturn 0;\n}","content":"# Decision\n\nKeep graph answers compact.\n"}"##;
    let expected = "source: |-\n  int main(void) {\n  \treturn 0;\n  }\ncontent: |\n  # Decision\n  \n  Keep graph answers compact.\n";
    assert_eq!(json::tree(input.as_bytes()).unwrap(), expected);
}
#[test]
fn dynamic_keys() {
    let input = r##"{"bad\nkey":{"colon:key":1,"":2},"rows":[{"col\tname":"x","close)":"y"}]}"##;
    let expected = "\"bad\\nkey\":\n  \"colon:key\": 1\n  \"\": 2\nrows: 1  (cols: \"col\\u0009name\" \"close)\")\n  x y\n";
    assert_eq!(json::tree(input.as_bytes()).unwrap(), expected);
}
#[test]
fn nul_cells() {
    let input = r##"{"a\u0000b":"x\u0000y","multiline":"x\u0000\ny","reserved":"@bytes:x\u0000y","rows":[{"k\u0000x":"v\u0000one","k\u0000y":"left"},{"k\u0000x":"two","k\u0000y":"q\u0000right"}]}"##;
    let expected = "\"a\\u0000b\": \"x\\u0000y\"\nmultiline: \"x\\u0000\\ny\"\nreserved: \"@utf8:@bytes:x\\u0000y\"\nrows: 2  (cols: \"k\\u0000x\" \"k\\u0000y\")\n  \"v\\u0000one\" left\n  two \"q\\u0000right\"\n";
    assert_eq!(json::tree(input.as_bytes()).unwrap(), expected);
}
fn table(
    key: &str,
    cols: &[&[u8]],
    cells: &[String],
    strings: &[bool],
    prefixes: &[bool],
) -> String {
    let cells: Vec<_> = cells.iter().map(|s| Some(s.as_bytes())).collect();
    Table {
        key: key.as_bytes(),
        rows: (cells.len() / cols.len()) as i32,
        cols,
        cells: &cells,
        strings,
        prefixes,
    }
    .output()
}
fn column(key: &str, cells: &[String]) -> String {
    table(key, &[b"path"], cells, &[true], &[true])
}
fn roundtrip(cells: &[String]) {
    let rendered = column("roundtrip", cells);
    let (dictionary, rows) = rendered.split_once("\nroundtrip:").unwrap();
    let mut prefixes = [None; 16];
    let (_, entries) = dictionary.split_once("roundtrip_refs:").unwrap();
    for line in entries.lines().skip(1).take_while(|l| l.starts_with("  ")) {
        let (id, prefix) = line[2..].split_once(' ').unwrap();
        prefixes[id.parse::<usize>().unwrap()] = Some(prefix);
    }
    let decoded: Vec<_> = rows
        .lines()
        .skip(1)
        .map(|line| {
            let cell = line.strip_prefix("  ").unwrap();
            if let Some(reference) = cell.strip_prefix('@') {
                let (id, suffix) = reference.split_once('+').unwrap();
                format!(
                    "{}{suffix}",
                    prefixes[id.parse::<usize>().unwrap()].unwrap()
                )
            } else {
                cell.to_owned()
            }
        })
        .collect();
    assert_eq!(decoded, cells);
}

#[test]
fn prefix_dictionary() {
    let cols: &[&[u8]] = &[b"qn", b"file", b"literal"];
    let cells: Vec<_> = (0..20)
        .flat_map(|i| {
            [
                format!("cbm-lean-output.tests.test_c_lsp.function_{i:02}"),
                "tests/test_c_lsp.c".to_owned(),
                format!("@0+literal_{i:02}"),
            ]
        })
        .collect();
    let compact = table("rows", cols, &cells, &[], &[true, true, false]);
    for part in [
        "rows_refs:",
        "rows_ref_rule: @N+suffix=prefix+suffix",
        "cbm-lean-output.tests.test_c_lsp.",
        "@0+function_00",
        "tests/test_c_lsp.c",
        "@1+",
        r#""@0+literal_00""#,
    ] {
        assert!(compact.contains(part), "{compact}");
    }
    assert!(compact.len() < 1200);
    let plain = table("rows", cols, &cells, &[], &[]);
    assert!(
        !plain.contains("rows_refs:")
            && plain.contains("cbm-lean-output.tests.test_c_lsp.function_00")
    );
    assert!(
        compact.len() + 64 <= plain.len()
            && compact.len() * 100 <= plain.len() * 85
    );
    let typed: Vec<_> = (0..20)
        .flat_map(|i| {
            [
                format!("services/orders/internal/handlers/file_{i:02}.go"),
                "file".to_owned(),
                (i + 1).to_string(),
            ]
        })
        .collect();
    let tree = table(
        "file_tree",
        &[b"path", b"type", b"children"],
        &typed,
        &[true, true, false],
        &[true, false, false],
    );
    for part in [
        "file_tree_refs:",
        "services/orders/internal/handlers/",
        "@0+file_00.go file 1",
    ] {
        assert!(tree.contains(part));
    }
    assert!(!tree.contains(r#"file "1""#));
    let small = table(
        "rows",
        &[b"qn", b"file"],
        &[
            "alpha.long.qualified.Name",
            "src/a.c",
            "beta.long.qualified.Name",
            "src/b.c",
        ]
        .map(str::to_owned),
        &[],
        &[],
    );
    assert!(
        !small.contains("rows_refs:")
            && small.contains("alpha.long.qualified.Name src/a.c")
    );
    let paths: Vec<_> = (0..36)
        .map(|i| match i {
            0..8 => format!("services/orders/internal/handlers/file_{i:02}.go"),
            8..16 => format!("acme::orders::handlers::function_{i:02}"),
            16..24 => format!(r"C:\workspace\orders\handlers\file_{i:02}.cpp"),
            24..32 => format!("paket.über.modul.handler_{i:02}"),
            _ => "services/orders/shared/exact/value.go".to_owned(),
        })
        .collect();
    roundtrip(&paths);
    let members = |prefix: &str| {
        (0..20)
            .map(|i| format!("{prefix}member_{i:02}"))
            .collect::<Vec<_>>()
    };
    let refish = column("refish", &members("@0+namespace.component."));
    assert!(
        refish.contains(r#""@0+namespace.component.""#)
            && refish.contains("  @0+member_00\n")
    );
    let numeric = column("numeric_prefix", &members("123456789012."));
    if numeric.contains("numeric_prefix_refs:") {
        assert!(
            numeric.contains(r#""123456789012.""#)
                && numeric.contains("  @0+member_00\n")
        );
    } else {
        assert!(numeric.contains("123456789012.member_00"));
    }
    let cheap: Vec<_> = (0..200)
        .map(|i| format!("establishment.handler_{i:04}"))
        .collect();
    let direct = column("token_cheap", &cheap);
    assert!(
        !direct.contains("token_cheap_refs:")
            && direct.contains("establishment.handler_0000")
    );
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::{align_of, offset_of, size_of};
    assert!(size_of::<Buffer>() == 32);
    assert!(align_of::<Buffer>() == 8);
    assert!(offset_of!(Buffer, data) == 0);
    assert!(offset_of!(Buffer, len) == 8);
    assert!(offset_of!(Buffer, cap) == 16);
    assert!(offset_of!(Buffer, oom) == 24);
};
