//! The files behind the modules and type aliases of a Rust crate, from the scope that
//! `doclink_rs.c` stores for each file. Its records `N` (inline module), `D` (`mod name;`),
//! `U` (import) and `T` (item) are described there.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char};
use std::sync::{Mutex, PoisonError};

/// A module: the file that holds it, and its inline modules in that file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Module {
    pub(crate) file: String,
    pub(crate) inline: Vec<String>,
}

impl Module {
    /// The inline module `inline` of `file`, such as `outer::inner`.
    fn new(file: &str, inline: &str) -> Self {
        Self {
            file: file.to_owned(),
            inline: inline
                .split("::")
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    /// The path of `name` inside the file.
    fn path_of(&self, name: &str) -> String {
        let mut path = self.inline.clone();
        path.push(name.to_owned());
        path.join("::")
    }
}

/// How many imports to follow for the modules of one path, in case they form a circle.
const MAX_LINKS: usize = 8;

/// How deep one search for a type may go, to protect the stack.
const MAX_DEPTH: usize = 64;

/// The file and the own name of a type.
type Home = (String, String);

/// One search for a type. It looks into each module once: glob imports often form
/// circles, as when a module has `pub use part::*` and `part` has `use super::*`.
#[derive(Default)]
struct Search {
    known: HashMap<(Module, String), Option<Home>>,
    depth: usize,
    /// How many paths were followed.
    steps: usize,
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
    /// The types, by the path inside the file. A type alias is one too.
    types: HashSet<String>,
    /// The ones of `types` that are traits.
    traits: HashSet<String>,
    /// The visibility of each type in `types` that is not `pub`: `-` when only its module
    /// and the modules in it can name it, and `c`, `s` or `i` for `pub(crate)` and the like.
    hidden: HashMap<String, char>,
    /// What an import or a type alias stands for, by its path inside the file. It can
    /// have several targets, as under two `cfg`.
    links: HashMap<String, Vec<String>>,
    /// The paths of the glob imports in each module of the file.
    globs: HashMap<String, Vec<String>>,
    /// The `impl` blocks: the inline module, and the type as it is written there.
    impls: Vec<(String, String)>,
}

/// The name that other crates use for the library of a `Cargo.toml`, and the path of its
/// root in the package. `None` when it has no library name that is written there.
fn library(manifest: &str) -> Option<(String, &str)> {
    let mut lines = manifest.lines();
    if (lines.next(), lines.next()) != (Some("rs1"), Some("C")) {
        return None;
    }
    let (mut package, mut name, mut root) = (None, None, "src/lib.rs");
    for line in lines {
        match line.split('\t').collect::<Vec<_>>()[..] {
            ["K", "package", "name", value] => package = Some(value),
            ["K", "lib", "name", value] => name = Some(value),
            ["K", "lib", "path", value] => root = value,
            _ => {}
        }
    }
    let name = name.or(package).filter(|name| *name != "?")?;
    Some((name.replace('-', "_"), root))
}

/// The crates that the library of a `Cargo.toml` depends on, by the names that code uses.
fn dependencies(manifest: &str) -> Vec<String> {
    let mut names: Vec<String> = manifest
        .lines()
        .filter_map(|line| {
            let mut fields = line.strip_prefix("X\td\t")?.split('\t');
            Some(fields.next()?.replace('-', "_"))
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names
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
                ["U", module, _, kind, local, path] => {
                    // `::kit` is the crate `kit`.
                    let path = path.trim_start_matches("::");
                    if kind == "g" {
                        if let Some(module) = inline.get(module) {
                            let globs =
                                scope.globs.entry(module.clone()).or_default();
                            globs.push(path.to_owned());
                        }
                    } else if let (Some(at), "b" | "s" | "x") =
                        (nested(&inline, module, local), kind)
                    {
                        scope.link(at, path);
                    }
                }
                ["I", module, _, _, path, _] => {
                    if let Some(module) = inline.get(module) {
                        scope.impls.push((module.clone(), path.to_owned()));
                    }
                }
                ["T", module, _, _, flags, kind, name, _, target] => {
                    let Some(at) = nested(&inline, module, name) else {
                        continue;
                    };
                    if kind == "A" && target != "-" {
                        scope.link(at.clone(), target);
                    }
                    if matches!(kind, "S" | "E" | "U" | "R" | "A") {
                        if let Some(flag) =
                            flags.chars().next().filter(|flag| *flag != 'p')
                        {
                            scope.hidden.insert(at.clone(), flag);
                        }
                        if kind == "R" {
                            scope.traits.insert(at.clone());
                        }
                        scope.types.insert(at);
                    }
                }
                _ => {}
            }
        }
        Some(scope)
    }

    fn link(&mut self, at: String, target: &str) {
        let targets = self.links.entry(at).or_default();
        if !targets.iter().any(|known| known == target) {
            targets.push(target.to_owned());
        }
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
}

/// Whether the file of a module depends on the build. The first flag is the visibility,
/// where `c` stands for `pub(crate)`.
fn unclear(flags: &str) -> bool {
    flags.chars().skip(1).any(|flag| flag == 'c')
}

/// The only thing that is found, even if it is found more than once.
fn only<T: PartialEq>(mut found: impl Iterator<Item = T>) -> Option<T> {
    let first = found.next()?;
    found.all(|next| next == first).then_some(first)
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
    /// The root files of the libraries with each name.
    crates: HashMap<String, Vec<String>>,
    /// The names of the crates that the library with each root file depends on.
    needs: HashMap<String, Vec<String>>,
    /// Each type, as its file and its path inside the file, by its own name.
    types: HashMap<String, Vec<(String, String)>>,
    /// The types found so far, because many files import the same ones.
    answers: Mutex<HashMap<(Module, String), Option<Home>>>,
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
        if let Some((name, root)) = scope.and_then(library) {
            if let Some(root) = join(split_file(file).0, root) {
                let needs = scope.map(dependencies).unwrap_or_default();
                self.needs.insert(root.clone(), needs);
                self.crates.entry(name).or_default().push(root);
            }
        } else if let Some(scope) = scope.and_then(Scope::parse) {
            self.scopes.insert(file.to_owned(), scope);
        }
    }

    /// Find the mounts once every file is added.
    pub(crate) fn link(&mut self) {
        for (file, scope) in &self.scopes {
            for path in &scope.types {
                let name = path.rsplit("::").next().unwrap_or(path);
                let same = self.types.entry(name.to_owned()).or_default();
                same.push((file.clone(), path.clone()));
            }
        }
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
        let scope = self.scopes.get(&module.file)?;
        let file = match scope.modules.get(&module.path_of(name)) {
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
                let name = name.strip_prefix("r#").unwrap_or(name);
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
                self.member(module, name, MAX_LINKS).into_iter().collect()
            });
        }
        let module = found.pop()?;
        found.is_empty().then_some(module)
    }

    /// Whether a file of both trees has other modules around it than `before`.
    pub(crate) fn moved(&self, before: &Self) -> bool {
        self.files.intersection(&before.files).any(|file| {
            let around = |tree: &Self| {
                let mut parents = tree.parents(&Module {
                    file: file.clone(),
                    inline: Vec::new(),
                });
                parents.sort_unstable();
                parents
            };
            around(self) != around(before)
        })
    }

    /// The module that `name` means in `module`: a child, or an import.
    fn member(
        &self,
        module: &Module,
        name: &str,
        links: usize,
    ) -> Option<Module> {
        let scope = self.scopes.get(&module.file)?;
        let at = module.path_of(name);
        let paths = scope.links.get(&at);
        // A file that no `mod` declares is no child when an import has its name: in
        // `tests/mpsc.rs`, `use futures::channel::mpsc;` does not mean the file itself.
        if (paths.is_none() || scope.modules.contains_key(&at))
            && let Some(child) = self.child(module, name)
        {
            return Some(child);
        }
        if let Some(paths) = paths {
            // Several targets in each step of a circle would take long.
            let links = if paths.len() > 1 { links.min(2) } else { links };
            return only(paths.iter().filter_map(|path| {
                let path: Vec<&str> = path.split("::").collect();
                self.walk(module, &path, links)
            }));
        }
        if links == 0 {
            return None;
        }
        // One level is enough here: many globs that lead to each other would take long.
        let globs = scope.globs.get(&module.inline.join("::"))?;
        only(globs.iter().filter_map(|path| {
            let path: Vec<&str> = path.split("::").collect();
            self.child(&self.walk(module, &path, 1)?, name)
        }))
    }

    /// The module that `path` means when it is written in `module`.
    fn walk(
        &self,
        module: &Module,
        path: &[&str],
        links: usize,
    ) -> Option<Module> {
        let links = links.checked_sub(1)?;
        let mut found = vec![module.clone()];
        for (at, name) in path.iter().enumerate() {
            found = match *name {
                "crate" if at == 0 => self.roots(&module.file),
                "self" => found,
                "super" => Self::step(found, |module| self.parents(module)),
                name if at == 0 => self
                    .member(module, name, links)
                    .or_else(|| self.other_crate(name))
                    .into_iter()
                    .collect(),
                name => Self::step(found, |module| {
                    self.member(module, name, links).into_iter().collect()
                }),
            };
        }
        let module = found.pop()?;
        found.is_empty().then_some(module)
    }

    /// The root module of the library `name`, when the project has one of that name.
    fn other_crate(&self, name: &str) -> Option<Module> {
        let [root] = &self.crates.get(name)?[..] else {
            return None;
        };
        self.files.contains(root).then(|| Module {
            file: root.clone(),
            inline: Vec::new(),
        })
    }

    /// The type that `path` means when it is written in `module`, or the trait when the
    /// code can only mean a trait there.
    fn written(
        &self,
        module: &Module,
        path: &str,
        is_trait: bool,
    ) -> Option<Home> {
        let path = path.trim_start_matches("::");
        let (modules, name) = path.rsplit_once("::").unwrap_or(("", path));
        let modules: Vec<&str> = modules
            .split("::")
            .filter(|name| !name.is_empty())
            .collect();
        self.walk(module, &modules, MAX_LINKS)
            .and_then(|module| self.home(module, name))
            .or_else(|| self.only_fit(module, path, is_trait, MAX_LINKS))
    }

    /// The only type of the crate that fits `path`, for a path that cannot be followed.
    /// The scopes do not have what a macro call declares, as in
    /// `cfg_sync! { pub use notify::Notify; }`.
    fn only_fit(
        &self,
        module: &Module,
        path: &str,
        is_trait: bool,
        links: usize,
    ) -> Option<Home> {
        let links = links.checked_sub(1)?;
        let (first, rest) = path.split_once("::").unwrap_or((path, ""));
        let scope = self.scopes.get(&module.file)?;
        // `use kit;` only says that `kit` is a crate.
        let targets = scope.links.get(&module.path_of(first));
        if let Some(targets) = targets.filter(|targets| targets[..] != [first]) {
            let targets = targets.iter().filter(|link| *link != path);
            return only(targets.filter_map(|link| {
                if rest.is_empty() {
                    self.only_fit(module, link, is_trait, links)
                } else {
                    self.only_fit(
                        module,
                        &format!("{link}::{rest}"),
                        is_trait,
                        links,
                    )
                }
            }));
        }
        // The import can be in the file around it: `mod tests { use super::*; }`.
        let globs = scope.globs.get(&module.inline.join("::"));
        if let Some(from) = globs.into_iter().flatten().find_map(|glob| {
            let glob: Vec<&str> = glob.split("::").collect();
            let from = self.walk(module, &glob, 1)?;
            let scope = self.scopes.get(&from.file)?;
            scope
                .links
                .contains_key(&from.path_of(first))
                .then_some(from)
        }) {
            return self.only_fit(&from, path, is_trait, links);
        }
        let (modules, name) = rest.rsplit_once("::").unwrap_or(("", rest));
        let modules: Vec<&str> = modules
            .split("::")
            .filter(|name| !name.is_empty())
            .collect();
        let root = match first {
            "crate" => match &self.roots(&module.file)[..] {
                [root] => root.clone(),
                _ => return None,
            },
            _ => self.other_crate(first)?,
        };
        // An import that is there and leads out of the project is an answer too.
        if let Some(at) = self.walk(&root, &modules, MAX_LINKS)
            && let Some(scope) = self.scopes.get(&at.file)
            && scope.links.contains_key(&at.path_of(name))
        {
            return None;
        }
        // A struct can have the name of the trait it implements, as in serde:
        // `impl ser::SerializeMap for SerializeMap` in `private/ser.rs`.
        let is_kind = |file: &str, inner: &str| {
            let scope = self.scopes.get(file);
            !is_trait || scope.is_some_and(|scope| scope.traits.contains(inner))
        };
        let own = self.fits(&root, &modules, name, |file, inner| {
            is_kind(file, inner) && self.can_name(&module.file, file, inner)
        });
        let declared =
            |name: &&str| self.member(&root, name, MAX_LINKS).is_some();
        if !own.is_empty() || modules.first().is_some_and(declared) {
            return <[Home; 1]>::try_from(own).ok().map(|[home]| home);
        }
        // The macro can also hold a `pub use` of another crate, as in serde:
        // `crate_root! { pub use serde_core::{de, ser, Serialize}; }`.
        let needs = self.needs.get(&root.file).into_iter().flatten();
        let fits: Vec<Home> = needs
            .filter_map(|name| self.other_crate(name))
            .flat_map(|root| {
                self.fits(&root, &modules, name, |file, inner| {
                    let scope = self.scopes.get(file);
                    is_kind(file, inner)
                        && scope.is_none_or(|scope| {
                            !scope.hidden.contains_key(inner)
                        })
                })
            })
            .collect();
        <[Home; 1]>::try_from(fits).ok().map(|[home]| home)
    }

    /// The types `name` in the crate of `root` whose place has `modules` in this order.
    fn fits(
        &self,
        root: &Module,
        modules: &[&str],
        name: &str,
        visible: impl Fn(&str, &str) -> bool,
    ) -> Vec<Home> {
        let dir = split_file(&root.file).0;
        let same = self.types.get(name).into_iter().flatten();
        same.filter(|(path, inner)| {
            let Some(file) = path
                .strip_prefix(dir)
                .and_then(|file| file.strip_suffix(".rs"))
            else {
                return false;
            };
            let mut around = file.split('/').chain(inner.split("::"));
            (dir.is_empty() || file.starts_with('/'))
                && modules.iter().all(|name| around.any(|part| part == *name))
                && visible(path, inner)
        })
        .map(|(file, _)| (file.clone(), name.to_owned()))
        .collect()
    }

    /// Whether code in the file `from` can name the type `inner` of `file`. One that is
    /// private is only for the module of `file` and the modules in its folder.
    fn can_name(&self, from: &str, file: &str, inner: &str) -> bool {
        let private = |scope: &Scope| scope.hidden.get(inner) == Some(&'-');
        if from == file || !self.scopes.get(file).is_some_and(private) {
            return true;
        }
        let (dir, name) = split_file(file);
        let folder = match name {
            "mod.rs" | "lib.rs" | "main.rs" => dir,
            _ => file.strip_suffix(".rs").unwrap_or(file),
        };
        from.strip_prefix(folder)
            .is_some_and(|rest| folder.is_empty() || rest.starts_with('/'))
    }

    /// Whether `file` has an `impl` block for the type `home`.
    fn implements(&self, file: &str, home: &Home) -> bool {
        self.scopes.get(file).is_some_and(|scope| {
            scope.impls.iter().any(|(inline, path)| {
                self.written(&Module::new(file, inline), path, false)
                    .as_ref()
                    == Some(home)
            })
        })
    }

    /// Whether only one module of the file has a type of that name. The graph does not
    /// say which module of a file a type is in.
    fn is_alone(&self, (file, name): &Home) -> bool {
        self.scopes.get(file).is_none_or(|scope| {
            let same = scope
                .types
                .iter()
                .filter(|path| path.rsplit("::").next() == Some(name));
            same.count() == 1
        })
    }

    /// The file and the own name of the type that `name` means in `module`, through
    /// `pub use` and type aliases. An alias that leads out of the crate counts as a type.
    fn home(&self, module: Module, name: &str) -> Option<Home> {
        let key = (module, name.to_owned());
        let answers =
            || self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(home) = answers().get(&key) {
            return home.clone();
        }
        let home = self.search(&key.0, name, &mut Search::default());
        answers().insert(key, home.clone());
        home
    }

    fn search(
        &self,
        module: &Module,
        name: &str,
        search: &mut Search,
    ) -> Option<Home> {
        let key = (module.clone(), name.to_owned());
        if let Some(home) = search.known.get(&key) {
            return home.clone();
        }
        if search.depth == MAX_DEPTH {
            return None;
        }
        // Until the answer is known, a circle that leads back here adds nothing.
        search.known.insert(key.clone(), None);
        search.depth += 1;
        let home = self.search_scope(module, name, search);
        search.depth -= 1;
        search.known.insert(key, home.clone());
        home
    }

    /// The type that `path` means when it is written in `module`.
    fn follow(
        &self,
        module: &Module,
        path: &str,
        search: &mut Search,
    ) -> Option<Home> {
        search.steps += 1;
        let (modules, name) = path.rsplit_once("::").unwrap_or(("", path));
        let modules: Vec<&str> = modules
            .split("::")
            .filter(|name| !name.is_empty())
            .collect();
        // `type A = A<u8>` and the like say nothing more.
        if modules.is_empty() && module.path_of(name) == path {
            return None;
        }
        self.search(&self.walk(module, &modules, MAX_LINKS)?, name, search)
    }

    fn search_scope(
        &self,
        module: &Module,
        name: &str,
        search: &mut Search,
    ) -> Option<Home> {
        let scope = self.scopes.get(&module.file)?;
        let at = module.path_of(name);
        let declared = scope.types.contains(&at);
        if let Some(links) = scope.links.get(&at) {
            let home = only(
                links
                    .iter()
                    .filter_map(|path| self.follow(module, path, search)),
            );
            // A derive macro can have the name of a trait that a glob brings.
            let macro_only = || {
                let [link] = &links[..] else {
                    return None;
                };
                let (modules, _) = link.rsplit_once("::")?;
                let modules: Vec<&str> = modules.split("::").collect();
                let from = self.walk(module, &modules, MAX_LINKS)?;
                let scope = self.scopes.get(&from.file)?;
                let known = from.path_of(name);
                (from.inline.is_empty()
                    && !scope.links.contains_key(&known)
                    && !scope.globs.contains_key(""))
                .then_some(())
            };
            if home.is_some() || (!declared && macro_only().is_none()) {
                return home;
            }
        }
        if declared {
            return Some((module.file.clone(), name.to_owned()));
        }
        let mut homes: Vec<_> = scope
            .globs
            .get(&module.inline.join("::"))?
            .iter()
            .filter_map(|path| {
                self.follow(module, &format!("{path}::{name}"), search)
            })
            .collect();
        homes.sort_unstable();
        homes.dedup();
        let home = homes.pop()?;
        homes.is_empty().then_some(home)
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

/// Whether a file of both trees has other modules around it now.
#[unsafe(no_mangle)]
extern "C" fn mori_rust_modules_moved(
    before: &ModuleTree,
    after: &ModuleTree,
) -> bool {
    after.moved(before)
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

/// Write the file of the type `name` that an import in `file` names to `out`. `path` has
/// its modules with dots, after `crate`, `self` and `super`. False when it is not clear,
/// or when the type has another name there.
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
    name: *const c_char,
    out: *mut c_char,
    out_len: usize,
) -> bool {
    // SAFETY: The caller lends the strings for this call.
    let (file, name, path) = unsafe {
        (
            text(file),
            text(name),
            std::str::from_utf8(std::slice::from_raw_parts(
                path.cast(),
                path_len,
            )),
        )
    };
    let (Some(file), Some(name), Ok(path)) = (file, name, path) else {
        return false;
    };
    let names: Vec<&str> =
        path.split('.').filter(|name| !name.is_empty()).collect();
    tree.resolve(file, from_crate, supers, &names)
        .and_then(|module| tree.home(module, name))
        .filter(|home| tree.is_alone(home))
        .is_some_and(|(home, own_name)| {
            // SAFETY: The caller lends the buffer for this call.
            own_name == name && unsafe { write_out(&home, out, out_len) }
        })
}

/// Write the file and the own name of the type that `path` means when it is written in the
/// inline module `module` of `file`, such as `b::Card`. With `is_trait`, the path stands
/// where only a trait can. False when it is not clear.
///
/// # Safety
/// The strings are live, and each buffer has room for `out_len` bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_rust_modules_written(
    tree: &ModuleTree,
    file: *const c_char,
    module: *const c_char,
    path: *const c_char,
    is_trait: bool,
    out_file: *mut c_char,
    out_name: *mut c_char,
    out_len: usize,
) -> bool {
    // SAFETY: The caller lends the strings for this call.
    let (file, module, path) = unsafe { (text(file), text(module), text(path)) };
    let (Some(file), Some(module), Some(path)) = (file, module, path) else {
        return false;
    };
    tree.written(&Module::new(file, module), path, is_trait)
        .is_some_and(|(home, name)| {
            // SAFETY: The caller lends the buffers for this call.
            unsafe {
                write_out(&home, out_file, out_len)
                    && write_out(&name, out_name, out_len)
            }
        })
}

