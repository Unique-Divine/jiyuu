//! The files behind the modules and type aliases of a Rust crate, from the scope that
//! `doclink_rs.c` stores for each file. Its records `N` (inline module), `D` (`mod name;`),
//! `U` (import) and `T` (item) are described there.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char};

/// A module: the file that holds it, and its inline modules in that file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Module {
    pub(crate) file: String,
    pub(crate) inline: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Declared {
    Inline,
    /// `mod name;`, whose file follows from its name.
    Named,
    /// `#[path = "file"] mod name;`
    File(String),
    /// The file depends on the build, as with `cfg_attr`, or two records disagree.
    Open,
}

/// What one file declares.
#[derive(Default)]
struct Scope {
    /// By the path inside the file, such as `types::deep`.
    modules: HashMap<String, Declared>,
    /// The paths that the type aliases at the top of the file stand for, with the
    /// file's imports put in.
    aliases: HashMap<String, String>,
}

impl Scope {
    /// `None` when `text` is not the scope of a Rust file.
    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next() != Some("rs1") {
            return None;
        }
        let mut scope = Self::default();
        let mut inline = HashMap::from([("0", String::new())]);
        let mut uses: HashMap<&str, Option<&str>> = HashMap::new();
        for line in lines {
            let fields: Vec<&str> = line.split('\t').collect();
            match fields[..] {
                ["N", id, parent, _, _, flags, name] => {
                    let Some(path) = nested(&inline, parent, name) else {
                        continue;
                    };
                    let module = if unclear(flags) {
                        Declared::Open
                    } else {
                        Declared::Inline
                    };
                    scope.declare(path.clone(), module);
                    inline.insert(id, path);
                }
                ["D", parent, flags, name, file] => {
                    let Some(path) = nested(&inline, parent, name) else {
                        continue;
                    };
                    let module = if unclear(flags) {
                        Declared::Open
                    } else if file == "-" {
                        Declared::Named
                    } else {
                        Declared::File(file.to_owned())
                    };
                    scope.declare(path, module);
                }
                ["U", "0", _, "b" | "s", local, path] => {
                    uses.entry(local)
                        .and_modify(|known| {
                            *known = known.filter(|known| *known == path);
                        })
                        .or_insert(Some(path));
                }
                ["T", "0", _, _, _, "A", name, _, target] if target != "-" => {
                    // Under different `cfg`, an alias can stand for two types.
                    scope
                        .aliases
                        .entry(name.to_owned())
                        .and_modify(|known| {
                            if known != target {
                                known.clear();
                            }
                        })
                        .or_insert_with(|| target.to_owned());
                }
                _ => {}
            }
        }
        for target in scope.aliases.values_mut() {
            let (first, rest) = target.split_once("::").unwrap_or((target, ""));
            match uses.get(first) {
                Some(Some(path)) if rest.is_empty() => {
                    *target = (*path).to_owned();
                }
                Some(Some(path)) => *target = format!("{path}::{rest}"),
                Some(None) => target.clear(),
                None => {}
            }
        }
        Some(scope)
    }

    fn declare(&mut self, path: String, module: Declared) {
        self.modules
            .entry(path)
            .and_modify(|known| {
                if *known != module {
                    *known = Declared::Open;
                }
            })
            .or_insert(module);
    }

    /// Whether other files can follow the same names to the same places. A new name
    /// has no users yet, and an inline module holds no other file.
    fn leads_alike(&self, before: &Self) -> bool {
        let moved = |module: &&Declared| {
            matches!(module, Declared::File(_) | Declared::Open)
        };
        self.modules
            .keys()
            .chain(before.modules.keys())
            .all(|path| {
                self.modules.get(path).filter(moved)
                    == before.modules.get(path).filter(moved)
            })
            && self.aliases.iter().all(|(name, target)| {
                before.aliases.get(name).is_none_or(|old| old == target)
            })
    }
}

/// Whether the file of a module depends on the build. The first flag is the visibility,
/// where `c` stands for `pub(crate)`.
fn unclear(flags: &str) -> bool {
    flags.chars().skip(1).any(|flag| flag == 'c')
}

