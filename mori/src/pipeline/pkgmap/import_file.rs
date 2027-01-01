//! The file that a JS or TS import path names, when only a symbol with the name
//! of a part of that path was found.

use super::graph::{Node, Resolution, fqn_module, lookup, pkgmap, rel_join};
use super::resolve::{module_file, split_last};
use super::{dirname, join};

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

fn without_index(path: &[u8]) -> &[u8] {
    path.strip_suffix(b"/index").unwrap_or(path)
}

/// What follows an alias or a scoped package: `data/encode` for
/// `@acme/app/data/encode`, `shared/tool` for `@/shared/tool`.
fn below_alias(path: &[u8]) -> Option<&[u8]> {
    let (first, rest) = split_first(path)?;
    match first {
        b"@" | b"~" | b"#" | [b'$', ..] => Some(rest),
        [b'@', ..] => split_first(rest).map(|(_, rest)| rest),
        _ => None,
    }
}

/// Does `file` (or a folder) lie at `path`, which is no relative path? The
/// start of the project folder is unknown. `lodash/debounce` is no
/// `src/debounce.ts`, and `react` alone names no file.
fn ends_with_import(file: &[u8], path: &[u8]) -> bool {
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

/// Is `file` part of the package of this project that `path` names? An entry
/// such as `dist/index.js` is not in the index.
fn in_package(res: &Resolution<'_>, path: &[u8], file: &[u8]) -> bool {
    // SAFETY: Resolution runs within one index run, as `pkgmap` requires.
    let Some(map) = (unsafe { pkgmap() }) else {
        return false;
    };
    let mut package = path;
    let entry = loop {
        if let Some(entry) = lookup(map, package) {
            break entry;
        }
        let Some((outer, _)) = split_last(package, b'/') else {
            return false;
        };
        package = outer;
    };
    let mut folder = dirname(file);
    while res.file(&join(folder, b"package.json")).is_none() {
        if folder.is_empty() {
            return false;
        }
        folder = dirname(folder);
    }
    fqn_module(res.modules.project, folder).is_some_and(|folder| {
        entry
            .strip_prefix(folder.bytes())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"."))
    })
}

/// The module of the file in which `node` lies.
fn module_around<'a>(res: &Resolution<'a>, node: &Node) -> Option<&'a Node> {
    let mut qn = node.qn()?;
    while let Some((outer, _)) = split_last(qn, b'.') {
        if let Some(module) = res
            .graph
            .qn(outer)
            .filter(|outer| module_file(outer) && outer.path() == node.path())
        {
            return Some(module);
        }
        qn = outer;
    }
    None
}

/// The target of an import of `path` in the file `source`, if `symbol` lies
/// where the path points. A smaller number is a better match.
pub(super) fn target_at<'a>(
    res: &Resolution<'a>,
    source: &[u8],
    path: &[u8],
    symbol: &'a Node,
) -> Option<(u8, &'a Node)> {
    let file = symbol.path()?;
    let place = if path.starts_with(b".") {
        Some(rel_join(dirname(source), path)?)
    } else if path.contains(&b'/') {
        None
    } else {
        res.modules.base_url().map(|base| join(base, path))
    };
    let named = |file: &[u8]| match &place {
        Some(place) => file == place.as_slice(),
        None => ends_with_import(file, path),
    };
    let named_stem = |file: &[u8]| {
        let stem = |path| without_index(without_script_extension(path));
        match &place {
            Some(place) => stem(file) == stem(place),
            None => ends_with_import(stem(file), stem(path)),
        }
    };
    if named(file) || named_stem(file) {
        return Some((0, module_around(res, symbol).unwrap_or(symbol)));
    }
    // A folder is imported through its `index` file.
    let mut folder = dirname(file);
    while !folder.is_empty() {
        if named(folder) {
            return res
                .module_at(folder)
                .filter(|node| module_file(node))
                .filter(|node| node.other_than(res.source_qn))
                .map(|node| (1, node));
        }
        folder = dirname(folder);
    }
    in_package(res, path, file)
        .then(|| (2, module_around(res, symbol).unwrap_or(symbol)))
}

#[cfg(test)]
mod tests {
    use super::{ends_with_import, without_index, without_script_extension};

    #[test]
    fn packages_and_aliases() {
        for (path, file, named) in [
            ("@/shared/tool", "pkg/src/shared/tool", true),
            ("@/shared/tool", "pkg/src/other/tool", false),
            ("~/tool", "src/tool", true),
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
        for (path, stem) in [
            ("a/tool.ts", "a/tool"),
            ("a/tool.d.ts", "a/tool"),
            ("a/tool/index.js", "a/tool"),
            ("a/tool.test.ts", "a/tool.test"),
            ("a/Tool.vue", "a/Tool.vue"),
        ] {
            assert_eq!(
                without_index(without_script_extension(path.as_bytes())),
                stem.as_bytes()
            );
        }
    }
}
