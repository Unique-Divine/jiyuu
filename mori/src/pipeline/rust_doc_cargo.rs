//! Cargo and module reachability for Rust intra-doc links.
//!
//! The native resolver supplies repository-relative paths and the existing
//! rs1 scope records. File and module IDs refer to its read-only fact tables.
//! Build scratch data is dropped once the resolved topology has been copied
//! into the native index, before imports or parallel link lookups run.

use std::collections::{HashMap, TryReserveError};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

const NONE: i32 = -1;
const CONFLICT: i32 = -2;
const ROOTS_KEPT: usize = 4;
const PATH_BUF: usize = 1024;
const BESIDE: u8 = 1;
const UNDER_STEM: u8 = 2;
const SOURCE: u8 = 1;
const MANIFEST: u8 = 2;

#[repr(C)]
pub(super) struct FileView {
    pub(super) path: *const c_char,
    pub(super) scope: *const c_char,
    pub(super) kind: u8,
    pub(super) test_path: bool,
    pub(super) first_module: i32,
    pub(super) module_count: i32,
    pub(super) first_decl: i32,
    pub(super) decl_count: i32,
}

#[repr(C)]
pub(super) struct ModuleView {
    pub(super) name: *const c_char,
    pub(super) file: i32,
    pub(super) parent: i32,
    pub(super) path_attr: bool,
    pub(super) cfg_test: bool,
}

#[repr(C)]
pub(super) struct DeclView {
    pub(super) name: *const c_char,
    pub(super) path: *const c_char,
    pub(super) module: i32,
    pub(super) cond_path: bool,
    pub(super) cfg_test: bool,
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct Reach {
    pub(super) root_package: i32,
    pub(super) package: i32,
    pub(super) roots: [i32; ROOTS_KEPT],
    pub(super) count: i32,
    pub(super) overflow: bool,
    pub(super) in_lib: bool,
}

impl Default for Reach {
    fn default() -> Self {
        Self {
            root_package: NONE,
            package: NONE,
            roots: [0; ROOTS_KEPT],
            count: 0,
            overflow: false,
            in_lib: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum DepKind {
    Module = 1,
    External,
    Gap,
}

#[repr(C)]
pub(super) struct DepView {
    pub(super) key: *const u8,
    pub(super) key_len: usize,
    pub(super) kind: DepKind,
    pub(super) module: i32,
}

#[repr(C)]
pub(super) struct Attachment {
    pub(super) child: i32,
    pub(super) decl: i32,
}

#[repr(C)]
pub(crate) struct CargoOps {
    pub(super) file: unsafe extern "C" fn(*const c_void, i32) -> FileView,
    pub(super) module: unsafe extern "C" fn(*const c_void, i32) -> ModuleView,
    pub(super) decl: unsafe extern "C" fn(*const c_void, i32) -> DeclView,
    pub(super) set_reach: unsafe extern "C" fn(*mut c_void, i32, Reach),
    pub(super) set_product: unsafe extern "C" fn(*mut c_void, i32, bool),
    pub(super) set_attachments:
        unsafe extern "C" fn(*mut c_void, *const Attachment, usize),
    pub(super) set_package: unsafe extern "C" fn(
        *mut c_void,
        i32,
        i32,
        bool,
        i32,
        *const u8,
        usize,
        *const DepView,
        usize,
    ),
}

struct Source<'a> {
    path: &'a [u8],
    test_path: bool,
    modules: std::ops::Range<usize>,
    decls: std::ops::Range<usize>,
}

struct Module<'a> {
    name: Option<&'a [u8]>,
    file: usize,
    parent: Option<usize>,
    path_attr: bool,
    cfg_test: bool,
}

struct Decl<'a> {
    name: &'a [u8],
    path: Option<&'a [u8]>,
    module: usize,
    cond_path: bool,
    cfg_test: bool,
}

#[derive(Clone, Copy)]
struct DepRecord<'a> {
    kind: u8,
    name: &'a [u8],
    attr: &'a [u8],
    value: &'a [u8],
    ordinal: usize,
}