/// The path of `name` in the inline module `parent`.
fn nested(
    inline: &HashMap<&str, String>,
    parent: &str,
    name: &str,
) -> Option<String> {
    let parent = inline.get(parent)?;
    Some(if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}::{name}")
    })
}

#[derive(Default)]
pub(crate) struct ModuleTree {
    files: HashSet<String>,
    /// A file is missing here when its scope was too large to store.
    scopes: HashMap<String, Scope>,
    /// The modules that mount a file with `#[path]`.
    mounts: HashMap<String, Vec<Module>>,
}

fn split_file(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// `dir` joined with a relative path. `None` when it leaves the repository.
fn join(dir: &str, path: &str) -> Option<String> {
    if path.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> =
        dir.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

impl ModuleTree {
    #[cfg(test)]
    fn new<'a>(
        files: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    ) -> Self {
        let mut tree = Self::default();
        for (file, rows) in files {
            tree.add(file, Some(&tests::scope(rows.unwrap_or_default())));
        }
        tree.link();
        tree
    }

    fn add(&mut self, file: &str, scope: Option<&str>) {
        self.files.insert(file.to_owned());
        if let Some(scope) = scope.and_then(Scope::parse) {
            self.scopes.insert(file.to_owned(), scope);
        }
    }

    /// Find the mounts once every file is added.
    fn link(&mut self) {
        // Where a mounted file looks for its own modules does not depend on its
        // mount, but a `#[path]` inside an inline module depends on whether the file
        // around it is mounted. So those come second.
        for nested in [false, true] {
            let mut found = Vec::new();
            for (file, scope) in &self.scopes {
                for (path, module) in &scope.modules {
                    let Declared::File(target) = module else {
                        continue;
                    };
                    let mut inline: Vec<String> =
                        path.split("::").map(str::to_owned).collect();
                    inline.pop();
                    if inline.is_empty() == nested {
                        continue;
                    }
                    let parent = Module {
                        file: file.clone(),
                        inline,
                    };
                    if let Some(target) = self.mounted_file(&parent, target) {
                        found.push((target, parent));
                    }
                }
            }
            for (target, parent) in found {
                self.mounts.entry(target).or_default().push(parent);
            }
        }
    }

    /// The folder for the files of a module's children.
    fn child_dir(&self, module: &Module) -> Option<String> {
        let (dir, name) = split_file(&module.file);
        let stem = name.strip_suffix(".rs")?;
        let owns_folder = matches!(stem, "mod" | "lib" | "main")
            || self.mounts.contains_key(&module.file)
            // A test program or an extra binary is a crate root of its own.
            || self.parents(&Module { file: module.file.clone(), inline: Vec::new() }).is_empty();
        let base = if owns_folder {
            dir.to_owned()
        } else {
            join(dir, stem)?
        };
        join(&base, &module.inline.join("/"))
    }

    /// The file of `#[path = "target"]` in `module`. At the top of a file the path
    /// starts at the file's folder, and in an inline module at that module's folder.
    fn mounted_file(&self, module: &Module, target: &str) -> Option<String> {
        let dir = if module.inline.is_empty() {
            split_file(&module.file).0.to_owned()
        } else {
            self.child_dir(module)?
        };
        join(&dir, target)
    }

    /// The module `name` in `module`. `None` when no file or more than one fits.
    fn child(&self, module: &Module, name: &str) -> Option<Module> {
        let mut path = module.inline.clone();
        path.push(name.to_owned());
        let scope = self.scopes.get(&module.file)?;
        let file = match scope.modules.get(&path.join("::")) {
            Some(Declared::Open) => return None,
            Some(Declared::Inline) => {
                let mut inner = module.clone();
                inner.inline.push(name.to_owned());
                return Some(inner);
            }
            Some(Declared::File(target)) => self
                .mounted_file(module, target)
                .filter(|file| self.files.contains(file))?,
            Some(Declared::Named) | None => {
                let dir = self.child_dir(module)?;
                let mut fits = [format!("{name}.rs"), format!("{name}/mod.rs")]
                    .into_iter()
                    .filter_map(|path| join(&dir, &path))
                    .filter(|file| self.files.contains(file));
                let file = fits.next()?;
                if fits.next().is_some() {
                    return None;
                }
                file
            }
        };
        Some(Module {
            file,
            inline: Vec::new(),
        })
    }

    /// The modules around `module`, as `super` names them. There are none around a
    /// crate root, and several when files mount `module` twice or when `lib.rs` and
    /// `main.rs` are side by side.
    fn parents(&self, module: &Module) -> Vec<Module> {
        if !module.inline.is_empty() {
            let mut outer = module.clone();
            outer.inline.pop();
            return vec![outer];
        }
        if let Some(mounts) = self.mounts.get(&module.file) {
            return mounts.clone();
        }
        let (dir, name) = split_file(&module.file);
        let dir = match name {
            "lib.rs" | "main.rs" => return Vec::new(),
            "mod.rs" => split_file(dir).0,
            _ => dir,
        };
        let (above, folder) = split_file(dir);
        ["mod.rs", "lib.rs", "main.rs"]
            .into_iter()
            .filter_map(|name| join(dir, name))
            .chain(join(above, &format!("{folder}.rs")))
            .filter(|file| *file != module.file && self.files.contains(file))
            .map(|file| Module {
                file,
                inline: Vec::new(),
            })
            .collect()
    }

    /// Every module that an import in `file` can start from. The place of an import
    /// is not stored, so it can also be in an inline module.
    fn starts(&self, file: &str) -> Vec<Module> {
        let top = Module {
            file: file.to_owned(),
            inline: Vec::new(),
        };
        let inner = self.scopes.get(file).into_iter().flat_map(|scope| {
            scope
                .modules
                .iter()
                .filter(|(_, module)| **module == Declared::Inline)
                .map(|(path, _)| Module {
                    file: file.to_owned(),
                    inline: path.split("::").map(str::to_owned).collect(),
                })
        });
        std::iter::once(top).chain(inner).collect()
    }

    fn step(
        from: Vec<Module>,
        next: impl Fn(&Module) -> Vec<Module>,
    ) -> Vec<Module> {
        let mut found: Vec<Module> = from.iter().flat_map(next).collect();
        found.sort_unstable();
        found.dedup();
        found
    }

    fn roots(&self, file: &str) -> Vec<Module> {
        let mut open = vec![Module {
            file: file.to_owned(),
            inline: Vec::new(),
        }];
        let mut seen = HashSet::new();
        let mut roots = Vec::new();
        while let Some(module) = open.pop() {
            if !seen.insert(module.clone()) {
                continue;
            }
            let parents = self.parents(&module);
            // A `mod.rs` without a module around it is no root: `tests/kit/mod.rs`.
            if parents.is_empty() && split_file(&module.file).1 != "mod.rs" {
                roots.push(module);
            }
            open.extend(parents);
        }
        roots
    }

    /// The module that `crate::path`, or `path` after `supers` times `super::`, names
    /// in `file`. `None` when it cannot be followed or can mean several modules.
    pub(crate) fn resolve(
        &self,
        file: &str,
        from_crate: bool,
        supers: usize,
        path: &[&str],
    ) -> Option<Module> {
        let mut found = if from_crate {
            self.roots(file)
        } else {
            self.starts(file)
        };
        for _ in 0..supers {
            found = Self::step(found, |module| self.parents(module));
        }
        for name in path {
            found = Self::step(found, |module| {
                self.child(module, name).into_iter().collect()
            });
        }
        let module = found.pop()?;
        found.is_empty().then_some(module)
    }

    /// The file of the type that the alias `name` in `file` stands for, when it has the
    /// same name. An alias can lead to another one.
    fn alias(&self, file: &str, name: &str) -> Option<String> {
        const MAX_ALIASES: usize = 4;
        let mut at = file.to_owned();
        for _ in 0..MAX_ALIASES {
            let Some(target) = self
                .scopes
                .get(&at)
                .and_then(|scope| scope.aliases.get(name))
            else {
                return (at != file).then_some(at);
            };
            let mut path: Vec<&str> = target.split("::").collect();
            if path.pop() != Some(name) || path.is_empty() {
                return None;
            }
            let from_crate = path[0] == "crate";
            let supers = path.iter().filter(|part| **part == "super").count();
            path.retain(|part| !matches!(*part, "crate" | "self" | "super"));
            let module = self.resolve(&at, from_crate, supers, &path)?;
            if !module.inline.is_empty() {
                return None;
            }
            at = module.file;
        }
        None
    }
}

/// # Safety
/// `text` is null or a live C string.
unsafe fn text<'a>(text: *const c_char) -> Option<&'a str> {
    if text.is_null() {
        return None;
    }
    // SAFETY: The caller lends a live C string.
    unsafe { CStr::from_ptr(text) }.to_str().ok()
}

#[unsafe(no_mangle)]
extern "C" fn mori_rust_modules_new() -> *mut ModuleTree {
    Box::into_raw(Box::default())
}

/// # Safety
/// `tree` is null or comes from `mori_rust_modules_new`, and is not used again.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_rust_modules_free(tree: *mut ModuleTree) {
    if !tree.is_null() {
        // SAFETY: The caller gives the tree back.
        drop(unsafe { Box::from_raw(tree) });
    }
}

