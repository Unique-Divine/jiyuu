//! The file that a JS or TS import path names, when only a symbol with the name
//! of a part of that path was found.

use super::graph::{Node, Resolution, lookup, pkgmap, rel_join};
use super::resolve::{module_file, split_last};
use super::{dirname, join};
use crate::import_path::{ends_with_import, stem};

/// The entry of the package of this project with the name `path`, if `file` is
/// part of that package. An entry that is built, such as `dist/main.js`, is not
/// in the index, but its source `src/main.ts` or the folder is. A path below
/// the package names a file itself.
fn package_entry<'a>(
    res: &Resolution<'a>,
    path: &[u8],
    file: &[u8],
) -> Option<&'a Node> {
    // SAFETY: Resolution runs within one index run, as `pkgmap` requires.
    let entry = lookup(unsafe { pkgmap() }?, path)?;
    let mut qn = entry;
    let folder = loop {
        qn = split_last(qn, b'.')?.0;
        if let Some(node) = res.graph.qn(qn) {
            break node;
        }
    };
    if folder.label() != Some(b"Folder")
        || !file.strip_prefix(folder.path()?)?.starts_with(b"/")
    {
        return None;
    }
    let source = [qn, b".src"].concat();
    let name = split_last(entry, b'.')?.1;
    res.graph
        .qn(&[source.as_slice(), b".", name].concat())
        .filter(|node| module_file(node) && name != b"index")
        .or_else(|| res.graph.qn(&source))
        .or(Some(folder))
}

/// The node to which an import of the file of `symbol` goes: its module, or
/// the folder for an `index` file.
pub(super) fn home<'a>(
    res: &Resolution<'a>,
    symbol: &'a Node,
    file: &[u8],
) -> &'a Node {
    let index = stem(file) == dirname(file);
    let mut qn = symbol.qn().unwrap_or_default();
    while let Some((outer, _)) = split_last(qn, b'.') {
        if let Some(node) = res.graph.qn(outer).filter(|node| {
            (module_file(node) && node.path() == Some(file))
                || (index && node.path() == Some(dirname(file)))
        }) {
            return node;
        }
        qn = outer;
    }
    res.file(file).unwrap_or(symbol)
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
    let named_stem = |file: &[u8]| match &place {
        Some(place) => stem(file) == stem(place),
        None => ends_with_import(stem(file), stem(path)),
    };
    if named(file) || named_stem(file) {
        return Some((0, home(res, symbol, file)));
    }
    // A folder is imported through its `index` file.
    let mut folder = dirname(file);
    while !folder.is_empty() {
        if named(folder) {
            return res.module_at(folder).map(|node| (1, node));
        }
        folder = dirname(folder);
    }
    package_entry(res, path, file).map(|node| (2, node))
}
