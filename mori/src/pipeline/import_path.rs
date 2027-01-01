//! Compare the path of a JS or TS import with the path of a file.

const SCRIPTS: [&[u8]; 8] = [
    b".ts", b".tsx", b".js", b".jsx", b".mjs", b".cjs", b".mts", b".cts",
];

/// Is the file JS or TS, or does it have a part in such a language?
#[cfg_attr(not(feature = "native-engine-abi"), allow(dead_code))]
pub(crate) fn is_script(file: &[u8]) -> bool {
    let parts: [&[u8]; 3] = [b".vue", b".svelte", b".astro"];
    SCRIPTS.iter().chain(&parts).any(|end| file.ends_with(end))
}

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

/// The package name and the path below it: `@acme/kit` and `locale/words` for
/// `@acme/kit/locale/words`.
pub(crate) fn split_package(path: &[u8]) -> Option<(&[u8], &[u8])> {
    let (first, rest) = split_first(path)?;
    let (name, rest) = if first.starts_with(b"@") {
        let (package, rest) = split_first(rest)?;
        (&path[..first.len() + 1 + package.len()], rest)
    } else {
        (first, rest)
    };
    (!matches!(name, b"" | b"." | b"..") && !rest.is_empty())
        .then_some((name, rest))
}

/// The package of an import, with or without a path below it.
#[cfg_attr(not(feature = "native-engine-abi"), allow(dead_code))]
pub(crate) fn package_name(path: &[u8]) -> Option<&[u8]> {
    if let Some((name, _)) = split_package(path) {
        return Some(name);
    }
    let parts = path.split(|&byte| byte == b'/').count();
    let wanted = if path.starts_with(b"@") { 2 } else { 1 };
    (parts == wanted && !matches!(path, b"" | b"." | b"..")).then_some(path)
}

/// Where the source of `file` may lie in its package. `dist/locale/words.js`
/// is built from `src/locale/words.ts`, and `locale/words` may be short for
/// a file below `src`.
pub(crate) fn sources(file: &[u8]) -> Vec<Vec<u8>> {
    let below_src = |file: &[u8]| [b"src/", file].concat();
    let mut paths = vec![file.to_vec(), below_src(file)];
    if let Some((b"dist" | b"build" | b"lib" | b"out", rest)) = split_first(file)
    {
        paths.extend([below_src(rest), rest.to_vec()]);
        if let Some((b"esm" | b"cjs" | b"types", rest)) = split_first(rest) {
            paths.push(below_src(rest));
        }
    }
    paths
}

/// What follows an alias or a scope: `app/data/encode` for
/// `@acme/app/data/encode`, `shared/tool` for `@/shared/tool` and for
/// `@/../shared/tool`.
fn below_alias(path: &[u8]) -> Option<&[u8]> {
    let (first, mut rest) = split_first(path)?;
    while let Some(above) = rest.strip_prefix(b"../") {
        rest = above;
    }
    match first {
        b"@" | b"~" | b"#" | b"@@" | b"~~" | [b'$', ..] => Some(rest),
        [b'@', ..] => Some(rest).filter(|rest| rest.contains(&b'/')),
        _ => None,
    }
}

/// The path behind an alias that no package can be called. What `#/` means is
/// written in `package.json`.
#[cfg_attr(not(feature = "native-engine-abi"), allow(dead_code))]
pub(crate) fn below_root(path: &[u8]) -> Option<&[u8]> {
    let (first, rest) = split_first(path)?;
    (matches!(first, b"@" | b"~") && !rest.starts_with(b"..")).then_some(rest)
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
    use super::{ends_with_import, package_name, sources, split_package, stem};

    #[test]
    fn package_names() {
        for (path, want) in [
            ("kit", Some("kit")),
            ("kit/words/a", Some("kit")),
            ("@acme/kit", Some("@acme/kit")),
            ("@acme/kit/words", Some("@acme/kit")),
            ("@acme", None),
            ("./kit", None),
            ("..", None),
            ("", None),
        ] {
            let want = want.map(str::as_bytes);
            assert_eq!(package_name(path.as_bytes()), want, "{path}");
        }
    }

    #[test]
    fn packages_and_aliases() {
        for (path, file, named) in [
            ("@/shared/tool", "pkg/src/shared/tool", true),
            ("@/shared/tool", "pkg/src/other/tool", false),
            ("@/../kit/src/tool", "kit/src/tool", true),
            ("@/../kit/src/tool", "src/tool", false),
            ("~/tool", "src/tool", true),
            ("~~/server/tool", "server/tool", true),
            ("@@/server/tool", "server/tool", true),
            ("@@/server/tool", "web/tool", false),
            ("$lib/tool", "src/lib/tool", true),
            ("@shared/tool", "src/shared/tool", true),
            ("@acme/tool", "src/tool", false),
            ("@acme/app/data/encode", "packages/app/data/encode", true),
            ("@mui/material/Button", "src/components/Button", false),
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
    fn packages() {
        for (path, want) in [
            (
                "@acme/kit/locale/words",
                Some(("@acme/kit", "locale/words")),
            ),
            ("kit/words", Some(("kit", "words"))),
            ("@acme/kit", None),
            ("kit", None),
            ("kit/", None),
            ("../words", None),
        ] {
            let want =
                want.map(|(a, b): (&str, &str)| (a.as_bytes(), b.as_bytes()));
            assert_eq!(split_package(path.as_bytes()), want, "{path}");
        }
    }

    #[test]
    fn built_files() {
        let paths = |file: &str| -> Vec<String> {
            sources(file.as_bytes())
                .into_iter()
                .map(|path| String::from_utf8(path).unwrap())
                .collect()
        };
        assert_eq!(paths("a/b"), ["a/b", "src/a/b"]);
        assert_eq!(
            paths("dist/esm/b.js"),
            [
                "dist/esm/b.js",
                "src/dist/esm/b.js",
                "src/esm/b.js",
                "esm/b.js",
                "src/b.js"
            ]
        );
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