/// # Safety
/// `tree` is live and used by one thread. `file` and `scope` are C strings, and `scope`
/// can be null.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_rust_modules_add(
    tree: &mut ModuleTree,
    file: *const c_char,
    scope: *const c_char,
) {
    // SAFETY: The caller lends both strings for this call.
    let (file, scope) = unsafe { (text(file), text(scope)) };
    if let Some(file) = file {
        tree.add(file, scope);
    }
}

/// Call this once, after the last file and before the first search.
#[unsafe(no_mangle)]
extern "C" fn mori_rust_modules_link(tree: &mut ModuleTree) {
    tree.link();
}

/// Whether a new version of a file, given by its scope, keeps where its `#[path]`
/// modules and its type aliases lead.
///
/// # Safety
/// Both are null or live C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_rust_modules_lead_alike(
    before: *const c_char,
    after: *const c_char,
) -> bool {
    // SAFETY: The caller lends both strings for this call.
    let (before, after) = unsafe { (text(before), text(after)) };
    let read = |scope: Option<&str>| scope.and_then(Scope::parse);
    match (read(before), read(after)) {
        (None, None) => true,
        (before, after) => after
            .unwrap_or_default()
            .leads_alike(&before.unwrap_or_default()),
    }
}

/// Write `path` to `out` as a C string, if it fits.
///
/// # Safety
/// `out` has room for `out_len` bytes.
unsafe fn write_out(path: &str, out: *mut c_char, out_len: usize) -> bool {
    if path.len() >= out_len {
        return false;
    }
    // SAFETY: `out` has room for the path and its end.
    unsafe {
        std::ptr::copy_nonoverlapping(path.as_ptr().cast(), out, path.len());
        out.add(path.len()).write(0);
    }
    true
}

