//! Look up names in the Rust intra-doc resolver's sorted tables.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::slice;

use super::rust_doc_bindings::{Associated, Binding, ItemImpl, alias_end};
use super::rust_doc_path::{
    Candidates, Context, EXTERNAL, Entity, Found, GAP,
    GlobFlags as PathGlobFlags, ITEM, MACRO, MEMBER, MODULE, NONE, PathOps,
    TYPE, VALUE, mori_rust_doc_lexical, mori_rust_doc_walk,
};
use super::rust_doc_scope::{
    DeclRow, ImplRow, ImportRow, ItemRow, MacroDecl, MacroUse, MemberRow,
    ModuleRow, RefRow, SourceFile,
};

const NOT_FOUND: c_int = -1;
const IMPL: u8 = 4;
const MAX_CANDIDATES: usize = 8;
const MAX_STEPS: usize = 256;
const MAX_GLOBS: usize = 64;
const BIND_ITEM: c_int = 0;
const BIND_CHILD: c_int = 1;
const BIND_IMPORT: c_int = 2;
const BIND_MAYBE: c_int = 3;

type Name = *const c_char;

#[repr(C)]
pub(super) struct Attachment {
    pub(super) child: c_int,
    pub(super) decl: c_int,
}

#[repr(C)]
pub(super) struct Dependency {
    pub(super) name: Name,
    pub(super) target: Entity,
}

#[repr(C)]
pub(super) struct Package {
    pub(super) lib_name: Name,
    pub(super) lib_root: c_int,
    pub(super) edition: c_int,
    pub(super) broken: bool,
    pub(super) dependencies: *const Dependency,
    pub(super) dependency_count: c_int,
}

#[repr(C)]
pub(crate) struct LookupIndex {
    pub(super) files: *const SourceFile,
    pub(super) modules: *const ModuleRow,
    pub(super) decls: *const DeclRow,
    pub(super) attachments: *const Attachment,
    pub(super) items: *const ItemRow,
    pub(super) members: *const MemberRow,
    pub(super) impls: *const ImplRow,
    pub(super) item_impls: *const ItemImpl,
    pub(super) associated: *const Associated,
    pub(super) associated_count: c_int,
    pub(super) imports: *const ImportRow,
    pub(super) globs: *const RefRow,
    pub(super) named: *const RefRow,
    pub(super) bindings: *const Binding,
    pub(super) macro_uses: *const MacroUse,
    pub(super) macro_use_count: c_int,
    pub(super) macro_decls: *const MacroDecl,
    pub(super) macro_decl_count: c_int,
    pub(super) packages: *const Package,
}

unsafe fn row<'a, T>(rows: *const T, id: c_int) -> &'a T {
    unsafe { &*rows.add(id as usize) }
}

unsafe fn range<'a, T>(rows: *const T, first: c_int, count: c_int) -> &'a [T] {
    if count == 0 {
        &[]
    } else {
        unsafe {
            slice::from_raw_parts(rows.add(first as usize), count as usize)
        }
    }
}

unsafe fn bytes<'a>(name: Name) -> &'a [u8] {
    unsafe { CStr::from_ptr(name) }.to_bytes()
}

fn member_namespace(kind: u8) -> c_int {
    if matches!(kind, b't' | b'v') {
        TYPE
    } else {
        VALUE
    }
}

fn item_namespace(kind: u8) -> c_int {
    match kind {
        b'S' | b'E' | b'U' | b'R' | b'A' => TYPE,
        b'F' | b'C' | b'G' => VALUE,
        _ => MACRO,
    }
}

fn namespace_index(ns: c_int) -> usize {
    match ns {
        TYPE => 0,
        VALUE => 1,
        _ => 2,
    }
}

impl LookupIndex {
    fn parent_module(&self, attachment: &Attachment) -> c_int {
        unsafe { row(self.decls, attachment.decl) }.module
    }

    fn parents(&self, id: c_int, out: &mut Candidates) {
        let module = unsafe { row(self.modules, id) };
        if module.parent >= 0 {
            out.add(Entity::new(MODULE, module.parent));
        } else if module.attach_count as usize > MAX_CANDIDATES
            || (module.attach_count == 0
                && unsafe { row(self.files, module.file) }.root_pkg == NOT_FOUND)
        {
            out.add(Entity::weak(GAP));
        } else {
            for attachment in unsafe {
                range(self.attachments, module.attach_first, module.attach_count)
            } {
                out.add(Entity::new(MODULE, self.parent_module(attachment)));
            }
        }
    }

