//! Match Python import syntax against the graph's import rows.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{TYPE_NAMED, Type, cbm_type_named};
use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{Arena, TypeRegistry, cbm_arena_alloc};
use crate::node_helpers::cbm_arena_strndup;
use crate::python_module_lookup::mori_py_canonical_import;

type Name = *const c_char;
type Context = *mut c_void;
type Qualify = unsafe extern "C" fn(*mut Arena, Name, Name) -> Name;

const UNKNOWN: c_int = 0;
const DIRECT: c_int = 1;
const ALIASED: c_int = 2;
const FROM: c_int = 3;
const UNCLASSIFIED: c_int = 5;

#[repr(C)]
struct Match {
    count: c_int,
    kind: c_int,
    canonical: Name,
}

impl Match {
    fn add(&mut self, kind: c_int, canonical: Name) {
        self.count += 1;
        if self.count == 1 {
            self.kind = kind;
            self.canonical = canonical;
        }
    }
}

#[repr(C)]
struct Source {
    arena: *mut Arena,
    bytes: *const u8,
    len: c_int,
}

struct File<'a> {
    arena: *mut Arena,
    source: &'a [u8],
    qualify: Qualify,
}

pub(crate) fn module(statement: Node<'_>) -> Option<Node<'_>> {
    statement.field(c"module_name").or_else(|| {
        statement.named_children().find(|child| {
            matches!(
                child.kind().to_bytes(),
                b"dotted_name" | b"relative_import"
            )
        })
    })
}

fn has_boundary_suffix(name: &CStr, suffix: &CStr) -> bool {
    let suffix = suffix.to_bytes();
    let dots = suffix.iter().take_while(|&&byte| byte == b'.').count();
    let suffix = &suffix[dots..];
    !suffix.is_empty()
        && name
            .to_bytes()
            .strip_suffix(suffix)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with(b"."))
}

fn copy_text(arena: *mut Arena, text: &[u8]) -> Name {
    // SAFETY: The C allocator copies this live source slice into the arena.
    unsafe { cbm_arena_strndup(arena.cast(), text.as_ptr().cast(), text.len()) }
}

fn matches_root(name: &CStr, root: &CStr) -> bool {
    name.to_bytes()
        .strip_prefix(root.to_bytes())
        .is_some_and(|tail| tail.is_empty() || tail.starts_with(b"."))
}

fn inferred_from_style(local: &CStr, qn: &CStr) -> bool {
    qn.to_bytes()
        .strip_suffix(local.to_bytes())
        .is_some_and(|prefix| prefix.ends_with(b"."))
}

impl File<'_> {
    fn copy(&self, node: Option<Node<'_>>) -> Name {
        node.and_then(|node| node.text(self.source))
            .map_or(ptr::null(), |text| copy_text(self.arena, text))
    }

    fn matches(&self, node: Option<Node<'_>>, expected: &CStr) -> bool {
        node.and_then(|node| node.text(self.source)) == Some(expected.to_bytes())
    }

    fn canonical_from(
        &self,
        statement: Node<'_>,
        imported: Option<Node<'_>>,
        incoming: &CStr,
    ) -> Name {
        let Some(imported) = imported else {
            return ptr::null();
        };
        let member = self.copy(Some(imported));
        let source_module = self.copy(module(statement));
        // SAFETY: Non-null text was copied as a live C string.
        unsafe {
            if member.is_null() || *member == 0 {
                return ptr::null();
            }
            let suffix = if source_module.is_null() {
                None
            } else {
                let bytes = CStr::from_ptr(source_module).to_bytes();
                let dots =
                    bytes.iter().take_while(|&&byte| byte == b'.').count();
                (dots < bytes.len())
                    .then(|| CStr::from_ptr(source_module.add(dots)))
            };
            let full = suffix.map_or(member, |suffix| {
                (self.qualify)(self.arena, suffix.as_ptr(), member)
            });
            if full.is_null() {
                return ptr::null();
            }
            if has_boundary_suffix(incoming, CStr::from_ptr(full)) {
                return incoming.as_ptr();
            }
            if suffix
                .is_some_and(|suffix| !has_boundary_suffix(incoming, suffix))
            {
                return ptr::null();
            }
            (self.qualify)(self.arena, incoming.as_ptr(), member)
        }
    }

    fn match_item(
        &self,
        statement: Node<'_>,
        item: Node<'_>,
        from_import: bool,
        local: &CStr,
        qn: &CStr,
        result: &mut Match,
    ) {
        let aliased = item.kind() == c"aliased_import";
        if !aliased
            && !matches!(item.kind().to_bytes(), b"identifier" | b"dotted_name")
        {
            return;
        }
        let name = if aliased {
            item.field(c"name")
        } else {
            Some(item)
        };
        let matches = if aliased {
            self.matches(item.field(c"alias"), local)
        } else if from_import {
            self.matches(Some(item), local)
        } else {
            let path = self.copy(Some(item));
            // SAFETY: A present path is the arena's NUL-terminated copy.
            !path.is_null()
                && matches_root(unsafe { CStr::from_ptr(path) }, local)
        };
        if !matches {
            return;
        }
        if from_import {
            let canonical = self.canonical_from(statement, name, qn);
            if canonical.is_null() {
                result.add(UNCLASSIFIED, qn.as_ptr());
            } else {
                result.add(FROM, canonical);
            }
        } else {
            let path = self.copy(name);
            // SAFETY: A present spelling is the arena's NUL-terminated copy.
            let kind = if !path.is_null()
                && has_boundary_suffix(qn, unsafe { CStr::from_ptr(path) })
            {
                if aliased { ALIASED } else { DIRECT }
            } else {
                UNCLASSIFIED
            };
            result.add(kind, qn.as_ptr());
        }
    }
}