/// Write the file of the type that the alias `name` in `file` stands for to `out`.
/// False when `name` is no alias there, or leads elsewhere or to another name.
///
/// # Safety
/// The strings are live, and `out` has room for `out_len` bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_rust_modules_alias(
    tree: &ModuleTree,
    file: *const c_char,
    name: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> bool {
    // SAFETY: The caller lends the strings and the buffer for this call.
    unsafe {
        let (Some(file), Some(name)) = (text(file), text(name)) else {
            return false;
        };
        tree.alias(file, name)
            .is_some_and(|path| write_out(&path, out, out_len))
    }
}

/// Matches `cbm_rust_module_t`.
#[repr(C)]
#[derive(Debug, PartialEq, Eq)]
enum Found {
    Nothing = 0,
    File = 1,
    Inline = 2,
}

/// Write the file of the module that an import in `file` names to `out`. `path` has its
/// modules with dots, after `crate`, `self` and `super`.
///
/// # Safety
/// The strings are live, `path` has `path_len` bytes and `out` room for `out_len`.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_rust_modules_find(
    tree: &ModuleTree,
    file: *const c_char,
    from_crate: bool,
    supers: usize,
    path: *const c_char,
    path_len: usize,
    out: *mut c_char,
    out_len: usize,
) -> Found {
    // SAFETY: The caller lends the strings for this call.
    let (file, path) = unsafe {
        (
            text(file),
            std::str::from_utf8(std::slice::from_raw_parts(
                path.cast(),
                path_len,
            )),
        )
    };
    let (Some(file), Ok(path)) = (file, path) else {
        return Found::Nothing;
    };
    let names: Vec<&str> =
        path.split('.').filter(|name| !name.is_empty()).collect();
    let Some(module) = tree.resolve(file, from_crate, supers, &names) else {
        return Found::Nothing;
    };
    // SAFETY: The caller lends the buffer for this call.
    if !unsafe { write_out(&module.file, out, out_len) } {
        return Found::Nothing;
    }
    if module.inline.is_empty() {
        Found::File
    } else {
        Found::Inline
    }
}