    fn module_within(&self, id: c_int, ancestor: c_int) -> c_int {
        let mut stack = [0; MAX_CANDIDATES];
        stack[0] = id;
        let mut len = 1;
        let mut steps = 0;
        let mut unknown = false;
        while len > 0 {
            len -= 1;
            let current = stack[len];
            if current == ancestor {
                return 1;
            }
            let module = unsafe { row(self.modules, current) };
            if steps >= MAX_STEPS
                || (module.parent < 0
                    && module.attach_count as usize > MAX_CANDIDATES - len)
            {
                return NOT_FOUND;
            }
            steps += 1;
            if module.parent >= 0 {
                stack[len] = module.parent;
                len += 1;
            } else {
                unknown |= module.attach_count == 0
                    && unsafe { row(self.files, module.file) }.root_pkg
                        == NOT_FOUND;
                for attachment in unsafe {
                    range(
                        self.attachments,
                        module.attach_first,
                        module.attach_count,
                    )
                } {
                    stack[len] = self.parent_module(attachment);
                    len += 1;
                }
            }
        }
        if unknown { NOT_FOUND } else { 0 }
    }

    fn same_crate(&self, left: c_int, right: c_int) -> c_int {
        if left == right {
            return 1;
        }
        let (left, right) =
            unsafe { (row(self.files, left), row(self.files, right)) };
        if left.roots_top
            || right.roots_top
            || left.nroots == 0
            || right.nroots == 0
        {
            return NOT_FOUND;
        }
        let right = &right.roots[..right.nroots as usize];
        c_int::from(
            left.roots[..left.nroots as usize]
                .iter()
                .any(|root| right.contains(root)),
        )
    }

    fn visible(&self, visibility: u8, owner: c_int, from: c_int) -> c_int {
        if visibility == b'p' || owner == from {
            return 1;
        }
        match visibility {
            b'c' => self.same_crate(
                unsafe { row(self.modules, owner) }.file,
                unsafe { row(self.modules, from) }.file,
            ),
            b'-' => self.module_within(from, owner),
            b's' => {
                let mut parents = Candidates::default();
                self.parents(owner, &mut parents);
                if parents.entries().is_empty() {
                    return self.module_within(from, owner);
                }
                let mut best = 0;
                for parent in parents.entries() {
                    let v = if parent.kind == MODULE {
                        self.module_within(from, parent.id)
                    } else {
                        NOT_FOUND
                    };
                    if v > 0 {
                        return v;
                    }
                    if best == 0 {
                        best = v;
                    }
                }
                best
            }
            _ => NOT_FOUND,
        }
    }

    fn bindings(&self, module: c_int, name: &[u8]) -> &[Binding] {
        let module = unsafe { row(self.modules, module) };
        let bindings = unsafe {
            range(self.bindings, module.bind_first, module.bind_count)
        };
        let first =
            bindings.partition_point(|row| unsafe { bytes(row.name) } < name);
        let bindings = &bindings[first..];
        let end =
            bindings.partition_point(|row| unsafe { bytes(row.name) } <= name);
        &bindings[..end]
    }

    fn owner_members(
        &self,
        first: c_int,
        count: c_int,
        name: &[u8],
        ns: c_int,
        kinds: &[u8],
        out: &mut Candidates,
    ) {
        let members = unsafe { range(self.members, first, count) };
        let lo =
            members.partition_point(|row| unsafe { bytes(row.name) } < name);
        for (offset, member) in members[lo..].iter().enumerate() {
            if out.overflow || unsafe { bytes(member.name) } != name {
                break;
            }
            if member_namespace(member.kind) & ns != 0
                && (member.kind == 0 || kinds.contains(&member.kind))
            {
                out.add(Entity::new(MEMBER, first + (lo + offset) as c_int));
            }
        }
    }

    fn module_invokes(&self, module: c_int, name: &[u8]) -> bool {
        let uses = unsafe { range(self.macro_uses, 0, self.macro_use_count) };
        uses.binary_search_by(|row| {
            row.module
                .cmp(&module)
                .then_with(|| unsafe { bytes(row.macro_name) }.cmp(name))
        })
        .is_ok()
    }

    fn macro_may_declare(&self, module: c_int, name: &[u8]) -> bool {
        let declarations =
            unsafe { range(self.macro_decls, 0, self.macro_decl_count) };
        let first = declarations
            .partition_point(|row| unsafe { bytes(row.name) } < name);
        declarations[first..]
            .iter()
            .take_while(|row| unsafe { bytes(row.name) } == name)
            .enumerate()
            .any(|(i, row)| {
                i >= MAX_GLOBS
                    || self
                        .module_invokes(module, unsafe { bytes(row.macro_name) })
            })
    }

    fn textual_macro(&self, module: c_int, name: &[u8], out: &mut Candidates) {
        let mut current = module;
        for _ in 0..MAX_STEPS {
            let module = unsafe { row(self.modules, current) };
            let mut parent = module.parent;
            if parent < 0 && module.attach_count == 1 {
                parent = self.parent_module(unsafe {
                    row(self.attachments, module.attach_first)
                });
            }
            if parent < 0 {
                return;
            }
            for binding in self.bindings(parent, name) {
                if binding.kind == BIND_ITEM
                    && unsafe { row(self.items, binding.index) }.kind == b'M'
                {
                    out.add(Entity::new(ITEM, binding.index));
                    return;
                }
            }
            current = parent;
        }
        out.add(Entity::weak(GAP));
    }
}

