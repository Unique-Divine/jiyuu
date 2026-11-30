//! Read Rust source scope records into the native resolver's arena and tables.

use std::ffi::{CStr, c_char, c_int};
use std::{mem, ptr, slice};

use crate::native_type_registry::{Arena, cbm_arena_alloc};

use super::rust_doc_lines::{Note, Scope};
use super::rust_doc_path::Entity;
use super::rust_doc_reference::ParsedPath;

const NOT_FOUND: c_int = -1;
const MAX_FIELDS: usize = 9;

type Name = *const c_char;

#[derive(Default)]
#[repr(C)]
pub(crate) struct Counts {
    pub(super) modules: c_int,
    pub(super) decls: c_int,
    pub(super) items: c_int,
    pub(super) members: c_int,
    pub(super) impls: c_int,
    pub(super) imports: c_int,
    pub(super) maybes: c_int,
    pub(super) locals: c_int,
    pub(super) unowned: c_int,
    pub(super) macro_uses: c_int,
    pub(super) macro_decls: c_int,
}

#[repr(C)]
pub(crate) struct SourceFile {
    pub(super) rel_path: Name,
    pub(super) item_prefix: Name,
    pub(super) module_qn: Name,
    pub(super) kind: c_int,
    pub(super) test_path: bool,
    pub(super) broken: bool,
    pub(super) fresh: bool,
    pub(super) roots_top: bool,
    pub(super) in_lib: bool,
    pub(super) err_line: u32,
    pub(super) mod_base: c_int,
    pub(super) nmods: c_int,
    pub(super) decl_first: c_int,
    pub(super) decl_count: c_int,
    pub(super) item_first: c_int,
    pub(super) item_count: c_int,
    pub(super) root_pkg: c_int,
    pub(super) pkg: c_int,
    pub(super) roots: [c_int; 4],
    pub(super) nroots: c_int,
    pub(super) scope_first: c_int,
    pub(super) scope_count: c_int,
    pub(super) local_first: c_int,
    pub(super) local_count: c_int,
    pub(super) unowned_first: c_int,
    pub(super) unowned_count: c_int,
    pub(super) span_first: c_int,
    pub(super) span_count: c_int,
    pub(super) test_first: c_int,
    pub(super) test_count: c_int,
}

#[repr(C)]
pub(super) struct ModuleRow {
    pub(super) file: c_int,
    pub(super) parent: c_int,
    pub(super) name: Name,
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) vis: u8,
    pub(super) cfg_test: bool,
    pub(super) path_attr: bool,
    pub(super) product: bool,
    pub(super) bind_first: c_int,
    pub(super) bind_count: c_int,
    pub(super) glob_first: c_int,
    pub(super) glob_count: c_int,
    pub(super) named_first: c_int,
    pub(super) named_count: c_int,
    pub(super) attach_first: c_int,
    pub(super) attach_count: c_int,
}

#[repr(C)]
pub(super) struct DeclRow {
    pub(super) module: c_int,
    pub(super) name: Name,
    pub(super) path: Name,
    pub(super) vis: u8,
    pub(super) cfg_test: bool,
    pub(super) cond_path: bool,
    pub(super) child: c_int,
}

#[repr(C)]
pub(super) struct ItemRow {
    pub(super) file: c_int,
    pub(super) module: c_int,
    pub(super) name: Name,
    pub(super) kind: u8,
    pub(super) vis: u8,
    pub(super) test: bool,
    pub(super) macro_export: bool,
    pub(super) derives: Name,
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) label: u8,
    pub(super) suffix: Name,
    pub(super) alias: Name,
    pub(super) alias_ent: Entity,
    pub(super) member_first: c_int,
    pub(super) member_count: c_int,
    pub(super) impl_first: c_int,
    pub(super) impl_count: c_int,
}

#[repr(C)]
pub(super) struct MemberRow {
    pub(super) file: c_int,
    pub(super) module: c_int,
    pub(super) owner: c_int,
    pub(super) owner_test: bool,
    pub(super) name: Name,
    pub(super) kind: u8,
    pub(super) label: u8,
    pub(super) suffix: Name,
    pub(super) seq: c_int,
}