#[derive(Default)]
struct Package<'a> {
    dir: &'a [u8],
    name: Option<&'a [u8]>,
    lib_name: Option<&'a [u8]>,
    lib_path: Option<&'a [u8]>,
    build: Option<&'a [u8]>,
    has_package: bool,
    workspace: bool,
    broken: bool,
    no_autobins: bool,
    no_autoexamples: bool,
    no_autotests: bool,
    no_autobenches: bool,
    edition: i32,
    workspace_edition: i32,
    targets: Vec<&'a [u8]>,
    raw_deps: Vec<DepRecord<'a>>,
}

#[derive(Clone, Copy)]
enum Target {
    Lib,
    Bin,
    Example,
    Test,
    Bench,
    Build,
}

impl Package<'_> {
    fn auto_discovers(&self, target: Target) -> bool {
        self.has_package
            && !match target {
                Target::Lib => self.lib_path.is_some(),
                Target::Bin => self.no_autobins,
                Target::Example => self.no_autoexamples,
                Target::Test => self.no_autotests,
                Target::Bench => self.no_autobenches,
                Target::Build => self.build.is_some(),
            }
    }
}

// Match strtol on an edition field, including leading ASCII space and sign.
// Saturation matches the native long width on Unix and Windows.
fn edition(value: &[u8]) -> i32 {
    let start = value
        .iter()
        .position(|&b| !matches!(b, b' ' | b'\t'..=b'\r'))
        .unwrap_or(value.len());
    let value = &value[start..];
    let value = value.strip_prefix(b"+").unwrap_or(value);
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return -2;
    }
    let limit = if cfg!(windows) || cfg!(target_pointer_width = "32") {
        i64::from(i32::MAX)
    } else {
        i64::MAX
    };
    let year = value.iter().fold(0_i64, |year, digit| {
        year.saturating_mul(10)
            .saturating_add(i64::from(digit - b'0'))
            .min(limit)
    });
    if year >= 2015 { year as i32 } else { -2 }
}

fn read_manifest<'a>(
    path: &'a [u8],
    blob: &'a [u8],
) -> Result<Package<'a>, TryReserveError> {
    let mut package = Package {
        dir: parent(path),
        ..Package::default()
    };
    for line in blob.split(|b| *b == b'\n').skip(2) {
        let limit = match line.first() {
            Some(b'K') => 4,
            Some(b'a') => 3,
            _ => 5,
        };
        let mut fields = line.splitn(limit, |b| *b == b'\t').skip(1);
        match line.first() {
            Some(b'K') => {
                let (Some(table), Some(key), Some(value)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                if table == b"package" {
                    package.has_package = true;
                    match key {
                        b"name" => {
                            package.name = (value != b"?").then_some(value)
                        }
                        b"edition" => package.edition = edition(value),
                        b"edition.workspace" => package.edition = -1,
                        b"build" => package.build = Some(value),
                        b"autobins" => package.no_autobins = value == b"false",
                        b"autoexamples" => {
                            package.no_autoexamples = value == b"false"
                        }
                        b"autotests" => package.no_autotests = value == b"false",
                        b"autobenches" => {
                            package.no_autobenches = value == b"false"
                        }
                        _ => {}
                    }
                } else {
                    match (table, key) {
                        (b"lib", b"name") => package.lib_name = Some(value),
                        (b"lib", b"path") => package.lib_path = Some(value),
                        (b"workspace.package", b"edition") => {
                            package.workspace_edition = edition(value)
                        }
                        _ => {}
                    }
                }
            }
            Some(b'a') => {
                if let (Some(b"path"), Some(path)) =
                    (fields.next(), fields.next())
                {
                    package.targets.try_reserve(1)?;
                    package.targets.push(path);
                }
            }
            Some(b'W') => package.workspace = true,
            Some(b'B') => package.broken = true,
            Some(b'X') => {
                if let (Some(kind), Some(name), Some(attr), Some(value)) =
                    (fields.next(), fields.next(), fields.next(), fields.next())
                    && let Some(&kind) = kind.first()
                {
                    package.raw_deps.try_reserve(1)?;
                    package.raw_deps.push(DepRecord {
                        kind,
                        name,
                        attr,
                        value,
                        ordinal: package.raw_deps.len(),
                    });
                }
            }
            _ => {}
        }
    }
    // Keep the lexical record order within each dependency.
    package
        .raw_deps
        .sort_unstable_by_key(|record| (record.name, record.ordinal));
    Ok(package)
}

fn parent(path: &[u8]) -> &[u8] {
    path.iter()
        .rposition(|byte| *byte == b'/')
        .map_or(b"", |slash| &path[..slash])
}