struct Lookup<'a> {
    index: &'a LookupIndex,
    pass: c_int,
    associated: bool,
    blocked: Cell<bool>,
}

#[derive(Clone, Copy)]
struct OwnOptions {
    skip: c_int,
    from: c_int,
}

#[derive(Default)]
struct GlobFlags {
    open: bool,
    gap: bool,
    pending: bool,
}

struct GlobQuery<'a> {
    options: OwnOptions,
    name: &'a [u8],
    namespace: c_int,
}

impl Lookup<'_> {
    fn import_ready(&self, import: &ImportRow) -> bool {
        import.state == 1 && (self.pass == 0 || import.done_pass < self.pass)
    }

    fn binding(&self, binding: &Binding, ns: c_int, glob: bool) -> Entity {
        if binding.kind == BIND_ITEM {
            let item = unsafe { row(self.index.items, binding.index) };
            if item_namespace(item.kind) & ns != 0
                && !(glob && item.kind == b'M' && !item.macro_export)
            {
                return Entity::new(ITEM, binding.index);
            }
            return Entity::default();
        }
        if binding.kind == BIND_CHILD {
            return if ns != TYPE {
                Entity::default()
            } else if binding.index >= 0 {
                Entity::new(MODULE, binding.index)
            } else {
                Entity::new(GAP, 0)
            };
        }
        let import = unsafe { row(self.index.imports, binding.index) };
        if !self.import_ready(import) {
            self.blocked.set(true);
            return Entity::default();
        }
        let type_only = import.kind != b'b';
        if type_only && ns != TYPE {
            return Entity::default();
        }
        let mut entity =
            import.resolved[if type_only { 0 } else { namespace_index(ns) }];
        entity.via_import = entity.kind != NONE;
        entity
    }

    fn own(
        &self,
        module: c_int,
        name: &[u8],
        ns: c_int,
        opt: OwnOptions,
        out: &mut Candidates,
    ) {
        let index = self.index;
        let mut maybe = false;
        let mut vague = Candidates::default();
        for binding in index.bindings(module, name) {
            if out.overflow {
                break;
            }
            if binding.kind == BIND_MAYBE {
                maybe = true;
                continue;
            }
            if binding.kind == BIND_IMPORT && binding.index == opt.skip {
                continue;
            }
            let visible = if opt.from >= 0 {
                index.visible(binding.vis, module, opt.from)
            } else {
                1
            };
            if visible == 0 {
                continue;
            }
            let entity = self.binding(binding, ns, opt.from >= 0);
            if entity.kind == NONE {
                continue;
            }
            let spread = binding.kind == BIND_IMPORT
                && unsafe { row(index.imports, binding.index) }.spread;
            let candidates = if spread { &mut vague } else { &mut *out };
            candidates.add(if visible > 0 {
                entity
            } else {
                Entity::weak(GAP)
            });
        }
        if out.empty() {
            out.merge(vague);
        }
        if out.empty()
            && (maybe
                || unsafe { row(index.files, row(index.modules, module).file) }
                    .broken
                || index.macro_may_declare(module, name))
        {
            out.add(Entity::weak(GAP));
        }
    }

    fn glob_step(
        &self,
        import: &ImportRow,
        current: c_int,
        query: &GlobQuery<'_>,
        out: &mut Candidates,
        flags: &mut GlobFlags,
    ) -> Option<c_int> {
        let GlobQuery {
            options: opt,
            name,
            namespace: ns,
        } = *query;
        let visibility = if current == opt.from {
            1
        } else {
            self.index.visible(import.vis, current, opt.from)
        };
        if visibility <= 0 {
            flags.gap |= visibility < 0;
            return None;
        }
        if !self.import_ready(import) {
            flags.pending = true;
            return None;
        }
        let target = import.resolved[0];
        if target.kind == MODULE {
            let mut found = Candidates::default();
            self.own(target.id, name, ns, opt, &mut found);
            for &entity in found.entries() {
                if entity.weak {
                    flags.gap = true;
                } else {
                    out.add(entity);
                }
            }
            out.overflow |= found.overflow;
            return found.empty().then_some(target.id);
        }
        if target.kind == ITEM {
            let item = unsafe { row(self.index.items, target.id) };
            if item.kind == b'E' {
                self.index.owner_members(
                    item.member_first,
                    item.member_count,
                    name,
                    ns,
                    b"v",
                    out,
                );
                return None;
            }
        }
        flags.open |= target.kind == EXTERNAL;
        flags.gap |= target.kind != EXTERNAL;
        None
    }

    fn globs(
        &self,
        module: c_int,
        name: &[u8],
        ns: c_int,
        skip: c_int,
        out: &mut Candidates,
    ) -> GlobFlags {
        let mut flags = GlobFlags::default();
        let query = GlobQuery {
            options: OwnOptions { skip, from: module },
            name,
            namespace: ns,
        };
        let mut seen = [0; MAX_GLOBS];
        seen[0] = module;
        let mut len = 1;
        let mut next = 0;
        let mut steps = 0;
        while next < len && !out.overflow {
            let current = seen[next];
            next += 1;
            let module = unsafe { row(self.index.modules, current) };
            for glob in unsafe {
                range(self.index.globs, module.glob_first, module.glob_count)
            } {
                if glob.index == skip {
                    continue;
                }
                steps += 1;
                if steps > MAX_STEPS {
                    flags.gap = true;
                    break;
                }
                let import = unsafe { row(self.index.imports, glob.index) };
                let Some(target) =
                    self.glob_step(import, current, &query, out, &mut flags)
                else {
                    continue;
                };
                if seen[..len].contains(&target) {
                    continue;
                }
                if len == MAX_GLOBS {
                    flags.gap = true;
                    continue;
                }
                seen[len] = target;
                len += 1;
            }
        }
        if out.empty() && flags.gap {
            out.add(Entity::weak(GAP));
        }
        flags
    }

    fn module_member(
        &self,
        module: c_int,
        name: &[u8],
        ns: c_int,
        skip: c_int,
        out: &mut Candidates,
    ) {
        self.own(
            module,
            name,
            ns,
            OwnOptions {
                skip,
                from: NOT_FOUND,
            },
            out,
        );
        if !out.empty() {
            return;
        }
        let flags = self.globs(module, name, ns, skip, out);
        let real = out.entries().first().is_some_and(|entity| !entity.weak);
        if flags.pending && !real {
            *out = Candidates::default();
            self.blocked.set(true);
        } else if out.empty() && flags.open {
            out.add(Entity::weak(EXTERNAL));
        }
    }
}

