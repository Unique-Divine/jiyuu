//! The file that a JS or TS import path names, when only a symbol with the name
//! of a part of that path was found.

use super::graph::{Node, Resolution, fqn_module, lookup, pkgmap, rel_join};
use super::resolve::{module_file, split_last};
use super::{dirname, join};
use crate::import_path::{ends_with_import, stem};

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
    let named_stem = |file: &[u8]| match &place {
        Some(place) => stem(file) == stem(place),
        None => ends_with_import(stem(file), stem(path)),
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