fn ancestors(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::successors(Some(path), |dir| {
        (!dir.is_empty()).then(|| parent(dir))
    })
}

fn reserved<T>(capacity: usize) -> Result<Vec<T>, TryReserveError> {
    let mut items = Vec::new();
    items.try_reserve_exact(capacity)?;
    Ok(items)
}

struct CargoPath {
    bytes: [u8; PATH_BUF],
    len: usize,
}

impl CargoPath {
    fn new() -> Self {
        Self {
            bytes: [0; PATH_BUF],
            len: 0,
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    fn extend(&mut self, suffix: &[u8]) -> Option<()> {
        if suffix.len() >= PATH_BUF - self.len {
            return None;
        }
        let end = self.len + suffix.len();
        self.bytes[self.len..end].copy_from_slice(suffix);
        self.len = end;
        Some(())
    }
}

fn append_path(out: &mut CargoPath, part: &[u8]) -> Option<()> {
    if part.is_empty() {
        return Some(());
    }
    if out.len + part.len() + 2 >= PATH_BUF {
        return None;
    }
    if out.len != 0 {
        out.extend(b"/")?;
    }
    out.extend(part)
}

fn join_path(dir: &[u8], path: &[u8]) -> Option<CargoPath> {
    if path.starts_with(b"/")
        || dir.len() + usize::from(!dir.is_empty()) + path.len() >= PATH_BUF
    {
        return None;
    }
    let mut out = CargoPath::new();
    for part in dir.split(|b| *b == b'/').chain(path.split(|b| *b == b'/')) {
        match part {
            b"" | b"." => {}
            b".." => {
                if out.len == 0 {
                    return None;
                }
                out.len = parent(out.as_slice()).len();
            }
            _ => append_path(&mut out, part)?,
        }
    }
    Some(out)
}

fn crate_name(name: &[u8]) -> Result<Vec<u8>, TryReserveError> {
    let mut bytes = reserved(name.len())?;
    bytes.extend(name.iter().map(|&b| if b == b'-' { b'_' } else { b }));
    Ok(bytes)
}

type PathMap<'a> = HashMap<&'a [u8], usize>;

fn package_at(dirs: &PathMap<'_>, dir: &[u8]) -> Option<usize> {
    dirs.get::<[u8]>(if dir.is_empty() { b"." } else { dir })
        .copied()
}

fn auto_targets(path: &[u8]) -> impl Iterator<Item = (&[u8], Target)> {
    let mut tail = path.rsplitn(5, |byte| *byte == b'/');
    let file = tail.next().unwrap_or(b"");
    let dir = tail.next();
    let grandparent = tail.next();
    let great_grandparent = tail.next();
    let main = file == b"main.rs";
    let before = |levels| (0..levels).fold(parent(path), |dir, _| parent(dir));
    let cargo_dir = |dir: Option<&[u8]>| match dir {
        Some(b"examples") => Some(Target::Example),
        Some(b"tests") => Some(Target::Test),
        Some(b"benches") => Some(Target::Bench),
        _ => None,
    };
    [
        (dir == Some(b"src".as_slice()) && file == b"lib.rs")
            .then(|| (before(1), Target::Lib)),
        (dir == Some(b"src".as_slice()) && main)
            .then(|| (before(1), Target::Bin)),
        (dir == Some(b"bin".as_slice())
            && grandparent == Some(b"src".as_slice()))
        .then(|| (before(2), Target::Bin)),
        (main
            && grandparent == Some(b"bin".as_slice())
            && great_grandparent == Some(b"src".as_slice()))
        .then(|| (before(3), Target::Bin)),
        cargo_dir(dir).map(|target| (before(1), target)),
        cargo_dir(grandparent)
            .filter(|_| main)
            .map(|target| (before(2), target)),
        (file == b"build.rs").then(|| (before(0), Target::Build)),
    ]
    .into_iter()
    .flatten()
}

#[derive(Default)]
struct FileState {
    is_root: bool,
    reach: Reach,
    pending_views: u8,
    views: u8,
    queued: bool,
}

fn mark_root(
    state: &mut FileState,
    source: &Source<'_>,
    package: usize,
    lib: bool,
    lib_root: &mut i32,
) {
    if !state.is_root {
        state.is_root = true;
        state.reach.root_package = package as i32;
    } else if state.reach.root_package != package as i32 {
        state.reach.root_package = CONFLICT;
    }
    if lib && *lib_root == NONE {
        *lib_root = source.modules.start as i32;
    }
}

struct Topology<'a> {
    files: Vec<Option<Source<'a>>>,
    modules: Vec<Module<'a>>,
    decls: Vec<Decl<'a>>,
    sources: PathMap<'a>,
}

impl Topology<'_> {
    fn source(&self, file: usize) -> &Source<'_> {
        self.files[file].as_ref().expect("source file ID")
    }

    fn crate_roots(
        &self,
        packages: &[Package<'_>],
        dirs: &PathMap<'_>,
    ) -> Result<(Vec<FileState>, Vec<i32>), TryReserveError> {
        let mut states = reserved(self.files.len())?;
        states.resize_with(self.files.len(), FileState::default);
        let mut lib_roots = reserved(packages.len())?;
        lib_roots.resize(packages.len(), NONE);
        for (id, package) in packages
            .iter()
            .enumerate()
            .filter(|(_, package)| package.has_package)
        {
            let explicit = package
                .lib_path
                .map(|path| (path, true))
                .into_iter()
                .chain(package.targets.iter().map(|&path| (path, false)))
                .chain(
                    package
                        .build
                        .filter(|&b| b != b"false" && b != b"true")
                        .map(|path| (path, false)),
                );
            for (path, lib) in explicit.filter(|&(path, _)| path != b"?") {
                if let Some(file) = join_path(package.dir, path)
                    .and_then(|path| self.sources.get(path.as_slice()).copied())
                {
                    mark_root(
                        &mut states[file],
                        self.source(file),
                        id,
                        lib,
                        &mut lib_roots[id],
                    );
                }
            }
        }
        for (file, source) in self.files.iter().enumerate() {
            let Some(source) = source else { continue };
            for (dir, target) in
                auto_targets(source.path).filter(|(dir, _)| dir.len() < PATH_BUF)
            {
                if let Some(id) = package_at(dirs, dir)
                    && packages[id].auto_discovers(target)
                {
                    mark_root(
                        &mut states[file],
                        source,
                        id,
                        matches!(target, Target::Lib),
                        &mut lib_roots[id],
                    );
                }
            }
        }
        Ok((states, lib_roots))
    }

    fn decl_dir(&self, decl: &Decl<'_>, view: u8) -> Option<CargoPath> {
        let mut names = [0; PATH_BUF];
        let mut start = names.len();
        let mut depth = 0;
        let mut module = &self.modules[decl.module];
        while let Some(parent) = module.parent {
            if module.path_attr || depth == PATH_BUF / 2 {
                return None;
            }
            let name = module.name?;
            if !name.is_empty() {
                if start != names.len() {
                    start = start.checked_sub(1)?;
                    names[start] = b'/';
                }
                let end = start;
                start = start.checked_sub(name.len())?;
                names[start..end].copy_from_slice(name);
            }
            depth += 1;
            module = &self.modules[parent];
        }
        let path = self.source(module.file).path;
        let base = path.rsplit(|b| *b == b'/').next()?;
        let mut dir = CargoPath::new();
        append_path(&mut dir, parent(path))?;
        if view == UNDER_STEM && (decl.path.is_none() || depth != 0) {
            let stem =
                base.strip_suffix(b".rs").filter(|stem| !stem.is_empty())?;
            append_path(&mut dir, stem)?;
        }
        append_path(&mut dir, &names[start..])?;
        Some(dir)
    }

    fn candidates(&self, decl: &Decl<'_>, view: u8) -> [Option<(usize, u8)>; 2] {
        if decl.cond_path {
            return [None, None];
        }
        let Some(mut dir) = self.decl_dir(decl, view) else {
            return [None, None];
        };
        if let Some(path) = decl.path {
            let file = join_path(dir.as_slice(), path)
                .and_then(|path| self.sources.get(path.as_slice()).copied());
            return [file.map(|file| (file, BESIDE)), None];
        }
        if (dir.len != 0 && dir.extend(b"/").is_none())
            || dir.extend(decl.name).is_none()
        {
            return [None, None];
        }
        let len = dir.len;
        let stem = dir
            .extend(b".rs")
            .and_then(|()| self.sources.get(dir.as_slice()));
        dir.len = len;
        let beside = dir
            .extend(b"/mod.rs")
            .and_then(|()| self.sources.get(dir.as_slice()));
        [
            stem.map(|&file| (file, UNDER_STEM)),
            beside.map(|&file| (file, BESIDE)),
        ]
    }

    fn propagate_views(&self, states: &mut [FileState], stack: &mut Vec<usize>) {
        while let Some(file) = stack.pop() {
            let views = std::mem::take(&mut states[file].pending_views);
            for view in [BESIDE, UNDER_STEM]
                .into_iter()
                .filter(|view| views & view != 0)
            {
                for decl in self.source(file).decls.clone() {
                    for (child, implied) in self
                        .candidates(&self.decls[decl], view)
                        .into_iter()
                        .flatten()
                    {
                        push_view(states, stack, child, implied);
                    }
                }
            }
        }
    }

    // Propagate from declared targets first. Files reached by no target or
    // mod.rs can supply either directory view. A declaration attaches only
    // when all those views name a single indexed file.
    fn attachments(
        &self,
        states: &mut [FileState],
    ) -> Result<Vec<Option<usize>>, TryReserveError> {
        let mut stack = reserved(self.files.len())?;
        for (file, source) in self.files.iter().enumerate() {
            if let Some(source) = source
                && (states[file].is_root
                    || source.path.rsplit(|b| *b == b'/').next()
                        == Some(b"mod.rs"))
            {
                push_view(states, &mut stack, file, BESIDE);
            }
        }
        self.propagate_views(states, &mut stack);
        for (file, source) in self.files.iter().enumerate() {
            if source.is_some() && states[file].views == 0 {
                push_view(states, &mut stack, file, BESIDE | UNDER_STEM);
            }
        }
        self.propagate_views(states, &mut stack);
        let mut children = reserved(self.decls.len())?;
        children.extend(self.decls.iter().map(|decl| {
            let views = states[self.modules[decl.module].file].views;
            let mut candidates = [BESIDE, UNDER_STEM]
                .into_iter()
                .filter(|view| views & view != 0)
                .flat_map(|view| {
                    self.candidates(decl, view).into_iter().flatten()
                })
                .map(|(file, _)| file);
            let child = candidates.next()?;
            candidates.all(|file| file == child).then_some(child)
        }));
        Ok(children)
    }

    fn file_reach(
        &self,
        states: &mut [FileState],
        children: &[Option<usize>],
        lib_roots: &[i32],
        packages: &[Package<'_>],
        dirs: &PathMap<'_>,
    ) -> Result<(), TryReserveError> {
        let mut stack = reserved(self.files.len())?;
        for (file, state) in states
            .iter_mut()
            .enumerate()
            .filter(|(_, state)| state.is_root)
        {
            let root = self.source(file).modules.start as i32;
            let pkg = state.reach.root_package;
            state.reach.roots[0] = root;
            state.reach.count = 1;
            state.reach.package = pkg;
            state.reach.in_lib = pkg >= 0 && lib_roots[pkg as usize] == root;
            state.queued = true;
            stack.push(file);
        }
        while let Some(file) = stack.pop() {
            states[file].queued = false;
            let reach = states[file].reach;
            for child in self
                .source(file)
                .decls
                .clone()
                .filter_map(|id| children[id])
            {
                let state = &mut states[child];
                if inherit(&mut state.reach, reach) && !state.queued {
                    state.queued = true;
                    stack.push(child);
                }
            }
        }
        for (state, source) in states.iter_mut().zip(&self.files) {
            if let Some(source) = source
                && state.reach.count == 0
                && state.reach.package == NONE
            {
                let dir = parent(source.path);
                if dir.len() < PATH_BUF {
                    state.reach.package = ancestors(dir)
                        .filter_map(|dir| package_at(dirs, dir))
                        .find(|&id| packages[id].has_package)
                        .map_or(NONE, |id| id as i32);
                }
            }
        }
        Ok(())
    }

    fn product(
        &self,
        states: &[FileState],
        children: &[Option<usize>],
        attachments: &[Attachment],
    ) -> Result<(Vec<bool>, i32), TryReserveError> {
        let mut product = reserved(self.modules.len())?;
        product.resize(self.modules.len(), false);
        let mut stack = reserved(self.files.len())?;
        let mut orphans = 0;
        let mut attached = reserved(self.modules.len())?;
        attached.resize(self.modules.len(), false);
        for attachment in attachments {
            attached[attachment.child as usize] = true;
        }
        let seed =
            |file: usize, product: &mut [bool], stack: &mut Vec<usize>| {
                let source = self.source(file);
                let root = source.modules.start;
                if !product[root] && !source.test_path {
                    product[root] = true;
                    stack.push(file);
                }
            };
        for (file, source) in self.files.iter().enumerate() {
            if let Some(source) = source {
                let orphan =
                    !states[file].is_root && !attached[source.modules.start];
                orphans += i32::from(orphan);
                if states[file].is_root || orphan {
                    seed(file, &mut product, &mut stack);
                }
            }
        }
        while let Some(file) = stack.pop() {
            let source = self.source(file);
            for module in source.modules.clone().skip(1) {
                let info = &self.modules[module];
                product[module] = !info.cfg_test
                    && info.parent.is_some_and(|parent| product[parent]);
            }
            for id in source.decls.clone() {
                let decl = &self.decls[id];
                if !decl.cfg_test
                    && product[decl.module]
                    && let Some(child) = children[id]
                {
                    seed(child, &mut product, &mut stack);
                }
            }
        }
        Ok((product, orphans))
    }
}

fn push_view(
    states: &mut [FileState],
    stack: &mut Vec<usize>,
    file: usize,
    views: u8,
) {
    let state = &mut states[file];
    let new = views & !state.views;
    if new != 0 {
        if state.pending_views == 0 {
            stack.push(file);
        }
        state.pending_views |= new;
        state.views |= new;
    }
}

fn inherit(child: &mut Reach, parent: Reach) -> bool {
    let mut changed = parent.overflow && !child.overflow;
    child.overflow |= parent.overflow;
    for root in parent.roots[..parent.count as usize].iter().copied() {
        if child.roots[..child.count as usize].contains(&root) {
            continue;
        }
        if child.count as usize == ROOTS_KEPT {
            changed |= !child.overflow;
            child.overflow = true;
        } else {
            child.roots[child.count as usize] = root;
            child.count += 1;
            changed = true;
        }
    }
    let package = match (child.package, parent.package) {
        (NONE, id) | (id, NONE) => id,
        (a, b) if a == b => a,
        _ => CONFLICT,
    };
    changed |= package != child.package || (parent.in_lib && !child.in_lib);
    child.package = package;
    child.in_lib |= parent.in_lib;
    changed
}

#[derive(Default)]
struct DepSpec<'a> {
    path: Option<&'a [u8]>,
    renamed: bool,
    workspace: bool,
    conflict: bool,
}