#[derive(Clone, Copy)]
struct At<'a> {
    lookup: &'a Lookup<'a>,
    module: c_int,
    root: c_int,
    package: c_int,
    own_lib: bool,
    edition: c_int,
    skip: c_int,
}

fn last_segment(path: &CStr) -> Name {
    let bytes = path.to_bytes();
    let first = bytes
        .windows(2)
        .rposition(|pair| pair == b"::")
        .map_or(0, |i| i + 2);
    let first = if bytes[first..].len() > 2 && bytes[first..].starts_with(b"r#")
    {
        first + 2
    } else {
        first
    };
    // The original C string supplies the terminator, including an empty segment.
    unsafe { path.as_ptr().add(first) }
}

impl LookupIndex {
    fn edition(&self, package: c_int) -> c_int {
        if package < 0 {
            0
        } else {
            unsafe { row(self.packages, package) }.edition
        }
    }

    fn has_node(&self, entity: Entity) -> bool {
        match entity.kind {
            ITEM => unsafe { row(self.items, entity.id) }.label != 0,
            MEMBER => unsafe { row(self.members, entity.id) }.label != 0,
            _ => false,
        }
    }

    fn cfg_twins(&self, a: Entity, b: Entity) -> bool {
        match (a.kind, b.kind) {
            (ITEM, ITEM) => {
                let (x, y) =
                    unsafe { (row(self.items, a.id), row(self.items, b.id)) };
                x.module == y.module
                    && x.kind == y.kind
                    && unsafe { bytes(x.name) == bytes(y.name) }
            }
            (MEMBER, MEMBER) => {
                let (x, y) = unsafe {
                    (row(self.members, a.id), row(self.members, b.id))
                };
                x.owner == y.owner
                    && x.kind == y.kind
                    && unsafe { bytes(x.name) == bytes(y.name) }
            }
            _ => false,
        }
    }

    fn collapse(&self, set: &mut Candidates) {
        let mut i = 0;
        while i < set.count as usize {
            let mut j = i + 1;
            while j < set.count as usize {
                let (a, b) = (set.entities[i], set.entities[j]);
                let (has_a, has_b) = (self.has_node(a), self.has_node(b));
                if !self.cfg_twins(a, b) || (has_a && has_b) {
                    j += 1;
                    continue;
                }
                if has_b {
                    set.entities[i] = b;
                    set.entities[i].via_import |= a.via_import;
                }
                set.count -= 1;
                set.entities[j] = set.entities[set.count as usize];
            }
            i += 1;
        }
    }

    fn alias_end(&self, item: c_int) -> Entity {
        unsafe { alias_end(self.items, Entity::new(ITEM, item)) }
    }

    fn associated_members(&self, item: c_int, name: &[u8]) -> &[Associated] {
        let entries =
            unsafe { range(self.associated, 0, self.associated_count) };
        let first = entries.partition_point(|row| {
            (row.item, unsafe { bytes(row.name) }) < (item, name)
        });
        let entries = &entries[first..];
        let end = entries.partition_point(|row| {
            (row.item, unsafe { bytes(row.name) }) <= (item, name)
        });
        &entries[..end]
    }
}