#[cfg(test)]
mod tests {
    use super::{Declared, Module, ModuleTree, Scope};

    /// The scope of `req=far/real_req.rs|types{}|types::deep=kept.rs|os?`,
    /// where `use state=super::state` is an import and `type State=state::State` an alias.
    pub(super) fn scope(rows: &str) -> String {
        let mut text = "rs1\n".to_owned();
        let mut ids = vec![String::new()];
        for row in rows.split('|').filter(|row| !row.is_empty()) {
            if let Some((name, path)) =
                row.strip_prefix("use ").and_then(|row| row.split_once('='))
            {
                text += &format!("U\t0\t-\tb\t{name}\t{path}\n");
                continue;
            }
            if let Some((name, path)) = row
                .strip_prefix("type ")
                .and_then(|row| row.split_once('='))
            {
                text += &format!("T\t0\t0\t0\tp\tA\t{name}\tT=\t{path}\n");
                continue;
            }
            let (path, file) = row.split_once('=').unwrap_or((row, "-"));
            let (outer, name) = path.rsplit_once("::").unwrap_or(("", path));
            let parent = ids.iter().position(|id| id == outer).unwrap();
            if let Some(name) = name.strip_suffix("{}") {
                text +=
                    &format!("N\t{}\t{parent}\t0\t0\t-\t{name}\n", ids.len());
                ids.push(path.strip_suffix("{}").unwrap().to_owned());
            } else if let Some(name) = name.strip_suffix('?') {
                text += &format!("D\t{parent}\t-c\t{name}\t-\n");
            } else {
                text += &format!("D\t{parent}\t-\t{name}\t{file}\n");
            }
        }
        text
    }