/// # Safety
/// C supplies the source for both nodes, their live tree, and an initialized
/// match record. The local name and qualified path are live C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_import_match_item(
    source: *const Source,
    statement: *const RawNode,
    item: *const RawNode,
    from_import: bool,
    local: Name,
    qn: Name,
    result: *mut Match,
    qualify: Qualify,
) {
    // SAFETY: The host owns the nodes, the result slot, the source and arena.
    unsafe {
        let source = &*source;
        let bytes = source_bytes(source);
        File {
            arena: source.arena,
            source: bytes,
            qualify,
        }
        .match_item(
            Node::from_root(&*statement),
            Node::from_root(&*item),
            from_import,
            CStr::from_ptr(local),
            CStr::from_ptr(qn),
            &mut *result,
        );
    }
}

unsafe extern "C" {
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_type_module(arena: *mut Arena, name: Name) -> Type;
}

fn bind_dotted_prefixes(
    arena: *mut Arena,
    context: Context,
    qn: &CStr,
    native: &BindNative,
) {
    let name = qn.to_bytes();
    let mut short = 0;
    for (i, &byte) in name.iter().enumerate() {
        if byte != b'.' {
            continue;
        }
        let prefix = copy_text(arena, &name[..i]);
        if prefix.is_null() {
            return;
        }
        // SAFETY: The leaf begins within the arena-owned prefix or at its NUL.
        unsafe {
            let local = prefix.add(short);
            if cbm_type_is_unknown((native.scope_type)(context, local)) {
                let module = cbm_type_module(arena, prefix);
                (native.bind)(context, local, module, ptr::null());
            }
        }
        short = i + 1;
    }
}

#[repr(C)]
struct BindNative {
    exact_callable: unsafe extern "C" fn(Context, Name) -> Name,
    bind: unsafe extern "C" fn(Context, Name, Type, Name),
    scope_type: unsafe extern "C" fn(Context, Name) -> Type,
}