impl Lookup<'_> {
    fn contexts(
        &self,
        module: c_int,
        skip: c_int,
    ) -> impl Iterator<Item = At<'_>> {
        let index = self.index;
        let file = unsafe { row(index.files, row(index.modules, module).file) };
        let mut contexts = [At {
            lookup: self,
            module,
            root: NOT_FOUND,
            package: NOT_FOUND,
            own_lib: false,
            edition: 0,
            skip,
        }; 4];
        let count = if file.nroots == 0 || file.roots_top {
            contexts[0].package = file.pkg.max(NOT_FOUND);
            contexts[0].own_lib =
                file.pkg >= 0 && file.roots_top && !file.in_lib;
            contexts[0].edition = index.edition(contexts[0].package);
            1
        } else {
            for (ctx, &root) in
                contexts.iter_mut().zip(&file.roots[..file.nroots as usize])
            {
                let package =
                    unsafe { row(index.files, row(index.modules, root).file) }
                        .root_pkg;
                ctx.root = root;
                ctx.package = package.max(NOT_FOUND);
                ctx.own_lib = package >= 0
                    && unsafe { row(index.packages, package) }.lib_root != root;
                ctx.edition = index.edition(ctx.package);
            }
            file.nroots as usize
        };
        contexts.into_iter().take(count)
    }

    fn walk(&self, req: &FindInput, out: &mut Found) {
        *out = Found::default();
        for at in self.contexts(req.module, req.import) {
            let mut found = Found::default();
            unsafe {
                mori_rust_doc_walk(
                    at.host(),
                    &PATH_OPS,
                    &at.context(),
                    req.segments,
                    req.count,
                    req.global,
                    req.mask,
                    req.self_entity,
                    &mut found,
                );
            }
            for (dest, set) in out.namespaces.iter_mut().zip(found.namespaces) {
                dest.merge(set);
            }
            out.owners.merge(found.owners);
            out.ambiguous |= found.ambiguous;
        }
    }

    fn extern_crate(
        &self,
        module: c_int,
        import: c_int,
        name: &[u8],
        out: &mut Found,
    ) {
        for at in self.contexts(module, import) {
            if name == b"self" {
                out.namespaces[0].add(if at.root < 0 {
                    Entity::weak(GAP)
                } else {
                    Entity::new(MODULE, at.root)
                });
                continue;
            }
            let mut found = Candidates::default();
            let unknown = at.external(name, &mut found);
            if found.empty() {
                found.add(Entity::weak(if unknown { GAP } else { EXTERNAL }));
            }
            out.namespaces[0].merge(found);
        }
    }
}