    fn at(file: &str, inline: &[&str]) -> Module {
        Module {
            file: file.to_owned(),
            inline: inline.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    fn walk(tree: &ModuleTree, start: &str, path: &str) -> Option<Module> {
        path.split("::")
            .try_fold(at(start, &[]), |module, name| tree.child(&module, name))
    }

    #[test]
    fn follows_names_mounts_and_inline_modules() {
        let tree = ModuleTree::new([
            (
                "app/src/lib.rs",
                Some("req=far/real_req.rs|types{}|types::deep=kept.rs|os?"),
            ),
            ("app/src/far/real_req.rs", None),
            ("app/src/far/part.rs", None),
            ("app/src/mail/mod.rs", None),
            ("app/src/mail/req.rs", None),
            ("app/src/types/kept.rs", None),
            ("app/src/unix.rs", None),
            ("app/src/ship.rs", Some("parcel_log=ship_parcel_log.rs")),
            (
                "app/src/ship_parcel_log.rs",
                Some("writer=ship_parcel_log_write.rs"),
            ),
            ("app/src/ship_parcel_log_write.rs", None),
            ("app/src/ship/crate_box.rs", None),
            ("app/src/two.rs", None),
            ("app/src/two/mod.rs", None),
        ]);
        let cases = [
            ("req", Some(at("app/src/far/real_req.rs", &[]))),
            // A mounted file looks for its modules in its own folder.
            ("req::part", Some(at("app/src/far/part.rs", &[]))),
            ("mail::req", Some(at("app/src/mail/req.rs", &[]))),
            ("types", Some(at("app/src/lib.rs", &["types"]))),
            ("types::deep", Some(at("app/src/types/kept.rs", &[]))),
            (
                "ship::parcel_log::writer",
                Some(at("app/src/ship_parcel_log_write.rs", &[])),
            ),
            (
                "ship::crate_box",
                Some(at("app/src/ship/crate_box.rs", &[])),
            ),
            ("os", None),
            ("two", None),
            ("gone", None),
        ];
        for (path, want) in cases {
            assert_eq!(walk(&tree, "app/src/lib.rs", path), want, "{path}");
        }
    }

    #[test]
    fn finds_the_module_around() {
        let tree = ModuleTree::new([
            ("src/lib.rs", Some("a{}|a::b=b.rs|both=shared.rs")),
            ("src/a/b.rs", None),
            ("src/shared.rs", None),
            ("src/mail/mod.rs", Some("both=../shared.rs")),
            ("src/mail/req.rs", None),
            ("src/ship.rs", Some("log=ship_log.rs")),
            ("src/ship_log.rs", None),
            ("src/ship/part.rs", None),
            ("bin/src/lib.rs", None),
            ("bin/src/main.rs", None),
            ("bin/src/tool.rs", None),
        ]);
        let cases = [
            (at("src/lib.rs", &[]), vec![]),
            (at("src/lib.rs", &["a"]), vec![at("src/lib.rs", &[])]),
            (at("src/a/b.rs", &[]), vec![at("src/lib.rs", &["a"])]),
            (at("src/mail/req.rs", &[]), vec![at("src/mail/mod.rs", &[])]),
            (at("src/mail/mod.rs", &[]), vec![at("src/lib.rs", &[])]),
            (at("src/ship_log.rs", &[]), vec![at("src/ship.rs", &[])]),
            (at("src/ship/part.rs", &[]), vec![at("src/ship.rs", &[])]),
            (
                at("src/shared.rs", &[]),
                vec![at("src/lib.rs", &[]), at("src/mail/mod.rs", &[])],
            ),
            (
                at("bin/src/tool.rs", &[]),
                vec![at("bin/src/lib.rs", &[]), at("bin/src/main.rs", &[])],
            ),
        ];
        for (module, want) in cases {
            let mut found = tree.parents(&module);
            found.sort_unstable();
            assert_eq!(found, want, "{module:?}");
        }
    }

    #[test]
    fn follows_an_import_from_its_file() {
        let tree = ModuleTree::new([
            ("app/src/lib.rs", Some("req=far/real_req.rs")),
            ("app/src/main.rs", None),
            ("app/src/far/real_req.rs", None),
            ("app/src/mail/mod.rs", None),
            ("app/src/mail/req.rs", Some("tests{}")),
            ("app/src/mail/kit.rs", None),
            ("app/src/kit.rs", None),
            ("app/tests/run.rs", None),
            ("app/tests/kit/mod.rs", None),
        ]);
        let file = |name: &str| Some(at(name, &[]));
        /// File, from the crate root, `super` count, modules, result.
        type Case<'a> = (&'a str, bool, usize, &'a [&'a str], Option<Module>);
        let cases: [Case<'_>; 10] = [
            // `main.rs` has no such module, so `lib.rs` decides.
            (
                "app/src/mail/kit.rs",
                true,
                0,
                &["req"],
                file("app/src/far/real_req.rs"),
            ),
            (
                "app/src/mail/kit.rs",
                true,
                0,
                &["mail", "req"],
                file("app/src/mail/req.rs"),
            ),
            (
                "app/src/mail/kit.rs",
                false,
                1,
                &["req"],
                file("app/src/mail/req.rs"),
            ),
            (
                "app/src/mail/kit.rs",
                false,
                2,
                &["kit"],
                file("app/src/kit.rs"),
            ),
            (
                "app/src/mail/mod.rs",
                false,
                0,
                &["kit"],
                file("app/src/mail/kit.rs"),
            ),
            (
                "app/src/far/real_req.rs",
                false,
                1,
                &["mail"],
                file("app/src/mail/mod.rs"),
            ),
            // From `mod tests`, `super::super` is `mail`, and from the top the root.
            ("app/src/mail/req.rs", false, 2, &["kit"], None),
            (
                "app/tests/run.rs",
                true,
                0,
                &["kit"],
                file("app/tests/kit/mod.rs"),
            ),
            ("app/tests/kit/mod.rs", true, 0, &["run"], None),
            ("app/src/kit.rs", true, 0, &["gone"], None),
        ];
        for (name, from_crate, supers, path, want) in cases {
            assert_eq!(
                tree.resolve(name, from_crate, supers, path),
                want,
                "{name} {supers} {path:?}"
            );
        }
    }