/// # Safety
/// C supplies the live import row, callbacks, and owning context and arena.
/// Both spellings are null or live C strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_bind_import(
    context: Context,
    arena: *mut Arena,
    registry: *const TypeRegistry,
    local: Name,
    canonical: &mut Name,
    kind: c_int,
    synthetic_fallback: bool,
    native: *const BindNative,
) {
    if local.is_null() || canonical.is_null() {
        return;
    }
    // SAFETY: The host lends this row and keeps both names alive.
    unsafe {
        let native = &*native;
        let local = CStr::from_ptr(local);
        if local == c"*" {
            return;
        }
        let qn = CStr::from_ptr(*canonical);
        let from_style =
            kind == FROM || (kind == UNKNOWN && inferred_from_style(local, qn));
        let (name, named) = match kind {
            DIRECT => (local, false),
            ALIASED => (qn, false),
            _ => (qn, from_style || qn.to_bytes().contains(&b'.')),
        };
        let mut ty = if named {
            cbm_type_named(arena.cast(), name.as_ptr())
        } else {
            cbm_type_module(arena, name.as_ptr())
        };
        let mut target = qn.as_ptr();
        if (*ty).kind == TYPE_NAMED {
            ffi_output::written(target, qn.to_bytes_with_nul().len());
            let binding = mori_py_canonical_import(arena, registry, target);
            if !binding.target.is_null() {
                target = binding.target;
                ffi_output::write(canonical, target);
                ty = cbm_type_named(arena.cast(), target);
            } else if binding.module {
                ty = cbm_type_module(arena, target);
            }
        }
        let callable = if from_style {
            (native.exact_callable)(context, target)
        } else {
            ptr::null()
        };
        (native.bind)(context, local.as_ptr(), ty, callable);
        if kind == DIRECT || synthetic_fallback {
            bind_dotted_prefixes(arena, context, CStr::from_ptr(target), native);
        }
    }
}

const AMBIGUOUS: c_int = 4;

impl Match {
    const EMPTY: Self = Self {
        count: 0,
        kind: UNKNOWN,
        canonical: ptr::null(),
    };

    fn classification(&self, qn: &mut Name) -> c_int {
        match self.count {
            0 => UNCLASSIFIED,
            1 => {
                if self.kind == FROM && !self.canonical.is_null() {
                    *qn = self.canonical;
                }
                self.kind
            }
            _ => AMBIGUOUS,
        }
    }
}

fn from_import(statement: Node<'_>) -> Option<bool> {
    match statement.kind().to_bytes() {
        b"import_from_statement" => Some(true),
        b"import_statement" => Some(false),
        _ => None,
    }
}

type Work = unsafe extern "C" fn();
type FileImport = unsafe extern "C" fn(
    Context,
    *const RawNode,
    *const RawNode,
    bool,
    Name,
    bool,
) -> bool;