impl<'a> DepSpec<'a> {
    fn add(&mut self, record: DepRecord<'a>) {
        match record.attr {
            b"path" => {
                self.conflict |=
                    self.path.is_some_and(|path| path != record.value);
                self.path = Some(record.value);
            }
            b"package" => self.renamed = true,
            b"workspace" if record.value == b"true" => self.workspace = true,
            _ => {}
        }
    }
}

struct Dependency {
    key: Vec<u8>,
    kind: DepKind,
    module: i32,
}

struct Crates<'a, 'facts> {
    packages: &'a [Package<'facts>],
    dirs: &'a PathMap<'facts>,
    lib_roots: &'a [i32],
    lib_names: &'a [Option<Vec<u8>>],
}

impl<'facts> Crates<'_, 'facts> {
    fn dependency(
        &self,
        name: &[u8],
        package: &Package<'_>,
        mut spec: DepSpec<'facts>,
        workspace: Option<&Package<'facts>>,
    ) -> Result<Dependency, TryReserveError> {
        let mut dep = Dependency {
            key: crate_name(name)?,
            kind: DepKind::Gap,
            module: 0,
        };
        let mut dir = package.dir;
        if spec.workspace {
            let Some(workspace) = workspace else {
                return Ok(dep);
            };
            let start = workspace
                .raw_deps
                .partition_point(|record| record.name < name);
            let mut inherited = DepSpec::default();
            let mut found = false;
            for record in workspace.raw_deps[start..]
                .iter()
                .take_while(|r| r.name == name)
            {
                if record.kind == b'w' {
                    found = true;
                    inherited.add(*record);
                }
            }
            if !found {
                return Ok(dep);
            }
            spec = inherited;
            dir = workspace.dir;
        }
        if spec.conflict {
            return Ok(dep);
        }
        let Some(path) = spec.path else {
            dep.kind = DepKind::External;
            return Ok(dep);
        };
        if path == b"?" {
            return Ok(dep);
        }
        if let Some(target) = join_path(dir, path)
            .and_then(|dir| package_at(self.dirs, dir.as_slice()))
            && self.packages[target].has_package
            && self.lib_roots[target] >= 0
        {
            dep.kind = DepKind::Module;
            dep.module = self.lib_roots[target];
            if !spec.renamed
                && let Some(name) = &self.lib_names[target]
            {
                dep.key.clear();
                dep.key.try_reserve_exact(name.len())?;
                dep.key.extend_from_slice(name);
            }
        }
        Ok(dep)
    }

    fn package_deps(
        &self,
        id: usize,
        workspace: Option<usize>,
    ) -> Result<Vec<Dependency>, TryReserveError> {
        let package = &self.packages[id];
        let mut deps = Vec::new();
        for group in package.raw_deps.chunk_by(|a, b| a.name == b.name) {
            let mut own =
                group.iter().filter(|record| record.kind != b'w').peekable();
            if own.peek().is_none() {
                continue;
            }
            let mut spec = DepSpec::default();
            for record in own {
                spec.add(*record);
            }
            deps.try_reserve(1)?;
            deps.push(self.dependency(
                group[0].name,
                package,
                spec,
                workspace.map(|ws| &self.packages[ws]),
            )?);
        }
        deps.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        deps.dedup_by(|next, first| {
            if next.key != first.key {
                return false;
            }
            if next.kind != first.kind || next.module != first.module {
                first.kind = DepKind::Gap;
                first.module = 0;
            }
            true
        });
        Ok(deps)
    }
}