impl At<'_> {
    fn host(&self) -> *const c_void {
        std::ptr::from_ref(self).cast()
    }

    fn context(&self) -> Context {
        Context {
            module: self.module,
            root: self.root,
            package: self.package,
            edition: self.edition,
            import: self.skip >= 0,
        }
    }

    fn external(&self, name: &[u8], out: &mut Candidates) -> bool {
        if BUILTIN_CRATES.contains(&name) {
            out.add(Entity::new(EXTERNAL, 0));
            return false;
        }
        if self.package < 0 {
            return true;
        }
        let pkg = unsafe { row(self.lookup.index.packages, self.package) };
        if pkg.lib_root >= 0
            && !pkg.lib_name.is_null()
            && unsafe { bytes(pkg.lib_name) } == name
        {
            if self.own_lib {
                out.add(Entity::new(MODULE, pkg.lib_root));
                return false;
            }
            if self.root < 0 {
                return true;
            }
        }
        let deps = unsafe { range(pkg.dependencies, 0, pkg.dependency_count) };
        let first =
            deps.partition_point(|dep| unsafe { bytes(dep.name) } < name);
        if let Some(dep) = deps
            .get(first)
            .filter(|dep| unsafe { bytes(dep.name) } == name)
        {
            out.add(dep.target);
            false
        } else {
            pkg.broken
        }
    }

    fn lexical(&self, name: Name, ns: c_int, out: &mut Candidates) {
        unsafe {
            mori_rust_doc_lexical(
                self.host(),
                &PATH_OPS,
                &self.context(),
                name,
                ns,
                out,
            )
        };
    }

    fn trait_in_scope(&self, implementation: &ImplRow) -> c_int {
        let index = self.lookup.index;
        let target = implementation.trait_ent;
        let name = match target.kind {
            ITEM => unsafe { row(index.items, target.id) }.name,
            EXTERNAL => last_segment(unsafe {
                CStr::from_ptr(implementation.trait_path)
            }),
            _ => return NOT_FOUND,
        };
        let mut found = Candidates::default();
        self.lexical(name, TYPE, &mut found);
        if found.entries().iter().any(|&entity| entity.same(target)) {
            return 1;
        }
        let module = unsafe { row(index.modules, self.module) };
        let imports = unsafe {
            range(index.named, module.named_first, module.named_count)
        };
        for related in imports {
            let import = unsafe { row(index.imports, related.index) };
            let entity = import.resolved[0];
            if import.kind != b'b'
                || entity.kind != target.kind
                || import.count == 0
            {
                continue;
            }
            if if target.kind == ITEM {
                entity.id == target.id
            } else {
                unsafe {
                    bytes(*import.segments.add(import.count as usize - 1))
                        == bytes(name)
                }
            } {
                return 1;
            }
        }
        if found.entries().iter().any(|entity| entity.kind == GAP) {
            NOT_FOUND
        } else {
            0
        }
    }

    fn trait_defaults(
        &self,
        item: c_int,
        name: &[u8],
        ns: c_int,
        out: &mut Candidates,
    ) -> bool {
        let index = self.lookup.index;
        let type_item = unsafe { row(index.items, item) };
        let mut unsure = type_item.impl_count as usize > MAX_STEPS;
        let entries = unsafe {
            range(
                index.item_impls,
                type_item.impl_first,
                type_item.impl_count.min(MAX_STEPS as c_int),
            )
        };
        for entry in entries {
            if out.overflow {
                break;
            }
            let implementation = unsafe { row(index.impls, entry.impl_id) };
            if implementation.trait_path.is_null()
                || implementation.trait_ent.kind != ITEM
            {
                continue;
            }
            let declaration =
                unsafe { row(index.items, implementation.trait_ent.id) };
            let mut own = Candidates::default();
            index.owner_members(
                implementation.member_first,
                implementation.member_count,
                name,
                ns,
                b"fct",
                &mut own,
            );
            if !own.empty() || declaration.kind != b'R' {
                continue;
            }
            let mut defaults = Candidates::default();
            index.owner_members(
                declaration.member_first,
                declaration.member_count,
                name,
                ns,
                b"fct",
                &mut defaults,
            );
            if defaults.empty() {
                continue;
            }
            let visibility = self.trait_in_scope(implementation);
            if visibility > 0 {
                out.merge(defaults);
            }
            unsure |= visibility < 0;
        }
        unsure
    }

    fn impl_items(
        &self,
        item: c_int,
        name: &[u8],
        ns: c_int,
        out: &mut Candidates,
    ) {
        let index = self.lookup.index;
        let entries = index.associated_members(item, name);
        let mut unsure = false;
        for entry in entries {
            if out.overflow {
                break;
            }
            let implementation = unsafe { row(index.impls, entry.impl_id) };
            let member = unsafe { row(index.members, entry.member) };
            if implementation.trait_path.is_null()
                && member_namespace(member.kind) & ns != 0
            {
                out.add(Entity::new(MEMBER, entry.member));
            }
        }
        if out.empty() {
            let mut asked = None;
            let mut answer = 0;
            for entry in entries {
                if out.overflow {
                    break;
                }
                let implementation = unsafe { row(index.impls, entry.impl_id) };
                let member = unsafe { row(index.members, entry.member) };
                if implementation.trait_path.is_null()
                    || member_namespace(member.kind) & ns == 0
                {
                    continue;
                }
                if asked.is_none_or(|other| !same_trait(other, implementation)) {
                    asked = Some(implementation);
                    answer = self.trait_in_scope(implementation);
                }
                if answer > 0 {
                    out.add(Entity::new(MEMBER, entry.member));
                }
                unsure |= answer < 0;
            }
        }
        if out.empty() {
            unsure |= self.trait_defaults(item, name, ns, out);
        }
        if out.empty() && unsure {
            out.add(Entity::weak(GAP));
        }
    }

    fn type_assoc(
        &self,
        item: c_int,
        name: &[u8],
        ns: c_int,
        out: &mut Candidates,
    ) {
        let index = self.lookup.index;
        let item = index.alias_end(item);
        if item.kind != ITEM {
            out.add(item);
            return;
        }
        let declaration = unsafe { row(index.items, item.id) };
        let (first, count) =
            (declaration.member_first, declaration.member_count);
        match declaration.kind {
            b'R' => {
                index.owner_members(first, count, name, ns, b"fct", out);
                return;
            }
            b'E' => index.owner_members(first, count, name, ns, b"v", out),
            b'S' | b'U' => {}
            _ => return,
        }
        if out.empty() {
            self.impl_items(item.id, name, ns, out);
        }
        if out.empty() && ns == VALUE {
            index.owner_members(first, count, name, ns, b"d", out);
        }
    }

    fn item_member(
        &self,
        item: c_int,
        name: &[u8],
        ns: c_int,
        out: &mut Candidates,
    ) {
        let index = self.lookup.index;
        let declaration = unsafe { row(index.items, item) };
        if !matches!(declaration.kind, b'S' | b'E' | b'U' | b'R' | b'A') {
            return;
        }
        if self.lookup.associated {
            self.type_assoc(item, name, ns, out);
            return;
        }
        if declaration.kind == b'E' {
            index.owner_members(
                declaration.member_first,
                declaration.member_count,
                name,
                ns,
                b"v",
                out,
            );
        }
        if out.empty() {
            out.add(Entity::weak(GAP));
        }
    }

    fn member(
        &self,
        owner: Entity,
        name: &[u8],
        ns: c_int,
        out: &mut Candidates,
    ) {
        let index = self.lookup.index;
        match owner.kind {
            MODULE => self
                .lookup
                .module_member(owner.id, name, ns, self.skip, out),
            ITEM => self.item_member(owner.id, name, ns, out),
            IMPL => {
                let implementation = unsafe { row(index.impls, owner.id) };
                index.owner_members(
                    implementation.member_first,
                    implementation.member_count,
                    name,
                    ns,
                    b"fct",
                    out,
                );
                if out.empty() {
                    out.add(Entity::weak(
                        if implementation.self_ent.kind == EXTERNAL {
                            EXTERNAL
                        } else {
                            GAP
                        },
                    ));
                }
            }
            MEMBER if unsafe { row(index.members, owner.id) }.kind == b'v' => {
                out.add(Entity::weak(GAP))
            }
            EXTERNAL | GAP => out.add(Entity::weak(owner.kind)),
            _ => {}
        }
    }
}

