//! Compare the path of a JS or TS import with the path of a file.

const SCRIPTS: [&[u8]; 8] = [
    b".ts", b".tsx", b".js", b".jsx", b".mjs", b".cjs", b".mts", b".cts",
];

fn without_script_extension(path: &[u8]) -> &[u8] {
    let path = SCRIPTS
        .iter()
        .find_map(|extension| path.strip_suffix(*extension))
        .unwrap_or(path);
    path.strip_suffix(b".d").unwrap_or(path)
}

fn split_first(path: &[u8]) -> Option<(&[u8], &[u8])> {
    let slash = path.iter().position(|&byte| byte == b'/')?;
    Some((&path[..slash], &path[slash + 1..]))
}

/// `a/tool` for `a/tool.d.ts`, `a/tool.js` and `a/tool/index.ts`.
pub(crate) fn stem(path: &[u8]) -> &[u8] {
    let path = without_script_extension(path);
    path.strip_suffix(b"/index").unwrap_or(path)
}

/// What follows an alias or a scoped package: `data/encode` for
/// `@acme/app/data/encode`, `shared/tool` for `@/shared/tool`.
fn below_alias(path: &[u8]) -> Option<&[u8]> {
    let (first, rest) = split_first(path)?;
    match first {
        b"@" | b"~" | b"#" | b"@@" | b"~~" | [b'$', ..] => Some(rest),
        [b'@', ..] => split_first(rest).map(|(_, rest)| rest),
        _ => None,
    }
}

/// Does `file` (or a folder) lie at `path`, which is no relative path? The
/// start of the project folder is unknown. `lodash/debounce` is no
/// `src/debounce.ts`, and `react` alone names no file.
pub(crate) fn ends_with_import(file: &[u8], path: &[u8]) -> bool {
    let whole = match path {
        [b'@' | b'~' | b'#', rest @ ..] => rest,
        _ => path,
    };
    [
        below_alias(path),
        Some(whole).filter(|path| path.contains(&b'/')),
    ]
    .into_iter()
    .flatten()
    .filter(|wanted| !wanted.is_empty())
    .any(|wanted| {
        file.strip_suffix(wanted)
            .is_some_and(|before| before.is_empty() || before.ends_with(b"/"))
    })
}

#[cfg(test)]
mod tests {
    use super::{ends_with_import, stem};

    #[test]
    fn packages_and_aliases() {
        for (path, file, named) in [
            ("@/shared/tool", "pkg/src/shared/tool", true),
            ("@/shared/tool", "pkg/src/other/tool", false),
            ("~/tool", "src/tool", true),
            ("~~/server/tool", "server/tool", true),
            ("@@/server/tool", "server/tool", true),
            ("@@/server/tool", "web/tool", false),
            ("$lib/tool", "src/lib/tool", true),
            ("@shared/tool", "src/shared/tool", true),
            ("@acme/tool", "src/tool", false),
            ("@acme/app/data/encode", "packages/app/data/encode", true),
            ("react", "src/react", false),
            ("lodash/debounce", "src/debounce", false),
            ("lib/tool", "src/lib/tool", true),
            ("lib/tool", "src/mylib/tool", false),
            ("node:path", "src/path", false),
        ] {
            assert_eq!(
                ends_with_import(file.as_bytes(), path.as_bytes()),
                named,
                "{path} {file}"
            );
        }
    }

    #[test]
    fn stems() {
        for (path, want) in [
            ("a/tool.ts", "a/tool"),
            ("a/tool.d.ts", "a/tool"),
            ("a/tool/index.js", "a/tool"),
            ("a/tool.test.ts", "a/tool.test"),
            ("a/Tool.vue", "a/Tool.vue"),
        ] {
            assert_eq!(stem(path.as_bytes()), want.as_bytes());
        }
    }
}