fn package_edition(
    package: &Package<'_>,
    workspace: Option<&Package<'_>>,
) -> i32 {
    let edition = if package.edition == -1 {
        workspace.map_or(-2, |ws| ws.workspace_edition)
    } else {
        package.edition
    };
    match edition {
        0 if !package.broken => 2015,
        _ => edition.max(0),
    }
}

// SAFETY: All views come from the live resolver build and are consumed during
// the call. Output views are borrowed only for the duration of each callback.
unsafe fn bytes<'a>(text: *const c_char) -> Option<&'a [u8]> {
    if text.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(text) }.to_bytes())
    }
}

fn ids(first: i32, count: i32) -> std::ops::Range<usize> {
    first as usize..(first + count) as usize
}

/// Build the Cargo graph before the native name lookup tables are populated.
/// Return a negative value on allocation failure so the native host can omit
/// the incomplete resolver index.
///
/// # Safety
/// The host supplies valid callbacks and fact IDs. Strings returned by its
/// readers remain live until this call returns. The host copies callback
/// output synchronously into its own index.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_cargo_build(
    host: *mut c_void,
    ops: &CargoOps,
    file_count: c_int,
    module_count: c_int,
    decl_count: c_int,
) -> c_int {
    unsafe { build_cargo(host, ops, file_count, module_count, decl_count) }
        .unwrap_or(NONE)
}