    #[test]
    fn notices_where_names_lead() {
        let same = |a: &str, b: &str| {
            let read = |rows: &str| Scope::parse(&scope(rows)).unwrap();
            read(b).leads_alike(&read(a))
        };
        assert!(same("a=x.rs|tests{}", "b{}|a=x.rs|plain"));
        assert!(!same("a=x.rs", "a=y.rs"));
        assert!(!same("a=x.rs", ""));
        assert!(!same("a?", "tests{}"));
        assert!(same("", "type State=state::State"));
        assert!(!same("type State=a::State", "type State=b::State"));
        assert!(!same(
            "use state=super::a|type State=state::State",
            "use state=super::b|type State=state::State"
        ));
    }

    #[test]
    fn tells_the_visibility_from_an_unclear_path() {
        for (flags, declared) in [
            ("-", Declared::File("a.rs".to_owned())),
            ("p", Declared::File("a.rs".to_owned())),
            ("c", Declared::File("a.rs".to_owned())),
            ("ct", Declared::File("a.rs".to_owned())),
            ("cc", Declared::Open),
            ("-tc", Declared::Open),
        ] {
            let text = format!("rs1\nD\t0\t{flags}\tm\ta.rs\n");
            let scope = Scope::parse(&text).unwrap();
            assert_eq!(scope.modules["m"], declared, "{flags}");
        }
    }

    #[test]
    fn follows_type_aliases() {
        let tree = ModuleTree::new([
            ("src/lib.rs", Some("app|state|dep|two=far/two.rs")),
            (
                "src/app/mod.rs",
                Some(
                    "server|state|use state=super::state|type Twice=crate::app::server::State",
                ),
            ),
            (
                "src/app/server.rs",
                Some(
                    "use state=super::state::{self}|use state=super::state|\
                     type State=state::State|type Far=crate::two::Far|\
                     type Conn=dep::Conn|type Other=crate::two::Far|type Loop=self::Loop",
                ),
            ),
            ("src/app/state.rs", None),
            ("src/app/plain.rs", Some("type State=super::server::State")),
            ("src/far/two.rs", Some("type Far=super::far_type::Far")),
            ("src/far_type.rs", None),
            ("src/state.rs", None),
        ]);
        // `state` is imported from two places, so it is not clear which one counts.
        assert_eq!(tree.alias("src/app/server.rs", "State"), None);
        let found = |name| tree.alias("src/app/server.rs", name);
        // An alias of an alias.
        assert_eq!(found("Far").as_deref(), Some("src/far_type.rs"));
        for name in ["Conn", "Other", "Loop", "Missing"] {
            assert_eq!(found(name), None, "{name}");
        }
        let tree = ModuleTree::new([
            ("src/app/mod.rs", None),
            (
                "src/app/server.rs",
                Some("use state=super::state|type State=state::State"),
            ),
            ("src/app/state.rs", None),
            ("src/app/plain.rs", Some("type State=super::server::State")),
            ("src/lib.rs", None),
        ]);
        for file in ["src/app/server.rs", "src/app/plain.rs"] {
            assert_eq!(
                tree.alias(file, "State").as_deref(),
                Some("src/app/state.rs")
            );
        }
    }

    #[test]
    fn a_path_cannot_leave_the_repository() {
        let tree = ModuleTree::new([
            ("lib.rs", Some("up=../x.rs|root=/x.rs")),
            ("x.rs", None),
        ]);
        assert_eq!(walk(&tree, "lib.rs", "up"), None);
        assert_eq!(walk(&tree, "lib.rs", "root"), None);
    }
}