#[repr(C)]
pub(super) struct ImplRow {
    pub(super) file: c_int,
    pub(super) module: c_int,
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) self_path: Name,
    pub(super) trait_path: Name,
    pub(super) self_ent: Entity,
    pub(super) trait_ent: Entity,
    pub(super) member_first: c_int,
    pub(super) member_count: c_int,
}

#[repr(C)]
pub(super) struct ImportRow {
    pub(super) file: c_int,
    pub(super) module: c_int,
    pub(super) vis: u8,
    pub(super) kind: u8,
    pub(super) local: Name,
    pub(super) segments: *mut Name,
    pub(super) count: c_int,
    pub(super) global: bool,
    spread: bool,
    state: c_int,
    done_pass: c_int,
    pub(super) seq: c_int,
    resolved: [Entity; 3],
}

impl ImportRow {
    pub(super) fn is_resolved(&self) -> bool {
        self.state == 1
    }

    pub(super) fn is_ready(&self, pass: c_int) -> bool {
        self.is_resolved() && (pass == 0 || self.done_pass < pass)
    }

    pub(super) fn entity(&self, namespace: usize) -> Entity {
        self.resolved[namespace]
    }

    pub(super) fn spreads_weak_result(&self) -> bool {
        self.spread
    }

    pub(super) fn finish(
        &mut self,
        resolved: [Entity; 3],
        pass: c_int,
        weak: bool,
    ) {
        self.resolved = resolved;
        self.state = 1;
        self.done_pass = pass;
        self.spread = self.kind == b'b' && weak;
    }
}

#[repr(C)]
pub(super) struct RefRow {
    pub(super) module: c_int,
    pub(super) seq: c_int,
    pub(super) index: c_int,
}

#[repr(C)]
pub(super) struct MacroDecl {
    pub(super) name: Name,
    pub(super) macro_name: Name,
}

#[repr(C)]
pub(super) struct MacroUse {
    pub(super) module: c_int,
    pub(super) macro_name: Name,
}

#[repr(C)]
pub(super) struct Table<T> {
    pub(super) rows: *mut T,
    pub(super) len: c_int,
}

impl<T> Table<T> {
    // The count pass reserved one slot for every record that can reach here.
    unsafe fn push(&mut self, row: T) {
        unsafe { self.rows.add(self.len as usize).write(row) };
        self.len += 1;
    }
}

#[repr(C)]
pub(crate) struct ScopeTables {
    pub(super) arena: *mut Arena,
    pub(super) oom: bool,
    pub(super) modules: *mut ModuleRow,
    pub(super) decls: Table<DeclRow>,
    pub(super) items: Table<ItemRow>,
    pub(super) members: Table<MemberRow>,
    pub(super) impls: Table<ImplRow>,
    pub(super) imports: Table<ImportRow>,
    pub(super) maybes: Table<RefRow>,
    pub(super) maybe_names: *mut Name,
    pub(super) macro_uses: Table<MacroUse>,
    pub(super) macro_decls: Table<MacroDecl>,
    pub(super) scopes: Table<Scope>,
    pub(super) locals: Table<Note>,
    pub(super) unowned: Table<Note>,
}

impl ScopeTables {
    pub(super) fn alloc<T>(&mut self, count: usize) -> *mut T {
        let size = (count * mem::size_of::<T>()).max(1);
        let result = unsafe { cbm_arena_alloc(self.arena, size) }.cast::<T>();
        self.oom |= result.is_null();
        result
    }

    fn copy_string(&mut self, source: &CStr) -> *mut c_char {
        let len = source.to_bytes_with_nul().len();
        let result = self.alloc::<c_char>(len);
        if !result.is_null() {
            unsafe { ptr::copy_nonoverlapping(source.as_ptr(), result, len) };
        }
        result
    }
}