unsafe fn build_cargo(
    host: *mut c_void,
    ops: &CargoOps,
    file_count: c_int,
    module_count: c_int,
    decl_count: c_int,
) -> Result<c_int, TryReserveError> {
    let mut sources = HashMap::new();
    let mut packages = Vec::new();
    let mut dirs = HashMap::new();
    let mut files = reserved(file_count as usize)?;
    for id in 0..file_count {
        let view = unsafe { (ops.file)(host, id) };
        let path = unsafe { bytes(view.path) }.expect("repository file path");
        // The last file row owns a duplicate repository path.
        sources.remove(path);
        let source = match view.kind {
            SOURCE => {
                sources.try_reserve(1)?;
                sources.insert(path, id as usize);
                Some(Source {
                    path,
                    test_path: view.test_path,
                    modules: ids(view.first_module, view.module_count),
                    decls: ids(view.first_decl, view.decl_count),
                })
            }
            MANIFEST => {
                let package = read_manifest(
                    path,
                    unsafe { bytes(view.scope) }.expect("manifest scope"),
                )?;
                dirs.try_reserve(1)?;
                packages.try_reserve(1)?;
                dirs.insert(
                    if package.dir.is_empty() {
                        b"."
                    } else {
                        package.dir
                    },
                    packages.len(),
                );
                packages.push(package);
                None
            }
            _ => None,
        };
        files.push(source);
    }
    let mut modules = reserved(module_count as usize)?;
    modules.extend((0..module_count).map(|id| {
        let view = unsafe { (ops.module)(host, id) };
        Module {
            name: unsafe { bytes(view.name) },
            file: view.file as usize,
            parent: usize::try_from(view.parent).ok(),
            path_attr: view.path_attr,
            cfg_test: view.cfg_test,
        }
    }));
    let mut decls = reserved(decl_count as usize)?;
    decls.extend((0..decl_count).map(|id| {
        let view = unsafe { (ops.decl)(host, id) };
        Decl {
            name: unsafe { bytes(view.name) }.expect("module declaration name"),
            path: unsafe { bytes(view.path) },
            module: view.module as usize,
            cond_path: view.cond_path,
            cfg_test: view.cfg_test,
        }
    }));
    let topology = Topology {
        files,
        modules,
        decls,
        sources,
    };
    let (mut states, lib_roots) = topology.crate_roots(&packages, &dirs)?;
    let children = topology.attachments(&mut states)?;
    let mut attachments = reserved(children.iter().flatten().count())?;
    attachments.extend(children.iter().enumerate().filter_map(
        |(decl, &file)| {
            file.map(|file| Attachment {
                child: topology.source(file).modules.start as i32,
                decl: decl as i32,
            })
        },
    ));
    attachments.sort_unstable_by_key(|a| (a.child, a.decl));
    topology.file_reach(&mut states, &children, &lib_roots, &packages, &dirs)?;
    let (product, orphans) =
        topology.product(&states, &children, &attachments)?;

    let mut lib_names = reserved(packages.len())?;
    for package in &packages {
        let name = package
            .lib_name
            .or(package.name)
            .filter(|&name| name != b"?")
            .map(crate_name)
            .transpose()?;
        lib_names.push(name);
    }
    let crates = Crates {
        packages: &packages,
        dirs: &dirs,
        lib_roots: &lib_roots,
        lib_names: &lib_names,
    };
    let mut package_outputs = reserved(packages.len())?;
    for (id, package) in packages.iter().enumerate() {
        let workspace = (package.dir.len() < PATH_BUF)
            .then(|| {
                ancestors(package.dir)
                    .filter_map(|dir| package_at(&dirs, dir))
                    .find(|&id| packages[id].workspace)
            })
            .flatten();
        let edition =
            package_edition(package, workspace.map(|ws| &packages[ws]));
        let deps = crates.package_deps(id, workspace)?;
        package_outputs.push((edition, deps));
    }
    let max_deps = package_outputs
        .iter()
        .map(|(_, deps)| deps.len())
        .max()
        .unwrap_or(0);
    let mut views = reserved(max_deps)?;

    // All Rust allocations have succeeded. Native callbacks can now populate
    // the index, with their own allocation errors recorded on the host.
    unsafe {
        (ops.set_attachments)(host, attachments.as_ptr(), attachments.len())
    };
    for (file, state) in states.into_iter().enumerate() {
        if topology.files[file].is_some() {
            unsafe { (ops.set_reach)(host, file as i32, state.reach) };
        }
    }
    for (module, is_product) in product.into_iter().enumerate() {
        unsafe { (ops.set_product)(host, module as i32, is_product) };
    }
    for (id, (edition, deps)) in package_outputs.into_iter().enumerate() {
        views.clear();
        views.extend(deps.iter().map(|dep| DepView {
            key: dep.key.as_ptr(),
            key_len: dep.key.len(),
            kind: dep.kind,
            module: dep.module,
        }));
        let (name, len) = lib_names[id]
            .as_ref()
            .map_or((ptr::null(), 0), |name| (name.as_ptr(), name.len()));
        unsafe {
            (ops.set_package)(
                host,
                id as i32,
                edition,
                packages[id].broken,
                lib_roots[id],
                name,
                len,
                views.as_ptr(),
                views.len(),
            );
        }
    }
    Ok(orphans)
}
