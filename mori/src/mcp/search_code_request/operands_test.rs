use super::*;

#[test]
fn path_patterns_cross_directories() {
    for (pattern, path, expected) in [
        ("src/**/*.c", "src/mcp/mcp.c", true),
        ("src/**/*.c", "src/main.c", true),
        ("src/**/*.c", "lib/src/main.c", false),
        ("**/main.c", "main.c", true),
        ("**/main.c", "a/b/main.c", true),
        ("*/main.c", "main.c", false),
        ("a/*b*c", "a/xbxbxc", true),
        ("a/*b*c", "a/xbxbx", false),
        ("a/?", "a/", false),
        ("a/?", "a/b", true),
        ("a/**", "a/", true),
        ("mcp/m", "src/mcp/mcp.c", true),
        ("mcp/x", "src/mcp/mcp.c", false),
    ] {
        assert_eq!(
            path_matches(pattern.as_bytes(), path.as_bytes()),
            expected,
            "{pattern} {path}"
        );
    }
}

#[test]
fn only_a_plain_suffix_is_applied_before_a_windows_scan() {
    for pattern in ["*.pas", "*.PAS", "*.d.ts", "*.foo-bar_1"] {
        assert!(can_prefilter(pattern.as_bytes()), "{pattern}");
    }
    for pattern in [
        "",
        ".pas",
        "*.",
        "*.*",
        "src/*.pas",
        r"src\*.pas",
        "*.c++",
        "*R&D*.go",
    ] {
        assert!(!can_prefilter(pattern.as_bytes()), "{pattern}");
    }
    assert!(matches_suffix(b"src/UnitMain.PAS", b"*.pas"));
    assert!(matches_suffix(b"types/index.D.TS", b"*.d.ts"));
    assert!(!matches_suffix(b"src/UnitMain.pas.bak", b"*.pas"));
    assert!(!matches_suffix(b"s", b"*.pas"));
    assert!(!matches_suffix(b"types/index.ts", b"*.d.ts"));
}

/// The commands that the C handler built.
#[test]
fn powershell_commands_match_the_c_commands() {
    let command = |scope, file_pattern, use_regex| {
        powershell_command(&scope, file_pattern, c"C:/t/pat", use_regex)
            .into_string()
            .unwrap()
    };
    let list = || Scope::List(c"C:/t/files");
    let root = || Scope::Directory(c"C:/repo");
    assert_eq!(command(list(), Some(c"*x*.go"), false), SCOPED_PATTERN);
    assert_eq!(command(list(), None, true), SCOPED);
    assert_eq!(command(root(), Some(c"*.go"), true), DIRECTORY_PATTERN);
    assert_eq!(command(root(), None, false), DIRECTORY);
}

const SCOPED_PATTERN: &str = r#"powershell -Command "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $pat = Get-Content -Encoding UTF8 -LiteralPath 'C:/t/pat'; Get-Content -Encoding UTF8 -LiteralPath 'C:/t/files' | ForEach-Object { Select-String -LiteralPath $_ -Pattern $pat -SimpleMatch -ErrorAction Stop } | Where-Object { $_.Path -like '**x*.go' } | ForEach-Object { $_.Path + [char]9 + $_.LineNumber + [char]9 + $_.Line }""#;
const SCOPED: &str = r#"powershell -Command "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $pat = Get-Content -Encoding UTF8 -LiteralPath 'C:/t/pat'; Get-Content -Encoding UTF8 -LiteralPath 'C:/t/files' | ForEach-Object { Select-String -LiteralPath $_ -Pattern $pat -ErrorAction Stop } | ForEach-Object { $_.Path + [char]9 + $_.LineNumber + [char]9 + $_.Line }""#;
const DIRECTORY_PATTERN: &str = r#"powershell -Command "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-ChildItem -Recurse -Path 'C:/repo\*' -Include '*.go' -File -ErrorAction SilentlyContinue | Select-String -Pattern (Get-Content -Encoding UTF8 -LiteralPath 'C:/t/pat') -ErrorAction Stop | ForEach-Object { $_.Path + [char]9 + $_.LineNumber + [char]9 + $_.Line }""#;
const DIRECTORY: &str = r#"powershell -Command "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-ChildItem -Recurse -Path 'C:/repo\*' -File -ErrorAction SilentlyContinue | Select-String -Pattern (Get-Content -Encoding UTF8 -LiteralPath 'C:/t/pat') -SimpleMatch -ErrorAction Stop | ForEach-Object { $_.Path + [char]9 + $_.LineNumber + [char]9 + $_.Line }""#;

#[test]
fn scoped_postfilter() {
    for pattern in [c"*.go", c"*handler*.go"] {
        let command = powershell_command(
            &Scope::List(c"C:/tmp/filelist"),
            Some(pattern),
            c"C:/tmp/pattern",
            false,
        )
        .into_string()
        .unwrap();
        let pattern = pattern.to_str().unwrap();
        assert!(
            !command
                .contains(&format!("Where-Object {{ $_ -like '{pattern}' }}"))
        );
        let scan = command.find("ForEach-Object { Select-String").unwrap();
        let filter = command
            .find(&format!("Where-Object {{ $_.Path -like '*{pattern}' }}"))
            .unwrap();
        assert!(scan < filter);
    }
}

#[test]
fn utf8_prelude() {
    for (scoped, pattern) in [
        (true, Some(c"*.go")),
        (true, Some(c"*x*z*.go")),
        (true, None),
        (false, Some(c"*.go")),
        (false, None),
    ] {
        let scope = if scoped {
            Scope::List(c"C:/tmp/filelist")
        } else {
            Scope::Directory(c"C:/tmp/root")
        };
        let command =
            powershell_command(&scope, pattern, c"C:/tmp/pattern", false);
        assert!(command.to_bytes().starts_with(b"powershell -Command \"[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; "));
    }
}