fn plain(name: &CStr) -> Name {
    match name.to_bytes() {
        [b'r', b'#', rest @ ..] if !rest.is_empty() => {
            // SAFETY: The prefix is present. The C string pointer includes the NUL.
            unsafe { name.as_ptr().add(2) }
        }
        _ => name.as_ptr(),
    }
}

fn first_byte(text: &CStr) -> u8 {
    text.to_bytes_with_nul()[0]
}

fn optional(text: &CStr, missing: &[u8]) -> Name {
    if text.to_bytes() == missing {
        ptr::null()
    } else {
        text.as_ptr()
    }
}

fn number(text: &CStr) -> u32 {
    unsafe { libc::strtoul(text.as_ptr(), ptr::null_mut(), 10) as u32 }
}

fn node(field: &CStr, name: &CStr) -> (u8, Name) {
    match field.to_bytes() {
        [label, b'=', ..] if *label != b'!' => (*label, name.as_ptr()),
        [label, b':', suffix @ ..] if *label != b'!' && !suffix.is_empty() => {
            // SAFETY: The prefix is present. The C string pointer includes the NUL.
            (*label, unsafe { field.as_ptr().add(2) })
        }
        _ => (0, ptr::null()),
    }
}

fn is_type(kind: u8) -> bool {
    matches!(kind, b'S' | b'E' | b'U' | b'R' | b'A')
}

fn is_manifest(scope: &[u8]) -> bool {
    scope
        .split(|&byte| byte == b'\n')
        .nth(1)
        .is_some_and(|line| line == b"C")
}

/// The input is null or one NUL-terminated scope blob.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_scope_is_manifest(
    scope: Name,
) -> bool {
    !scope.is_null() && is_manifest(unsafe { CStr::from_ptr(scope) }.to_bytes())
}

/// The input is null or one NUL-terminated scope blob.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_source_scope(scope: Name) -> Name {
    if scope.is_null() {
        return ptr::null();
    }
    let bytes = unsafe { CStr::from_ptr(scope) }.to_bytes();
    if (bytes == b"rs1" || bytes.starts_with(b"rs1\n")) && !is_manifest(bytes) {
        scope
    } else {
        ptr::null()
    }
}

/// The input is null or one NUL-terminated Rust scope blob.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_scope_count(
    blob: Name,
    counts: &mut Counts,
) {
    if blob.is_null() {
        return;
    }
    let blob = unsafe { CStr::from_ptr(blob) }.to_bytes();
    for line in blob.split(|&byte| byte == b'\n') {
        match line.first() {
            Some(b'V') => counts.macro_uses += 1,
            Some(b'W') => {
                counts.macro_decls +=
                    1 + line.iter().filter(|&&byte| byte == b',').count()
                        as c_int;
            }
            Some(b'N') => counts.modules += 1,
            Some(b'D') => counts.decls += 1,
            Some(b'T') => counts.items += 1,
            Some(b'M') => counts.members += 1,
            Some(b'I') => counts.impls += 1,
            Some(b'U') => counts.imports += 1,
            Some(b'Q') => counts.maybes += 1,
            Some(b'P') => counts.locals += 1,
            Some(b'Z') => counts.unowned += 1,
            _ => {}
        }
    }
}

struct Fields {
    starts: [*mut c_char; MAX_FIELDS],
    count: usize,
}

impl Fields {
    fn new(line: &mut [u8]) -> Self {
        let mut result = Self {
            starts: [ptr::null_mut(); MAX_FIELDS],
            count: 1,
        };
        let start = line.as_mut_ptr().cast::<c_char>();
        result.starts[0] = start;
        for offset in 0..line.len() {
            if result.count == MAX_FIELDS {
                break;
            }
            let byte = unsafe { start.add(offset) };
            if unsafe { *byte } == b'\t' as c_char {
                unsafe { byte.write(0) };
                result.starts[result.count] = unsafe { byte.add(1) };
                result.count += 1;
            }
        }
        result
    }

    fn get(&self, index: usize) -> &CStr {
        debug_assert!(index < self.count);
        unsafe { CStr::from_ptr(self.starts[index]) }
    }
}