/// Whether `file` has an `impl` block for the type `name` of the file `type_file`.
///
/// # Safety
/// The strings are live.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_rust_modules_implements(
    tree: &ModuleTree,
    file: *const c_char,
    type_file: *const c_char,
    name: *const c_char,
) -> bool {
    // SAFETY: The caller lends the strings for this call.
    let (file, home, name) =
        unsafe { (text(file), text(type_file), text(name)) };
    let (Some(file), Some(home), Some(name)) = (file, home, name) else {
        return false;
    };
    tree.implements(file, &(home.to_owned(), name.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::{Declared, Module, ModuleTree, Scope, Search};

    /// The scope of `req=far/real_req.rs|types{}|types::deep=kept.rs|os?`,
    /// where `use state=super::state` is an import and `type State=state::State` an alias.
    pub(super) fn scope(rows: &str) -> String {
        let mut text = "rs1\n".to_owned();
        let mut ids = vec![String::new()];
        for row in rows.split('|').filter(|row| !row.is_empty()) {
            let id =
                |outer: &str| ids.iter().position(|id| id == outer).unwrap();
            let split = |path: &'_ str| {
                let (outer, name) = path.rsplit_once("::").unwrap_or(("", path));
                (id(outer), name.to_owned())
            };
            if let Some((name, path)) = row
                .strip_prefix("crate ")
                .and_then(|row| row.split_once('='))
            {
                text += &format!("U\t0\t-\tx\t{name}\t{path}\n");
                continue;
            }
            if let Some((name, path)) =
                row.strip_prefix("use ").and_then(|row| row.split_once('='))
            {
                let (module, name) = split(name);
                text += &if name == "*" {
                    format!("U\t{module}\t-\tg\t-\t{path}\n")
                } else {
                    format!("U\t{module}\t-\tb\t{name}\t{path}\n")
                };
                continue;
            }
            // `struct(c) Name` has the visibility `c`, as in `pub(crate)`.
            if let Some((flag, name)) = row
                .strip_prefix("struct ")
                .map(|name| ("p", name))
                .or_else(|| row.strip_prefix("struct(")?.split_once(") "))
            {
                let (module, name) = split(name);
                text +=
                    &format!("T\t{module}\t0\t0\t{flag}\tS\t{name}\tS=\t-\n");
                continue;
            }
            if let Some(name) = row.strip_prefix("trait ") {
                let (module, name) = split(name);
                text += &format!("T\t{module}\t0\t0\tp\tR\t{name}\tI=\t-\n");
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
    fn notices_moved_modules() {
        type Files<'a> = &'a [(&'a str, &'a str)];
        let moved = |old: Files<'_>, new: Files<'_>| {
            let read = |files: Files<'_>| {
                ModuleTree::new(
                    files.iter().map(|(file, rows)| (*file, Some(*rows))),
                )
            };
            read(new).moved(&read(old))
        };
        // A second crate root, with and without a mount.
        let one: Files<'_> =
            &[("src/lib.rs", "req=far/real.rs"), ("src/kit.rs", "")];
        for rows in ["", "req=far/next.rs"] {
            let two: Files<'_> = &[one[0], one[1], ("src/main.rs", rows)];
            assert!(moved(one, two) && moved(two, one), "{rows}");
        }
        // Two files mount `sub/s.rs`, and one of them goes.
        let lib = ("src/lib.rs", "s=sub/s.rs");
        let (sub, outer) =
            (("src/sub/s.rs", ""), ("src/a/mod.rs", "s=../sub/s.rs"));
        assert!(moved(&[lib, sub, outer], &[lib, sub]));
        assert!(moved(&[lib, sub], &[lib, sub, outer]));
        // A new file that mounts only new files, and one that mounts nothing.
        assert!(!moved(
            &[lib, sub],
            &[lib, sub, ("src/n.rs", "m=m_impl.rs"), ("src/m_impl.rs", "")]
        ));
        assert!(!moved(&[lib, sub], &[lib, sub, ("src/n.rs", "")]));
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

    /// Every part imports all of its parent, which re-exports all of every part.
    #[test]
    fn searches_each_module_once() {
        const PARTS: usize = 200;
        let name = |part: usize| format!("src/hub/part{part}.rs");
        let hub: Vec<_> = (0..PARTS)
            .map(|part| format!("part{part}|use *=part{part}"))
            .collect();
        let hub = hub.join("|");
        let names: Vec<_> = (0..PARTS).map(name).collect();
        let last = "use *=super|struct Last|struct Twice";
        let mut files =
            vec![("src/lib.rs", Some("hub")), ("src/hub/mod.rs", Some(&*hub))];
        files.extend(names.iter().enumerate().map(|(part, file)| {
            let rows = match part {
                0 => "use *=super|type Alias=super::Last|struct Twice",
                1 => "use *=super|use Alias=super::part199::Last",
                199 => last,
                _ => "use *=super",
            };
            (&**file, Some(rows))
        }));
        let tree = ModuleTree::new(files);
        let hub = tree.resolve("src/lib.rs", true, 0, &["hub"]).unwrap();
        let last = Some((name(199), "Last".to_owned()));
        // The two routes to `Alias` agree. Two parts declare `Twice`.
        for (wanted, home) in [
            ("Last", last.clone()),
            ("Alias", last),
            ("Twice", None),
            ("Missing", None),
        ] {
            let mut search = Search::default();
            assert_eq!(tree.search(&hub, wanted, &mut search), home, "{wanted}");
            assert!(search.steps <= 4 * PARTS + 4, "{wanted}: {}", search.steps);
            assert_eq!(tree.home(hub.clone(), wanted), home, "{wanted}");
        }
    }

    #[test]
    fn finds_the_file_of_a_type() {
        let tree = ModuleTree::new([
            (
                "src/lib.rs",
                Some("app|far=far/two.rs|front|inl{}|struct inl::Lamp"),
            ),
            (
                "src/app/mod.rs",
                Some(
                    "server|state|next|use Plain=state::Plain|use *=globbed|use *=empty",
                ),
            ),
            (
                "src/app/server.rs",
                Some(
                    "use state=super::state|type State=state::State|\
                     type Far=crate::far::Far|type Conn=dep::Conn|\
                     type Other=crate::far::Far|type Loop=self::Loop|type Bare=Bare",
                ),
            ),
            (
                "src/app/state.rs",
                Some("struct State|struct Plain|struct Two|a{}|struct a::Two"),
            ),
            ("src/app/next.rs", Some("struct State")),
            ("src/app/globbed.rs", Some("struct Glob")),
            ("src/app/empty.rs", None),
            (
                "src/far/two.rs",
                Some("type Far=super::app::server::Real|use Far2=self::Far"),
            ),
            (
                "src/front.rs",
                Some(
                    "use Handle=handle::Handle|use Named=handle::Handle|use Ext=dep::Ext|\
                     use Handle2=self::Again|use Again=self::Handle2|use kit=crate::app|\
                     use Unsure=handle::Handle|use Unsure=crate::app::state::Plain|\
                     prelude{}|use prelude::Plain=crate::app::Plain|use prelude::*=super::handle",
                ),
            ),
            ("src/front/handle.rs", Some("struct Handle")),
        ]);
        let home = |path: &str, name: &str| {
            let path: Vec<&str> = path.split("::").collect();
            let module = tree.resolve("src/lib.rs", true, 0, &path)?;
            tree.home(module, name).filter(|home| tree.is_alone(home))
        };
        let found = [
            // A re-export of a child, by name and by glob.
            ("front", "Handle", "src/front/handle.rs", "Handle"),
            ("app", "Glob", "src/app/globbed.rs", "Glob"),
            ("app", "Plain", "src/app/state.rs", "Plain"),
            // Under another name.
            ("front", "Named", "src/front/handle.rs", "Handle"),
            // An imported module, and two steps from an inline one.
            ("front::kit::state", "State", "src/app/state.rs", "State"),
            ("front::prelude", "Plain", "src/app/state.rs", "Plain"),
            ("front::prelude", "Handle", "src/front/handle.rs", "Handle"),
            ("inl", "Lamp", "src/lib.rs", "Lamp"),
            // Aliases. One that cannot be followed is a type of its own.
            ("app::server", "State", "src/app/state.rs", "State"),
            ("app::server", "Conn", "src/app/server.rs", "Conn"),
            ("app::server", "Loop", "src/app/server.rs", "Loop"),
            ("app::server", "Bare", "src/app/server.rs", "Bare"),
            ("app::server", "Far", "src/far/two.rs", "Far"),
        ];
        for (path, name, file, own) in found {
            let want = Some((file.to_owned(), own.to_owned()));
            assert_eq!(home(path, name), want, "{path}::{name}");
        }
        for (path, name) in [
            ("front", "Ext"),
            ("front", "Handle2"),
            ("front", "Unsure"),
            ("front", "Missing"),
            // Two modules of the file have such a type.
            ("app::state", "Two"),
        ] {
            assert_eq!(home(path, name), None, "{path}::{name}");
        }
    }

    #[test]
    fn finds_the_type_that_a_path_in_the_code_names() {
        let mut tree = ModuleTree::default();
        for (file, rows) in [
            ("app/src/lib.rs", "a|b|ib|use Card=b::Card"),
            ("app/src/a.rs", "struct Card"),
            ("app/src/b.rs", "struct Card|t{}|struct t::Card"),
            (
                "app/src/ib.rs",
                "use b=crate::b|use Card=crate::a::Card|use C2=b::Card|\
                 use Far=my_kit::Card|use Lost=twin::Card|use Out=other::Card|\
                 use Hidden=face::sync::Notify|inner{}|use inner::Card=crate::b::Card|use inner::*=super",
            ),
            ("kit/code/root.rs", "part|use *=part"),
            ("kit/code/part.rs", "struct Card|struct Show"),
            (
                "face/src/lib.rs",
                "use *=my_kit|use Error=std::io::Error|use Show=face_derive::Show",
            ),
            ("face/src/error.rs", "struct Error"),
            ("face/src/sync/notify.rs", "struct Notify|struct Twice"),
            ("face/src/sync/other.rs", "struct Twice"),
            ("face_derive/src/lib.rs", ""),
            ("one/src/lib.rs", "struct Card"),
            ("two/src/lib.rs", "struct Card"),
        ] {
            tree.add(file, Some(&scope(rows)));
        }
        for (file, rows) in [
            (
                "kit/Cargo.toml",
                "K\tpackage\tname\tkit\nK\tlib\tname\tmy-kit\nK\tlib\tpath\tcode/root.rs\n",
            ),
            ("face/Cargo.toml", "K\tpackage\tname\tface\n"),
            ("face_derive/Cargo.toml", "K\tpackage\tname\tface-derive\n"),
            ("one/Cargo.toml", "K\tpackage\tname\ttwin\n"),
            ("two/Cargo.toml", "K\tpackage\tname\ttwin\n"),
            ("Cargo.toml", "W\n"),
        ] {
            tree.add(file, Some(&format!("rs1\nC\n{rows}")));
        }
        tree.link();
        for (inline, path, want) in [
            (&[][..], "Card", Some("app/src/a.rs")),
            (&[], "b::Card", Some("app/src/b.rs")),
            (&[], "crate::b::Card", Some("app/src/b.rs")),
            (&[], "crate::Card", Some("app/src/b.rs")),
            (&[], "super::a::Card", Some("app/src/a.rs")),
            (&[], "C2", Some("app/src/b.rs")),
            (&["inner"], "Card", Some("app/src/b.rs")),
            (&["inner"], "C2", Some("app/src/b.rs")),
            (&["inner"], "Hidden", Some("face/src/sync/notify.rs")),
            // Another crate of the project, through its import and its full path.
            (&[], "Far", Some("kit/code/part.rs")),
            (&[], "my_kit::Card", Some("kit/code/part.rs")),
            // A module that a glob import brings from another crate.
            (&[], "face::part::Card", Some("kit/code/part.rs")),
            // The macro call around `mod sync` and `pub use` is not in the scopes.
            (&[], "face::sync::Notify", Some("face/src/sync/notify.rs")),
            (&[], "Hidden", Some("face/src/sync/notify.rs")),
            (&[], "face::time::Notify", None),
            (&[], "face::sync::Twice", None),
            // This import is known, and it leads out of the project.
            (&[], "face::Error", None),
            // `Show` is a derive macro there, and the glob brings the trait.
            (&[], "face::Show", Some("kit/code/part.rs")),
            // Two libraries have this name, and the project has none with that one.
            (&[], "Lost", None),
            (&[], "Out", None),
            (&[], "kit::Card", None),
            (&[], "String", None),
        ] {
            let home = tree.written(&at("app/src/ib.rs", inline), path, false);
            assert_eq!(
                home.as_ref().map(|(file, _)| file.as_str()),
                want,
                "{inline:?} {path}"
            );
            // `C2`, `Far` and `Hidden` are the names of imports.
            let own = match path.rsplit("::").next() {
                Some("Notify" | "Hidden") => "Notify",
                Some("Show") => "Show",
                _ => "Card",
            };
            assert!(home.is_none_or(|(_, name)| name == own));
        }
    }

    #[test]
    fn a_private_type_is_only_for_the_code_that_can_name_it() {
        let mut tree = ModuleTree::default();
        for (file, rows) in [
            ("face/src/lib.rs", ""),
            ("face/src/far.rs", ""),
            // `a`, `b` and the types are declared in a macro call that is not here.
            ("face/src/sync.rs", ""),
            (
                "face/src/sync/a.rs",
                "struct Crate|struct Super|struct Path|struct Own",
            ),
            (
                "face/src/sync/b.rs",
                "struct(c) Crate|struct(s) Super|struct(i) Path|struct(-) Own|\
                 struct(-) Alone|inner{}",
            ),
            ("face/src/sync/b/part.rs", ""),
            ("face/src/sync/b/again.rs", "use Alone=super::Alone"),
            ("face/src/sync/bb.rs", ""),
            ("app/src/lib.rs", ""),
        ] {
            tree.add(file, Some(&scope(rows)));
        }
        for name in ["face", "app"] {
            let rows = format!("rs1\nC\nK\tpackage\tname\t{name}\n");
            tree.add(&format!("{name}/Cargo.toml"), Some(&rows));
        }
        tree.link();
        let (a, b) = (Some("face/src/sync/a.rs"), Some("face/src/sync/b.rs"));
        for (from, inline, path, want) in [
            // `pub(crate)`, `pub(super)` and `pub(in path)` stay possible, so two fit.
            ("face/src/far.rs", &[][..], "crate::sync::Crate", None),
            ("face/src/far.rs", &[], "crate::sync::Super", None),
            ("face/src/far.rs", &[], "crate::sync::Path", None),
            // Code outside the module cannot mean its private type.
            ("face/src/far.rs", &[], "crate::sync::Own", a),
            ("face/src/sync/bb.rs", &[], "crate::sync::Own", a),
            ("app/src/lib.rs", &[], "face::sync::Own", a),
            ("face/src/far.rs", &[], "crate::sync::Alone", None),
            ("app/src/lib.rs", &[], "face::sync::Alone", None),
            // The modules inside it can.
            ("face/src/sync/b/part.rs", &[], "crate::sync::Own", None),
            ("face/src/sync/b/part.rs", &[], "crate::sync::Alone", b),
            ("face/src/sync/b.rs", &["inner"], "crate::sync::Alone", b),
            // An import of the private type that can be followed.
            ("face/src/sync/b/part.rs", &[], "super::again::Alone", b),
        ] {
            let home = tree.written(&at(from, inline), path, false);
            assert_eq!(
                home.as_ref().map(|(file, _)| file.as_str()),
                want,
                "{from} {inline:?} {path}"
            );
        }
    }

    #[test]
    fn follows_the_import_that_leads_into_the_project() {
        let mut tree = ModuleTree::default();
        for (file, rows) in [
            ("app/src/lib.rs", "a|b|ib"),
            ("app/src/a.rs", "struct Card"),
            ("app/src/b.rs", "struct Card"),
            (
                "app/src/ib.rs",
                "use Show=std::fmt::Show|use Show=crate::a::Card|\
                 use Both=crate::a::Card|use Both=crate::b::Card|\
                 use Same=crate::a::Card|use Same=super::a::Card|\
                 use Out=std::fmt::Show|use Out=core::fmt::Show|\
                 use m=std::sync|use m=crate::b|use two=crate::a|use two=crate::b|\
                 use Hidden=std::Notify|use Hidden=kit::sync::Notify|\
                 use x=y::x|use x=z::x|use y=x::y|use y=z::y|use z=x::z|use z=y::z|\
                 crate k=kit|crate kit=kit|crate std=std",
            ),
            ("kit/src/lib.rs", "struct Card"),
            ("kit/src/sync/notify.rs", "struct Notify"),
        ] {
            tree.add(file, Some(&scope(rows)));
        }
        tree.add("kit/Cargo.toml", Some("rs1\nC\nK\tpackage\tname\tkit\n"));
        tree.link();
        for (path, want) in [
            // Two `cfg` give one name two targets.
            ("Show", Some("app/src/a.rs")),
            ("Both", None),
            ("Same", Some("app/src/a.rs")),
            ("Out", None),
            ("m::Card", Some("app/src/b.rs")),
            ("two::Card", None),
            ("Hidden", Some("kit/src/sync/notify.rs")),
            ("x::y::z::x::y::z::Card", None),
            // `extern crate kit as k;` and `extern crate kit;`
            ("k::Card", Some("kit/src/lib.rs")),
            ("kit::Card", Some("kit/src/lib.rs")),
            ("std::Card", None),
        ] {
            let home = tree.written(&at("app/src/ib.rs", &[]), path, false);
            assert_eq!(
                home.as_ref().map(|(file, _)| file.as_str()),
                want,
                "{path}"
            );
        }
    }

    #[test]
    fn finds_a_module_that_a_macro_brings_from_another_crate() {
        let mut tree = ModuleTree::default();
        for (file, rows) in [
            // `macro! { pub use kit_core::{de, both, near}; pub use kit_more::both; }`
            (
                "kit/src/lib.rs",
                "imp|r#box|here|use kit_core=kit_core|use core2=kit_core|\
                 use core3=::kit_core",
            ),
            // The import has the name of the file itself.
            ("app/tests/de.rs", "use de=kit::core2::de"),
            ("app/tests/it.rs", "use kit=kit"),
            ("kit/src/here.rs", ""),
            ("kit/src/imp.rs", ""),
            ("kit/src/box.rs", "struct Raw"),
            ("kit/src/near/part.rs", "struct Near"),
            ("kit_core/src/lib.rs", "de|both|near|here"),
            ("kit_core/src/here.rs", "struct Here"),
            (
                "kit_core/src/de/mod.rs",
                "struct Visitor|struct(c) Inner|struct(-) Own",
            ),
            ("kit_core/src/both.rs", "struct Two"),
            ("kit_core/src/near.rs", "struct Near"),
            ("kit_more/src/lib.rs", "both"),
            ("kit_more/src/both.rs", "struct Two"),
            ("dev/src/lib.rs", "de"),
            ("dev/src/de.rs", "struct Dev"),
            ("far/src/lib.rs", "de"),
            ("far/src/de.rs", "struct Far"),
            ("app/src/lib.rs", ""),
        ] {
            tree.add(file, Some(&scope(rows)));
        }
        for (name, needs) in [
            (
                "kit",
                "X\td\tkit-core\tpath\t../kit_core\nX\td\tkit-core\tworkspace\ttrue\n\
                 X\td\tkit-more\t-\nX\td\tstrange\t-\nX\tv\tdev\tpath\t../dev\n",
            ),
            ("kit-core", "X\td\tfar\t-\n"),
            ("kit-more", ""),
            ("dev", ""),
            ("far", ""),
            ("app", "X\td\tkit\t-\n"),
        ] {
            let rows = format!("rs1\nC\nK\tpackage\tname\t{name}\n{needs}");
            let dir = name.replace('-', "_");
            tree.add(&format!("{dir}/Cargo.toml"), Some(&rows));
        }
        tree.link();
        let visitor = Some("kit_core/src/de/mod.rs");
        for (from, path, want) in [
            ("kit/src/imp.rs", "crate::de::Visitor", visitor),
            ("app/src/lib.rs", "kit::de::Visitor", visitor),
            // A whole crate that another one re-exports.
            ("app/src/lib.rs", "kit::kit_core::de::Visitor", visitor),
            ("app/tests/de.rs", "de::Visitor", visitor),
            ("app/tests/it.rs", "kit::de::Visitor", visitor),
            // The own crate comes first.
            (
                "kit/src/imp.rs",
                "crate::near::Near",
                Some("kit/src/near/part.rs"),
            ),
            // So does its own module, even if the type is not found in it.
            ("kit/src/imp.rs", "crate::here::Here", None),
            // Two crates fit, or the other crate does not show its type.
            ("kit/src/imp.rs", "crate::both::Two", None),
            ("kit/src/imp.rs", "crate::de::Inner", None),
            ("kit/src/imp.rs", "crate::de::Own", None),
            // `macro! { pub use kit_core::de::Visitor; }`
            ("app/src/lib.rs", "kit::Visitor", visitor),
            ("kit/src/imp.rs", "crate::Visitor", visitor),
            ("kit/src/imp.rs", "Visitor", None),
            ("kit/src/imp.rs", "crate::Two", None),
            // `::` before the name of a crate.
            ("app/src/lib.rs", "::kit::de::Visitor", visitor),
            ("app/src/lib.rs", "kit::core3::de::Visitor", visitor),
            // Only direct dependencies count, and the path must fit.
            ("kit/src/imp.rs", "crate::ser::Visitor", None),
            ("kit/src/imp.rs", "crate::de::Dev", None),
            ("kit/src/imp.rs", "crate::de::Far", None),
            // `mod r#box;` is in `box.rs`.
            (
                "kit/src/imp.rs",
                "crate::r#box::Raw",
                Some("kit/src/box.rs"),
            ),
        ] {
            let home = tree.written(&at(from, &[]), path, false);
            assert_eq!(
                home.as_ref().map(|(file, _)| file.as_str()),
                want,
                "{from} {path}"
            );
        }
    }

    #[test]
    fn takes_only_a_trait_where_the_code_means_one() {
        let mut tree = ModuleTree::default();
        for (file, rows) in [
            // `macro! { pub use kit_core::ser; pub use own::Seal; }`
            ("kit/src/lib.rs", "private|own"),
            ("kit/src/private.rs", "ser"),
            (
                "kit/src/private/ser.rs",
                "content{}|struct content::Map|struct Seq",
            ),
            ("kit/src/own/mark.rs", "trait Seal"),
            ("kit/src/own/wax.rs", "struct Seal"),
            ("kit_core/src/lib.rs", "ser"),
            ("kit_core/src/ser.rs", "trait Map|struct Seq"),
        ] {
            tree.add(file, Some(&scope(rows)));
        }
        for (name, needs) in [("kit", "X\td\tkit_core\t-\n"), ("kit_core", "")] {
            let rows = format!("rs1\nC\nK\tpackage\tname\t{name}\n{needs}");
            tree.add(&format!("{name}/Cargo.toml"), Some(&rows));
        }
        tree.link();
        let (own, core) = ("kit/src/private/ser.rs", "kit_core/src/ser.rs");
        for (path, is_trait, want) in [
            ("crate::ser::Map", true, Some(core)),
            ("crate::ser::Map", false, Some(own)),
            // Both crates have only a struct of that name.
            ("crate::ser::Seq", true, None),
            // A struct beside the trait does not make it unclear.
            ("crate::own::Seal", true, Some("kit/src/own/mark.rs")),
            ("crate::own::Seal", false, None),
        ] {
            let home = tree.written(&at(own, &["content"]), path, is_trait);
            assert_eq!(
                home.as_ref().map(|(file, _)| file.as_str()),
                want,
                "{path} {is_trait}"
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