fn same_trait(a: &ImplRow, b: &ImplRow) -> bool {
    match (a.trait_ent.kind, b.trait_ent.kind) {
        (ITEM, ITEM) => a.trait_ent.id == b.trait_ent.id,
        (EXTERNAL, EXTERNAL) => unsafe {
            bytes(last_segment(CStr::from_ptr(a.trait_path)))
                == bytes(last_segment(CStr::from_ptr(b.trait_path)))
        },
        _ => false,
    }
}

unsafe extern "C" fn walk_own(
    host: *const c_void,
    name: Name,
    ns: c_int,
    out: &mut Candidates,
) {
    let at = unsafe { &*host.cast::<At<'_>>() };
    let opt = OwnOptions {
        skip: at.skip,
        from: NOT_FOUND,
    };
    at.lookup
        .own(at.module, unsafe { bytes(name) }, ns, opt, out);
}

unsafe extern "C" fn walk_macro(
    host: *const c_void,
    name: Name,
    out: &mut Candidates,
) {
    let at = unsafe { &*host.cast::<At<'_>>() };
    at.lookup
        .index
        .textual_macro(at.module, unsafe { bytes(name) }, out);
}

unsafe extern "C" fn walk_globs(
    host: *const c_void,
    name: Name,
    ns: c_int,
    out: &mut Candidates,
) -> PathGlobFlags {
    let at = unsafe { &*host.cast::<At<'_>>() };
    let flags =
        at.lookup
            .globs(at.module, unsafe { bytes(name) }, ns, at.skip, out);
    PathGlobFlags {
        open: flags.open,
        pending: flags.pending,
    }
}

unsafe extern "C" fn walk_external(
    host: *const c_void,
    name: Name,
    out: &mut Candidates,
) -> bool {
    let at = unsafe { &*host.cast::<At<'_>>() };
    at.external(unsafe { bytes(name) }, out)
}

unsafe extern "C" fn walk_prelude(name: Name, ns: c_int) -> bool {
    let names = match ns {
        TYPE => PRELUDE_TYPES,
        VALUE => PRELUDE_VALUES,
        _ => STD_MACROS,
    };
    names.contains(&unsafe { bytes(name) })
}

unsafe extern "C" fn walk_builtin(name: Name) -> bool {
    BUILTIN_CRATES.contains(&unsafe { bytes(name) })
}

unsafe extern "C" fn walk_parents(
    host: *const c_void,
    module: c_int,
    out: &mut Candidates,
) {
    let at = unsafe { &*host.cast::<At<'_>>() };
    at.lookup.index.parents(module, out);
}

unsafe extern "C" fn walk_root_member(
    host: *const c_void,
    name: Name,
    ns: c_int,
    out: &mut Candidates,
) {
    let at = unsafe { &*host.cast::<At<'_>>() };
    at.lookup
        .module_member(at.root, unsafe { bytes(name) }, ns, at.skip, out);
}

unsafe extern "C" fn walk_member(
    host: *const c_void,
    owner: Entity,
    name: Name,
    ns: c_int,
    out: &mut Candidates,
) {
    let at = unsafe { &*host.cast::<At<'_>>() };
    at.member(owner, unsafe { bytes(name) }, ns, out);
}

unsafe extern "C" fn walk_collapse(host: *const c_void, out: &mut Candidates) {
    let at = unsafe { &*host.cast::<At<'_>>() };
    at.lookup.index.collapse(out);
}

unsafe extern "C" fn walk_block(host: *const c_void) {
    let at = unsafe { &*host.cast::<At<'_>>() };
    at.lookup.blocked.set(true);
}

static PATH_OPS: PathOps = PathOps {
    own: walk_own,
    textual_macro: walk_macro,
    globs: walk_globs,
    external: walk_external,
    prelude: walk_prelude,
    builtin: walk_builtin,
    primitive: mori_rust_doc_is_primitive,
    parents: walk_parents,
    root_member: walk_root_member,
    member: walk_member,
    collapse: walk_collapse,
    block_import: walk_block,
};

#[repr(C)]
pub(crate) struct FindInput {
    pub(super) module: c_int,
    pub(super) segments: *const Name,
    pub(super) count: c_int,
    pub(super) global: bool,
    pub(super) mask: c_int,
    pub(super) self_entity: Entity,
    pub(super) import: c_int,
}

/// The host supplies immutable lookup tables and valid, parsed path segments.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_find(
    index: &LookupIndex,
    input: &FindInput,
    pass: c_int,
    associated: bool,
    out: &mut Found,
) -> bool {
    let lookup = Lookup {
        index,
        pass,
        associated,
        blocked: Cell::new(false),
    };
    lookup.walk(input, out);
    lookup.blocked.get()
}

/// The crate name is NUL-terminated and the host keeps the tables alive.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_find_extern(
    index: &LookupIndex,
    module: c_int,
    import: c_int,
    name: Name,
    out: &mut Found,
) {
    let lookup = Lookup {
        index,
        pass: 0,
        associated: false,
        blocked: Cell::new(false),
    };
    lookup.extern_crate(module, import, unsafe { bytes(name) }, out);
}

/// The index holds the declarations referenced by the supplied candidate set.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_collapse(
    index: &LookupIndex,
    out: &mut Candidates,
) {
    index.collapse(out);
}

/// The item ID belongs to the supplied index.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_alias_end(
    index: &LookupIndex,
    item: c_int,
) -> Entity {
    index.alias_end(item)
}

/// The input is a NUL-terminated path segment.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_is_primitive(name: Name) -> bool {
    PRIMITIVES.contains(&unsafe { bytes(name) })
}

const BUILTIN_CRATES: &[&[u8]] =
    &[b"std", b"core", b"alloc", b"proc_macro", b"test"];

const PRELUDE_TYPES: &[&[u8]] = &[
    b"Option",
    b"Result",
    b"Vec",
    b"String",
    b"Box",
    b"Some",
    b"None",
    b"Ok",
    b"Err",
    b"Send",
    b"Sized",
    b"Sync",
    b"Unpin",
    b"Copy",
    b"Drop",
    b"Fn",
    b"FnMut",
    b"FnOnce",
    b"AsyncFn",
    b"AsyncFnMut",
    b"AsyncFnOnce",
    b"AsMut",
    b"AsRef",
    b"From",
    b"Into",
    b"Clone",
    b"Default",
    b"Eq",
    b"Ord",
    b"PartialEq",
    b"PartialOrd",
    b"Extend",
    b"IntoIterator",
    b"Iterator",
    b"DoubleEndedIterator",
    b"ExactSizeIterator",
    b"ToOwned",
    b"ToString",
    b"TryFrom",
    b"TryInto",
    b"FromIterator",
    b"Future",
    b"IntoFuture",
];

const PRELUDE_VALUES: &[&[u8]] = &[
    b"Some",
    b"None",
    b"Ok",
    b"Err",
    b"drop",
    b"size_of",
    b"size_of_val",
    b"align_of",
    b"align_of_val",
];

const STD_MACROS: &[&[u8]] = &[
    b"assert",
    b"assert_eq",
    b"assert_ne",
    b"cfg",
    b"column",
    b"compile_error",
    b"concat",
    b"dbg",
    b"debug_assert",
    b"debug_assert_eq",
    b"debug_assert_ne",
    b"env",
    b"eprint",
    b"eprintln",
    b"file",
    b"format",
    b"format_args",
    b"include",
    b"include_bytes",
    b"include_str",
    b"is_x86_feature_detected",
    b"line",
    b"matches",
    b"module_path",
    b"option_env",
    b"panic",
    b"print",
    b"println",
    b"stringify",
    b"thread_local",
    b"todo",
    b"try",
    b"unimplemented",
    b"unreachable",
    b"vec",
    b"write",
    b"writeln",
    b"Clone",
    b"Copy",
    b"Debug",
    b"Default",
    b"Eq",
    b"Hash",
    b"Ord",
    b"PartialEq",
    b"PartialOrd",
    b"derive",
    b"test",
    b"bench",
    b"global_allocator",
];

const PRIMITIVES: &[&[u8]] = &[
    b"isize",
    b"i8",
    b"i16",
    b"i32",
    b"i64",
    b"i128",
    b"usize",
    b"u8",
    b"u16",
    b"u32",
    b"u64",
    b"u128",
    b"f16",
    b"f32",
    b"f64",
    b"f128",
    b"char",
    b"bool",
    b"true",
    b"false",
    b"str",
    b"&str",
    b"slice",
    b"array",
    b"tuple",
    b"unit",
    b"pointer",
    b"*const",
    b"*mut",
    b"reference",
    b"&",
    b"&mut",
    b"fn",
    b"never",
    b"!",
];