#[derive(Clone, Copy)]
enum Owner {
    Item(c_int),
    Impl(c_int),
}

struct Reader<'a> {
    tables: &'a mut ScopeTables,
    file: &'a mut SourceFile,
    file_id: c_int,
    next_mod: c_int,
    owner: Option<Owner>,
    owner_module: c_int,
    owner_test: bool,
}

impl Reader<'_> {
    fn module(&self, field: &CStr) -> Option<c_int> {
        let mut end = ptr::null_mut();
        let id = unsafe { libc::strtol(field.as_ptr(), &mut end, 10) };
        if ptr::eq(end, field.as_ptr())
            || unsafe { *end } != 0
            || id < 0
            || id >= self.file.nmods.into()
        {
            None
        } else {
            Some(self.file.mod_base + id as c_int)
        }
    }

    fn module_field(
        &mut self,
        fields: &Fields,
        count: usize,
        field: usize,
    ) -> Option<c_int> {
        let module = (fields.count == count)
            .then(|| self.module(fields.get(field)))
            .flatten();
        self.file.broken |= module.is_none();
        module
    }

    fn read_module(&mut self, fields: &Fields) {
        let Some(parent) = self.module_field(fields, 7, 2) else {
            return;
        };
        let flags = fields.get(5).to_bytes();
        let module = self.file.mod_base + self.next_mod;
        if number(fields.get(1)) as c_int != self.next_mod
            || self.next_mod >= self.file.nmods
            || parent >= module
            || flags.is_empty()
        {
            self.file.broken = true;
            return;
        }
        self.next_mod += 1;
        let row = unsafe { &mut *self.tables.modules.add(module as usize) };
        row.parent = parent;
        row.start = number(fields.get(3));
        row.end = number(fields.get(4));
        row.vis = flags[0];
        row.cfg_test = flags[1..].contains(&b't');
        row.path_attr = flags[1..].contains(&b'c');
        row.name = plain(fields.get(6));
    }

    fn read_decl(&mut self, fields: &Fields) {
        let Some(module) = self.module_field(fields, 5, 1) else {
            return;
        };
        let flags = fields.get(2).to_bytes();
        if flags.is_empty() {
            self.file.broken = true;
            return;
        }
        let row = DeclRow {
            module,
            name: plain(fields.get(3)),
            path: optional(fields.get(4), b"-"),
            vis: flags[0],
            cfg_test: flags[1..].contains(&b't'),
            cond_path: flags[1..].contains(&b'c'),
            child: NOT_FOUND,
        };
        self.file.decl_count += 1;
        unsafe { self.tables.decls.push(row) };
    }

    fn read_import(&mut self, fields: &Fields) {
        let Some(module) = self.module_field(fields, 6, 1) else {
            return;
        };
        let mut row = ImportRow {
            file: self.file_id,
            module,
            vis: first_byte(fields.get(2)),
            kind: first_byte(fields.get(3)),
            local: plain(fields.get(4)),
            segments: ptr::null_mut(),
            count: 0,
            global: false,
            spread: false,
            state: 0,
            done_pass: 0,
            seq: self.tables.imports.len,
            resolved: [Entity::default(); 3],
        };
        if let Some(path) = ParsedPath::parse(fields.get(5)) {
            row.segments = self.tables.alloc(path.count as usize);
            row.global = path.global;
            if !row.segments.is_null() {
                for (i, segment) in path.names().enumerate() {
                    let segment = unsafe { CStr::from_ptr(segment) };
                    let owned = self.tables.copy_string(segment);
                    unsafe { row.segments.add(i).write(owned) };
                }
                row.count = path.count;
            }
        }
        unsafe { self.tables.imports.push(row) };
    }

    fn push_scope(&mut self, scope: Scope) {
        unsafe { self.tables.scopes.push(scope) };
        self.file.scope_count += 1;
    }

    fn read_item(&mut self, fields: &Fields) {
        self.owner = None;
        let Some(module) = self.module_field(fields, 9, 1) else {
            return;
        };
        let flags = fields.get(4).to_bytes();
        if flags.is_empty() {
            self.file.broken = true;
            return;
        }
        let start = number(fields.get(2));
        let end = number(fields.get(3));
        let kind = first_byte(fields.get(5));
        let name = fields.get(6);
        let (label, suffix) = node(fields.get(7), name);
        let extra = optional(fields.get(8), b"-");
        let test = flags[1..].contains(&b't');
        let row = ItemRow {
            file: self.file_id,
            module,
            name: plain(name),
            kind,
            vis: flags[0],
            test,
            macro_export: flags[1..].contains(&b'e'),
            derives: if matches!(kind, b'S' | b'E' | b'U') {
                extra
            } else {
                ptr::null()
            },
            start,
            end,
            label,
            suffix,
            alias: if kind == b'A' { extra } else { ptr::null() },
            alias_ent: Entity::default(),
            member_first: self.tables.members.len,
            member_count: 0,
            impl_first: 0,
            impl_count: 0,
        };
        let item = self.tables.items.len;
        unsafe { self.tables.items.push(row) };
        self.file.item_count += 1;
        self.owner = Some(Owner::Item(item));
        self.owner_module = module;
        self.owner_test = test;
        if self.file.fresh && is_type(kind) {
            self.push_scope(Scope {
                start,
                end,
                item,
                impl_id: NOT_FOUND,
            });
        }
    }

    fn read_impl(&mut self, fields: &Fields) {
        self.owner = None;
        let Some(module) = self.module_field(fields, 6, 1) else {
            return;
        };
        let start = number(fields.get(2));
        let end = number(fields.get(3));
        let row = ImplRow {
            file: self.file_id,
            module,
            start,
            end,
            self_path: optional(fields.get(4), b"?"),
            trait_path: optional(fields.get(5), b"-"),
            self_ent: Entity::default(),
            trait_ent: Entity::default(),
            member_first: self.tables.members.len,
            member_count: 0,
        };
        let impl_id = self.tables.impls.len;
        unsafe { self.tables.impls.push(row) };
        self.owner = Some(Owner::Impl(impl_id));
        self.owner_module = module;
        self.owner_test = false;
        if self.file.fresh {
            self.push_scope(Scope {
                start,
                end,
                item: NOT_FOUND,
                impl_id,
            });
        }
    }

    fn read_member(&mut self, fields: &Fields) {
        let owner = match self.owner {
            Some(Owner::Item(item)) if fields.count == 5 => {
                unsafe {
                    (*self.tables.items.rows.add(item as usize)).member_count +=
                        1
                };
                item
            }
            Some(Owner::Impl(impl_id)) if fields.count == 5 => {
                unsafe {
                    (*self.tables.impls.rows.add(impl_id as usize))
                        .member_count += 1
                };
                -impl_id - 1
            }
            _ => {
                self.file.broken = true;
                return;
            }
        };
        let name = fields.get(3);
        let (label, suffix) = node(fields.get(4), name);
        let row = MemberRow {
            file: self.file_id,
            module: self.owner_module,
            owner,
            owner_test: self.owner_test,
            name: plain(name),
            kind: first_byte(fields.get(2)),
            label,
            suffix,
            seq: self.tables.members.len,
        };
        unsafe { self.tables.members.push(row) };
    }

    fn read_maybe(&mut self, fields: &Fields) {
        let Some(module) = self.module_field(fields, 3, 1) else {
            return;
        };
        let index = self.tables.maybes.len;
        unsafe {
            self.tables
                .maybe_names
                .add(index as usize)
                .write(plain(fields.get(2)));
            self.tables.maybes.push(RefRow {
                module,
                seq: index,
                index,
            });
        }
    }

    fn read_macro_use(&mut self, fields: &Fields) {
        let Some(module) = self.module_field(fields, 3, 1) else {
            return;
        };
        unsafe {
            self.tables.macro_uses.push(MacroUse {
                module,
                macro_name: plain(fields.get(2)),
            });
        }
    }

    fn read_macro_decls(&mut self, fields: &Fields) {
        if fields.count != 3 {
            self.file.broken = true;
            return;
        }
        let macro_name = plain(fields.get(1));
        let names = fields.starts[2];
        let len = unsafe { CStr::from_ptr(names) }.to_bytes().len();
        let mut start = 0;
        for end in 0..len {
            let at = unsafe { names.add(end) };
            if unsafe { *at } == b',' as c_char {
                unsafe { at.write(0) };
                let name = plain(unsafe { CStr::from_ptr(names.add(start)) });
                unsafe {
                    self.tables.macro_decls.push(MacroDecl { name, macro_name })
                };
                start = end + 1;
            }
        }
        if start < len {
            let name = plain(unsafe { CStr::from_ptr(names.add(start)) });
            unsafe {
                self.tables.macro_decls.push(MacroDecl { name, macro_name })
            };
        }
    }

    fn read_note(&mut self, fields: &Fields, local: bool) {
        if fields.count != 3 || !self.file.fresh {
            return;
        }
        let note = Note {
            line: number(fields.get(1)),
            text: fields.get(2).as_ptr(),
        };
        if local {
            unsafe { self.tables.locals.push(note) };
            self.file.local_count += 1;
        } else {
            unsafe { self.tables.unowned.push(note) };
            self.file.unowned_count += 1;
        }
    }

    fn read_record(&mut self, line: &mut [u8]) {
        let tag = line[0];
        let fields = Fields::new(line);
        match tag {
            b'B' => self.file.broken = true,
            b'E' if fields.count == 2 && self.file.fresh => {
                self.file.err_line = number(fields.get(1));
            }
            b'N' => self.read_module(&fields),
            b'D' => self.read_decl(&fields),
            b'U' => self.read_import(&fields),
            b'T' => self.read_item(&fields),
            b'I' => self.read_impl(&fields),
            b'M' => self.read_member(&fields),
            b'Q' => self.read_maybe(&fields),
            b'V' => self.read_macro_use(&fields),
            b'W' => self.read_macro_decls(&fields),
            b'P' => self.read_note(&fields, true),
            b'Z' => self.read_note(&fields, false),
            _ => {}
        }
    }
}

