//! The file that a JS or TS import names below a package of this project, such
//! as `@acme/kit/locale/words`.

use super::graph::{Node, Resolution, lookup, pkgmap};
use super::manifest::{DEPENDENCY_KEY, EXPORT_KEY, FOLDER_KEY, PACKAGE_KEY};
use super::resolve::{aliased, module_file};
use super::{HashTable, dirname, join};
use crate::import_path::{
    below_root, is_script, package_name, sources, split_package, stem,
};

/// The modules of Node that an import can name without `node:`. Those with a
/// slash, such as `fs/promises`, are not here.
const NODE_MODULES: &[&[u8]] = &[
    b"assert",
    b"async_hooks",
    b"buffer",
    b"child_process",
    b"cluster",
    b"console",
    b"constants",
    b"crypto",
    b"dgram",
    b"diagnostics_channel",
    b"dns",
    b"domain",
    b"events",
    b"fs",
    b"http",
    b"http2",
    b"https",
    b"inspector",
    b"module",
    b"net",
    b"os",
    b"path",
    b"perf_hooks",
    b"process",
    b"punycode",
    b"querystring",
    b"readline",
    b"repl",
    b"stream",
    b"string_decoder",
    b"sys",
    b"timers",
    b"tls",
    b"trace_events",
    b"tty",
    b"url",
    b"util",
    b"v8",
    b"vm",
    b"wasi",
    b"worker_threads",
    b"zlib",
];

/// Does a script at `source` import this path from outside of the project?
/// Then it is a module of Node, or a `package.json` in the folder of the
/// script or above asks for a package that the project does not have itself.
pub(super) fn outside(source: &[u8], path: &[u8]) -> bool {
    if path.starts_with(b"node:") {
        return true;
    }
    // SAFETY: Resolution runs within one index run, as `pkgmap` requires.
    let (Some(name), Some(map)) = (package_name(path), unsafe { pkgmap() })
    else {
        return false;
    };
    let mut folder = dirname(source);
    let asked = loop {
        let key = [DEPENDENCY_KEY, folder, b"/", name].concat();
        if lookup(map, &key).is_some() {
            break true;
        }
        if folder.is_empty() {
            break false;
        }
        folder = dirname(folder);
    };
    asked && !in_project(name)
}

/// Is the package that `path` names one of the project?
pub(super) fn in_project(path: &[u8]) -> bool {
    // SAFETY: as above.
    let map = unsafe { pkgmap() };
    package_name(path).zip(map).is_some_and(|(name, map)| {
        lookup(map, &[FOLDER_KEY, name].concat()).is_some()
    })
}

/// The module at `path`, or the folder if `path` names one with an `index`
/// file. A file without a module, as in a hidden folder, gives its File node.
fn at<'a>(res: &Resolution<'a>, path: &[u8]) -> Option<&'a Node> {
    let wanted = stem(path);
    let folder = |node: &&Node| {
        node.label() == Some(b"Folder")
            && node.path() == Some(wanted)
            && node
                .qn()
                .and_then(|qn| res.graph.qn(&[qn, b".index"].concat()))
                .is_some_and(module_file)
    };
    let module = |node: &&Node| {
        module_file(node)
            && node
                .path()
                .is_some_and(|file| file == path || stem(file) == wanted)
    };
    // The extension keeps a dot in `tool.config` from being cut off.
    res.module_at(&[wanted, b".ts"].concat())
        .filter(|node| module(node) || folder(node))
        .or_else(|| res.module_at(path).filter(module))
        .or_else(|| {
            [b"".as_slice(), b".ts", b".tsx", b".js"]
                .into_iter()
                .find_map(|end| res.file(&[path, end].concat()))
        })
}

/// `kit` for the file `kit.ts` or `kit/index.ts` directly below an explicit
/// `baseUrl`. TypeScript looks there before it looks for a package, but after
/// the `paths`. A module of Node comes before such a file.
pub(super) fn below_base<'a>(
    res: &Resolution<'a>,
    source: &[u8],
    path: &[u8],
) -> Option<&'a Node> {
    if path.contains(&b'/')
        || path.starts_with(b".")
        || NODE_MODULES.contains(&path)
        || aliased(&res.modules, path).is_some()
    {
        return None;
    }
    let base = res.modules.base_url()?;
    let base = base.strip_suffix(b"/").unwrap_or(base);
    at(res, &join(base, path)).filter(|node| {
        node.label() == Some(b"Folder")
            || node
                .path()
                .is_some_and(|file| file != source && is_script(file))
    })
}

/// What `exports` of the package gives for `rest`: the target of the same
/// path, or of the longest pattern `locale/*` with the rest in place of `*`.
fn exported(map: &HashTable, folder: &[u8], rest: &[u8]) -> Option<Vec<u8>> {
    let key = |sub: &[u8]| [EXPORT_KEY, folder, b"/", sub].concat();
    if let Some(target) = lookup(map, &key(rest)) {
        return Some(target.to_vec());
    }
    (0..rest.len())
        .rev()
        .filter(|&cut| cut == 0 || rest[cut - 1] == b'/')
        .find_map(|cut| {
            let target = lookup(map, &key(&[&rest[..cut], b"*"].concat()))?;
            let star = target.iter().position(|&byte| byte == b'*')?;
            Some([&target[..star], &rest[cut..], &target[star + 1..]].concat())
        })
}

/// `None` if `path` names nothing below a package of this project. `Some(None)`
/// if its package has no such file in the index. Without a scope, `app/util`
/// can also start with a folder that has the name of a package: then `None`.
pub(super) fn below_package<'a>(
    res: &Resolution<'a>,
    path: &[u8],
) -> Option<Option<&'a Node>> {
    let (name, rest) = split_package(path)?;
    // SAFETY: Resolution runs within one index run, as `pkgmap` requires.
    let map = unsafe { pkgmap() }?;
    let folder = lookup(map, &[FOLDER_KEY, name].concat())?;
    let target = exported(map, folder, rest);
    let file = target
        .iter()
        .map(Vec::as_slice)
        .chain([rest])
        .flat_map(sources)
        .find_map(|file| at(res, &join(folder, &file)));
    (file.is_some() || name.starts_with(b"@")).then_some(file)
}

/// `@/focus/tools` names no package, so it is an alias. If the settings do not
/// say where it leads, it is the file `focus/tools` in a folder above the
/// importing script, if only one of them has it. Another package can have the
/// same path, so the search ends at the folder with the `package.json`. If the
/// settings know the alias, only the place they name counts.
pub(super) fn above<'a>(
    res: &Resolution<'a>,
    source: &[u8],
    path: &[u8],
) -> Option<&'a Node> {
    let wanted = below_root(path)?;
    // A `baseUrl` alone puts a folder before the whole path.
    if let Some(known) = aliased(&res.modules, path)
        .filter(|known| !known.bytes().ends_with(path))
    {
        return at(res, known.bytes());
    }
    // SAFETY: Resolution runs within one index run, as `pkgmap` requires.
    let map = unsafe { pkgmap() };
    let mut folder = dirname(source);
    let mut only = None;
    loop {
        let found = at(res, &join(folder, wanted))
            .filter(|node| node.path() != Some(source));
        if found.is_some() && only.is_some() {
            return None;
        }
        only = only.or(found);
        if folder.is_empty()
            || map.is_some_and(|map| {
                lookup(map, &[PACKAGE_KEY, folder].concat()).is_some()
            })
        {
            return only;
        }
        folder = dirname(folder);
    }
}