impl File<'_> {
    fn visit_statement(
        &self,
        statement: Node<'_>,
        local: &CStr,
        qn: &CStr,
        result: &mut Match,
        work: Work,
    ) {
        let Some(from) = from_import(statement) else {
            return;
        };
        let module = if from { module(statement) } else { None };
        for item in statement.named_children() {
            // SAFETY: The native callback records one visit for the current file.
            unsafe { work() };
            if module.is_some_and(|module| item.same_as(module)) {
                continue;
            }
            self.match_item(statement, item, from, local, qn, result);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_import_scan_statement(
    source: &Source,
    statement: &RawNode,
    local: Name,
    qn: Name,
    result: &mut Match,
    qualify: Qualify,
    work: Work,
) {
    if statement.is_null() || local.is_null() || qn.is_null() {
        return;
    }
    // SAFETY: The native resolver lends its source, tree, and strings.
    unsafe {
        let file = File {
            arena: source.arena,
            source: source_bytes(source),
            qualify,
        };
        file.visit_statement(
            Node::from_root(statement),
            CStr::from_ptr(local),
            CStr::from_ptr(qn),
            result,
            work,
        );
    }
}

unsafe fn source_bytes(source: &Source) -> &[u8] {
    if source.bytes.is_null() || source.len <= 0 {
        &[]
    } else {
        // SAFETY: C supplies the live source for both native tree nodes.
        unsafe { std::slice::from_raw_parts(source.bytes, source.len as usize) }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_import_join_items(
    join: Context,
    source: &Source,
    statement: &RawNode,
    from: bool,
    module_list: bool,
    file: FileImport,
) -> bool {
    // SAFETY: The statement and source borrow the native resolver's tree.
    let (statement, bytes) =
        unsafe { (Node::from_root(statement), source_bytes(source)) };
    let module = if from { module(statement) } else { None };
    let narrow = statement.named_child_count() < 64;
    let indexed = narrow.then(|| {
        statement
            .indexed_children()
            .filter(|child| child.is_named())
    });
    let wide = (!narrow).then(|| statement.named_children());
    for item in indexed
        .into_iter()
        .flatten()
        .chain(wide.into_iter().flatten())
    {
        if module.is_some_and(|module| item.same_as(module)) {
            continue;
        }
        let alias = item.kind().to_bytes() == b"aliased_import";
        let name = if alias {
            item.field(c"alias")
        } else if matches!(
            item.kind().to_bytes(),
            b"identifier" | b"dotted_name"
        ) {
            Some(item)
        } else {
            None
        };
        let Some(text) = name.and_then(|name| name.text(bytes)) else {
            continue;
        };
        // Preserve the complete spelling and every dotted direct-import prefix.
        let full = copy_text(source.arena, text);
        if full.is_null() {
            return false;
        }
        let store = |name| {
            // SAFETY: Rows borrow this live tree and use the join's arena-owned spelling.
            unsafe {
                file(
                    join,
                    statement.as_raw(),
                    item.as_raw(),
                    from,
                    name,
                    module_list,
                )
            }
        };
        if !alias && !from {
            // SAFETY: The arena copy is a terminated spelling, as read by the native index.
            let spelling = unsafe { CStr::from_ptr(full) }.to_bytes();
            for (dot, _) in spelling
                .iter()
                .enumerate()
                .filter(|(_, byte)| **byte == b'.')
            {
                let prefix = copy_text(source.arena, &spelling[..dot]);
                if prefix.is_null() || !store(prefix) {
                    return false;
                }
            }
        }
        if !store(full) {
            return false;
        }
    }
    // SAFETY: The native join uses a NULL item and name to record the statement itself.
    unsafe {
        file(
            join,
            statement.as_raw(),
            &RawNode::NULL,
            from,
            ptr::null(),
            false,
        )
    }
}

#[repr(C)]
struct JoinItem {
    statement: RawNode,
    item: RawNode,
    from_import: bool,
}

#[repr(C)]
struct ClassifyNative {
    join_state: unsafe extern "C" fn(Context, *const c_void) -> c_int,
    join_file: unsafe extern "C" fn(Context, *const RawNode, bool, bool) -> bool,
    join_first: unsafe extern "C" fn(Context, *const c_void, Name) -> c_int,
    join_next: unsafe extern "C" fn(Context, c_int) -> c_int,
    join_item: unsafe extern "C" fn(Context, c_int) -> *const JoinItem,
    work: Work,
    qualify: Qualify,
}

impl ClassifyNative {
    unsafe fn cache_statement(
        &self,
        context: Context,
        raw: &RawNode,
        module_list: bool,
    ) -> bool {
        // SAFETY: The native index and the statement both borrow the live file walk.
        unsafe {
            match (self.join_state)(context, raw.identity()) {
                -1 => false,
                0 => from_import(Node::from_root(raw)).is_some_and(|from| {
                    ffi_output::written(raw, 1);
                    (self.join_file)(context, raw, from, module_list)
                }),
                _ => true,
            }
        }
    }

    unsafe fn match_join(
        &self,
        file: &File<'_>,
        context: Context,
        scope: *const c_void,
        local: &CStr,
        qn: &CStr,
        result: &mut Match,
    ) {
        // SAFETY: The native index borrows this file's tree and owns all item rows.
        unsafe {
            (self.work)();
            let mut row = (self.join_first)(context, scope, local.as_ptr());
            while row >= 0 && result.count < 2 {
                (self.work)();
                let item = &*(self.join_item)(context, row);
                file.match_item(
                    Node::from_root(&item.statement),
                    Node::from_root(&item.item),
                    item.from_import,
                    local,
                    qn,
                    result,
                );
                row = (self.join_next)(context, row);
            }
        }
    }

    unsafe fn classify_statement(
        &self,
        file: &File<'_>,
        context: Context,
        statement: &RawNode,
        local: &CStr,
        qn: &mut Name,
    ) -> c_int {
        if statement.is_null() || qn.is_null() {
            return UNKNOWN;
        }
        let mut result = Match::EMPTY;
        // SAFETY: The statement and strings are live in this file's tree and arena.
        unsafe {
            let path = CStr::from_ptr(*qn);
            if self.cache_statement(context, statement, false) {
                self.match_join(
                    file,
                    context,
                    statement.identity(),
                    local,
                    path,
                    &mut result,
                );
            } else {
                file.visit_statement(
                    Node::from_root(statement),
                    local,
                    path,
                    &mut result,
                    self.work,
                );
            }
        }
        result.classification(qn)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_classify_imports(
    context: Context,
    source: &Source,
    root: &RawNode,
    rows: &ImportRows,
    join_available: bool,
    native: &ClassifyNative,
) {
    if rows.count <= 0 {
        return;
    }
    // SAFETY: C lends the file's tree, source, arena and initialized import arrays.
    unsafe {
        let mut have_root = !root.is_null();
        let mut statements: &[RawNode] = &[];
        if have_root {
            let root = Node::from_root(root);
            let count = root.named_child_count() as usize;
            if count > 0 {
                let items: *mut RawNode = cbm_arena_alloc(
                    source.arena,
                    count * std::mem::size_of::<RawNode>(),
                )
                .cast();
                have_root = !items.is_null();
                if have_root {
                    let mut written = 0;
                    for statement in root.named_children() {
                        if from_import(statement).is_some() {
                            items.add(written).write(*statement.as_raw());
                            written += 1;
                        }
                    }
                    statements = std::slice::from_raw_parts(items, written);
                }
            }
        }

        let joined = have_root
            && join_available
            && statements.iter().all(|statement| {
                native.cache_statement(context, statement, true)
            });
        let file = File {
            arena: source.arena,
            source: source_bytes(source),
            qualify: native.qualify,
        };
        for index in 0..rows.count as usize {
            let local = rows.names.add(index).read();
            let mut qn = rows.canonical.add(index).read();
            if local.is_null() || qn.is_null() {
                continue;
            }
            let kind = if !have_root {
                UNKNOWN
            } else {
                let mut result = Match::EMPTY;
                let spelling = CStr::from_ptr(local);
                let path = CStr::from_ptr(qn);
                if joined {
                    native.match_join(
                        &file,
                        context,
                        ptr::null(),
                        spelling,
                        path,
                        &mut result,
                    );
                } else {
                    for statement in statements {
                        file.visit_statement(
                            Node::from_root(statement),
                            spelling,
                            path,
                            &mut result,
                            native.work,
                        );
                    }
                }
                result.classification(&mut qn)
            };
            ffi_output::write(rows.canonical.add(index), qn);
            if !rows.kinds.is_null() {
                ffi_output::write(rows.kinds.add(index), kind as u8);
            }
        }
    }
}

#[repr(C)]
struct ImportRows {
    names: *const Name,
    canonical: *mut Name,
    kinds: *mut u8,
    count: c_int,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_bind_imports_for_root(
    context: Context,
    source: &Source,
    root: &RawNode,
    rows: &ImportRows,
    joined: bool,
    native: &ClassifyNative,
    bind_index: unsafe extern "C" fn(Context, c_int, bool),
) {
    // SAFETY: C owns the tree, source, context, and row arrays until this walk returns.
    unsafe {
        mori_py_classify_imports(context, source, root, rows, joined, native);
        for row in 0..rows.count {
            bind_index(context, row, root.is_null());
        }
    }
}

#[repr(C)]
struct ReplayNative {
    first: unsafe extern "C" fn(Context, Name) -> c_int,
    next: unsafe extern "C" fn(*const c_void, Name, c_int) -> c_int,
    bind_unknown: unsafe extern "C" fn(Context, Name),
    bind_index: unsafe extern "C" fn(Context, c_int, bool),
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_replay_import_local(
    context: Context,
    source: &Source,
    statement: &RawNode,
    local: Name,
    consumed: *mut u8,
    rows: &ImportRows,
    classify: &ClassifyNative,
    native: &ReplayNative,
) {
    if context.is_null() || local.is_null() {
        return;
    }
    // SAFETY: The native file lends the statement, its live arena strings, and its import rows.
    unsafe {
        let spelling = CStr::from_ptr(local);
        if spelling.to_bytes().is_empty() {
            return;
        }
        (native.bind_unknown)(context, local);
        if rows.count > 0 && consumed.is_null() {
            return;
        }

        let file = File {
            arena: source.arena,
            source: source_bytes(source),
            qualify: classify.qualify,
        };
        let mut selected = None;
        let mut conflicting = false;
        let mut previous = None;
        let indices = std::iter::from_fn(|| {
            let row = match previous {
                None => (native.first)(context, local),
                Some(previous) => {
                    (native.next)(context.cast_const(), local, previous)
                }
            };
            previous = Some(row);
            (row >= 0).then_some(row)
        });
        for row in indices {
            let index = row as usize;
            if !consumed.is_null() && consumed.add(index).read() != 0 {
                continue;
            }
            let name = rows.names.add(index).read();
            let mut canonical = rows.canonical.add(index).read();
            if name.is_null()
                || canonical.is_null()
                || CStr::from_ptr(name) != spelling
            {
                continue;
            }
            let kind = classify.classify_statement(
                &file,
                context,
                statement,
                spelling,
                &mut canonical,
            );
            if !matches!(kind, DIRECT | ALIASED | FROM) {
                continue;
            }
            if let Some((_, old, old_kind)) = selected {
                if kind != old_kind
                    || CStr::from_ptr(canonical) != CStr::from_ptr(old)
                {
                    conflicting = true;
                }
            } else {
                selected = Some((row, canonical, kind));
            }
        }
        if let Some((row, canonical, kind)) = selected
            && !conflicting
        {
            let index = row as usize;
            ffi_output::write(rows.canonical.add(index), canonical);
            if !rows.kinds.is_null() {
                ffi_output::write(rows.kinds.add(index), kind as u8);
            }
            if !consumed.is_null() {
                ffi_output::write(consumed.add(index), 1);
            }
            (native.bind_index)(context, row, false);
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_import_local_name(
    source: &Source,
    item: &RawNode,
    from_import: bool,
) -> Name {
    // SAFETY: This node borrows the call's live source and tree.
    unsafe {
        let item = Node::from_root(item);
        let (name, dotted_root) = match item.kind().to_bytes() {
            b"aliased_import" => (item.field(c"alias"), false),
            b"identifier" | b"dotted_name" => (Some(item), !from_import),
            _ => return ptr::null(),
        };
        let Some(text) = name.and_then(|node| node.text(source_bytes(source)))
        else {
            return ptr::null();
        };
        let name = copy_text(source.arena, text);
        if !name.is_null()
            && dotted_root
            && let Some(dot) = CStr::from_ptr(name)
                .to_bytes()
                .iter()
                .position(|&byte| byte == b'.')
        {
            ffi_output::write(name.cast_mut().add(dot), 0);
        }
        name
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_classify_import_match(
    result: &Match,
    qn: &mut Name,
) -> c_int {
    let kind = result.classification(qn);
    // SAFETY: The canonical-name slot is initialized on return.
    unsafe { ffi_output::written(qn, 1) };
    kind
}

#[repr(C)]
struct Imported {
    index: c_int,
    qn: Name,
}

type NextImport = unsafe extern "C" fn(Context, Name, c_int) -> c_int;

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_find_imported(
    context: Context,
    name: Name,
    mut previous: c_int,
    rows: &ImportRows,
    next: NextImport,
) -> Imported {
    const NOT_FOUND: Imported = Imported {
        index: -1,
        qn: ptr::null(),
    };
    if name.is_null() {
        return NOT_FOUND;
    }

    // SAFETY: C supplies an arena-owned spelling and index. The columns each
    // cover count rows, and the kind column may be absent.
    unsafe {
        let name = CStr::from_ptr(name);
        loop {
            let index = next(context, name.as_ptr(), previous);
            if index < 0 || index >= rows.count {
                return NOT_FOUND;
            }
            previous = index;
            let local = rows.names.add(index as usize).read();
            let qn = rows.canonical.add(index as usize).read();
            if local.is_null() || qn.is_null() || CStr::from_ptr(local) != name {
                continue;
            }
            let kind = if rows.kinds.is_null() {
                UNKNOWN
            } else {
                c_int::from(rows.kinds.add(index as usize).read())
            };
            if kind == FROM
                || (kind == UNKNOWN
                    && inferred_from_style(name, CStr::from_ptr(qn)))
            {
                return Imported { index, qn };
            }
        }
    }
}