/// The source scope and tables belong to one index build. The counting pass
/// reserved the table buffers, and the arena keeps copied strings alive.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rust_doc_scope_read(
    tables: &mut ScopeTables,
    file: &mut SourceFile,
    file_id: c_int,
    blob: Name,
) {
    file.decl_first = tables.decls.len;
    file.item_first = tables.items.len;
    file.scope_first = tables.scopes.len;
    file.local_first = tables.locals.len;
    file.unowned_first = tables.unowned.len;
    if blob.is_null() {
        file.broken = true;
        return;
    }
    let blob = unsafe { CStr::from_ptr(blob) };
    let len = blob.to_bytes_with_nul().len();
    let copy = tables.copy_string(blob).cast::<u8>();
    if copy.is_null() {
        file.broken = true;
        return;
    }
    let mut reader = Reader {
        tables,
        file,
        file_id,
        next_mod: 1,
        owner: None,
        owner_module: 0,
        owner_test: false,
    };
    let data = unsafe { slice::from_raw_parts_mut(copy, len) };
    for line in data.split_inclusive_mut(|&byte| byte == b'\n').skip(1) {
        let last = line.len() - 1;
        line[last] = 0;
        if line[0] != 0 {
            reader.read_record(line);
        }
    }
    reader.file.broken |= reader.next_mod != reader.file.nmods;
}

#[cfg(test)]
mod tests {
    use super::{node, plain};
    use std::ffi::{CStr, CString};

    #[test]
    fn scope_strings_keep_their_terminators() {
        let raw_name = CString::new("r#type").unwrap();
        let plain_name = plain(&raw_name);
        assert_eq!(unsafe { CStr::from_ptr(plain_name) }, c"type");

        let field = CString::new("M:Data.work").unwrap();
        let (label, suffix) = node(&field, c"work");
        assert_eq!(label, b'M');
        assert_eq!(unsafe { CStr::from_ptr(suffix) }, c"Data.work");
    }
}
