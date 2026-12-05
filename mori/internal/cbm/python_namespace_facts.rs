//! Ordered, content-only facts for the Python namespace resolver.

use crate::ffi_output;
use crate::native_tree::{BorrowedNode, RawNode, TreeCursor};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::marker::PhantomData;
use std::ptr::{self, NonNull};

type Node<'tree> = BorrowedNode<'tree>;
type Capture<T = ()> = Result<T, Error>;
type Allocate = unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void;

#[derive(Clone, Copy)]
enum Error {
    Unsupported,
    Allocation,
    Limit,
}

// These values and the fact layout match CBMPyNamespaceFact in cbm.h.
#[repr(u32)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Kind {
    OwnDef = 1,
    ImportModule = 2,
    ImportName = 3,
    ImportStar = 4,
    Shadow = 5,
    Delete = 6,
    #[default]
    Unknown = 7,
    AllSet = 8,
    AllAppend = 9,
    AllUnknown = 10,
    AllDelete = 11,
}

#[repr(u32)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Definition {
    #[default]
    None = 0,
    Function = 1,
    Class = 2,
}

#[repr(u32)]
#[derive(Clone, Copy, Default)]
enum Sequence {
    #[default]
    None = 0,
    List = 1,
    Tuple = 2,
}

#[repr(u32)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Reason {
    #[default]
    None = 0,
    Value = 1,
    Decorated = 2,
    UnprovenClass = 3,
    Compound = 4,
    Effect = 5,
    Unsupported = 6,
    Parse = 7,
}

#[repr(transparent)]
#[derive(Clone, Copy)]
struct Name<'arena>(NonNull<c_char>, PhantomData<&'arena CStr>);

impl<'arena> Name<'arena> {
    fn bytes(self) -> &'arena [u8] {
        // SAFETY: Names point to terminated strings in the borrowed result arena.
        unsafe { CStr::from_ptr(self.0.as_ptr()).to_bytes() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Fact<'arena> {
    kind: Kind,
    definition: Definition,
    sequence: Sequence,
    reason: Reason,
    flags: u32,
    relative_level: u32,
    local: Option<Name<'arena>>,
    module: Option<Name<'arena>>,
    member: Option<Name<'arena>>,
    names: *const Name<'arena>,
    name_count: c_int,
}

impl<'arena> Fact<'arena> {
    fn shadow(local: Option<Name<'arena>>, reason: Reason) -> Self {
        Self {
            kind: Kind::Shadow,
            local,
            reason,
            ..Self::default()
        }
    }
}

struct Arena<'arena> {
    context: &'arena *mut c_void,
    allocate: Allocate,
}

impl<'arena> Arena<'arena> {
    fn alloc<T>(&self, count: usize) -> Capture<NonNull<T>> {
        let size = count
            .checked_mul(size_of::<T>())
            .filter(|&size| size <= isize::MAX as usize)
            .ok_or(Error::Limit)?;
        // SAFETY: The caller supplies an allocator for the live result arena.
        NonNull::new(unsafe { (self.allocate)(*self.context, size) }.cast())
            .ok_or(Error::Allocation)
    }

    fn copy(&self, text: &[u8]) -> Capture<Name<'arena>> {
        let size = text.len().checked_add(1).ok_or(Error::Limit)?;
        let storage = self.alloc::<c_char>(size)?;
        let bytes = storage.as_ptr().cast::<u8>();
        // SAFETY: The fresh arena allocation has room for the string and terminator.
        unsafe {
            ptr::copy_nonoverlapping(text.as_ptr(), bytes, text.len());
            bytes.add(text.len()).write(0);
            ffi_output::written(bytes, size);
        }
        Ok(Name(storage, PhantomData))
    }
}

struct Function<'tree, 'arena> {
    fact: usize,
    node: Node<'tree>,
    verdict: CallVerdict<'arena>,
}

enum CallVerdict<'arena> {
    Unchecked,
    Allowed(Vec<Name<'arena>>),
    Effect,
}

enum Binding {
    Unbound,
    Barrier,
    Fact(usize),
}

struct FactBuffer<'arena> {
    items: NonNull<Fact<'arena>>,
    len: usize,
    cap: usize,
}

impl<'arena> FactBuffer<'arena> {
    fn as_slice(&self) -> &[Fact<'arena>] {
        // SAFETY: Exactly len facts have been initialized. The empty array uses
        // a dangling, aligned sentinel before the first allocation.
        unsafe { std::slice::from_raw_parts(self.items.as_ptr(), self.len) }
    }

    fn push(&mut self, arena: &Arena<'arena>, fact: Fact<'arena>) -> Capture {
        if self.len == self.cap {
            if self.cap > c_int::MAX as usize / 2 {
                return Err(Error::Limit);
            }
            let cap = if self.cap == 0 { 8 } else { self.cap * 2 };
            let items = arena.alloc::<Fact<'_>>(cap)?;
            // SAFETY: Both arrays are aligned and the new array is disjoint.
            unsafe {
                ptr::copy_nonoverlapping(
                    self.items.as_ptr(),
                    items.as_ptr(),
                    self.len,
                );
            }
            self.items = items;
            self.cap = cap;
        }
        // SAFETY: The array has room for one more fact.
        unsafe { self.items.as_ptr().add(self.len).write(fact) };
        self.len += 1;
        Ok(())
    }
}

struct Builder<'tree, 'arena> {
    source: &'tree [u8],
    rel_path: Option<&'tree [u8]>,
    arena: Arena<'arena>,
    output: FactBuffer<'arena>,
    functions: Vec<Function<'tree, 'arena>>,
}

impl<'tree, 'arena> Builder<'tree, 'arena> {
    fn push(&mut self, fact: Fact<'arena>) -> Capture {
        self.output.push(&self.arena, fact)
    }

    fn unknown(&mut self, reason: Reason) -> Capture {
        self.push(Fact {
            kind: Kind::Unknown,
            reason,
            ..Fact::default()
        })
    }

    fn text(&self, node: Node<'_>) -> Capture<&'tree [u8]> {
        node.text(self.source)
            .filter(|text| !text.contains(&0))
            .ok_or(Error::Unsupported)
    }

    fn name(&self, node: Node<'_>, dotted: bool) -> Capture<Name<'arena>> {
        let text = self.text(node)?;
        if !identifier(text, dotted) {
            return Err(Error::Unsupported);
        }
        self.arena.copy(text)
    }

    fn capture(&mut self, root: Option<Node<'tree>>) -> Capture {
        let Some(root) = root else {
            return self.unknown(Reason::Parse);
        };

        // Resume the enclosing block after each TYPE_CHECKING consequence.
        let mut blocks = Vec::new();
        blocks.try_reserve(1).map_err(|_| Error::Allocation)?;
        blocks.push((None, root.named_children()));
        while let Some((branch, children)) = blocks.last_mut() {
            if let Some(stmt) = children.next() {
                if self.is_type_checking(stmt) {
                    if let Some(body) = stmt.field(c"consequence") {
                        blocks.try_reserve(1).map_err(|_| Error::Allocation)?;
                        blocks.push((Some(stmt), body.named_children()));
                    } else {
                        self.unknown(Reason::Compound)?;
                    }
                    continue;
                }

                let start = self.output.len;
                match self.statement(stmt) {
                    Ok(()) => {}
                    Err(Error::Unsupported) => {
                        self.output.len = start;
                        self.unknown(Reason::Unsupported)?;
                    }
                    Err(error) => return Err(error),
                }
            } else {
                let branch = *branch;
                blocks.pop();
                if let Some(branch) = branch {
                    for alt in branch.indexed_children().filter(|child| {
                        matches!(
                            child.kind().to_bytes(),
                            b"elif_clause" | b"else_clause"
                        )
                    }) {
                        self.alternative_imports(alt)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn statement(&mut self, node: Node<'tree>) -> Capture {
        match node.kind().to_bytes() {
            b"comment" | b"pass_statement" => Ok(()),
            b"import_statement" => self.import(node, false),
            b"import_from_statement" => self.import(node, true),
            b"future_import_statement" => self.future_import(node),
            b"function_definition" | b"class_definition" => {
                self.definition(node, false)
            }
            b"decorated_definition" => {
                self.definition(field(node, c"definition")?, true)
            }
            b"delete_statement" => self.delete(node, 0),
            b"expression_statement" if node.named_child_count() == 1 => {
                let expr = first_named(node)?;
                match expr.kind().to_bytes() {
                    b"assignment" | b"augmented_assignment" => {
                        self.assignment(expr)
                    }
                    b"call" if self.allowed_call(expr)? => Ok(()),
                    _ if safe_expr(Some(expr), 0) => Ok(()),
                    _ => self.unknown(Reason::Effect),
                }
            }
            b"if_statement" | b"try_statement" | b"for_statement"
            | b"while_statement" | b"with_statement" | b"match_statement" => {
                self.unknown(Reason::Compound)
            }
            _ => Err(Error::Unsupported),
        }
    }

    fn definition(&mut self, node: Node<'tree>, decorated: bool) -> Capture {
        let definition = match node.kind().to_bytes() {
            b"function_definition" => Definition::Function,
            b"class_definition" => Definition::Class,
            _ => return Err(Error::Unsupported),
        };
        let name = self.name(field(node, c"name")?, false)?;
        let function = definition == Definition::Function;
        let proven = !decorated && (function || class_safe(node));
        if !proven || (function && !signature_safe(node)) {
            self.unknown(Reason::Effect)?;
        }

        if proven {
            self.push(Fact {
                kind: Kind::OwnDef,
                local: Some(name),
                definition,
                ..Fact::default()
            })?;
            if function {
                self.functions
                    .try_reserve(1)
                    .map_err(|_| Error::Allocation)?;
                self.functions.push(Function {
                    fact: self.output.len - 1,
                    node,
                    verdict: CallVerdict::Unchecked,
                });
            }
            Ok(())
        } else {
            let reason = if decorated {
                Reason::Decorated
            } else {
                Reason::UnprovenClass
            };
            self.push(Fact::shadow(Some(name), reason))
        }
    }

    fn import_fact(
        &self,
        child: Node<'_>,
        from: bool,
        module: Option<Name<'arena>>,
        level: u32,
    ) -> Capture<Fact<'arena>> {
        let mut fact = Fact {
            kind: if from {
                Kind::ImportName
            } else {
                Kind::ImportModule
            },
            module,
            relative_level: level,
            ..Fact::default()
        };
        let kind = child.kind();
        if from && kind == c"wildcard_import" {
            fact.kind = Kind::ImportStar;
            return Ok(fact);
        }

        let alias = kind == c"aliased_import";
        let node = match kind.to_bytes() {
            b"aliased_import" => field(child, c"name")?,
            b"dotted_name" | b"identifier" => child,
            _ => return Err(Error::Unsupported),
        };
        let imported = self.name(node, !from)?;
        if from {
            fact.member = Some(imported);
        } else {
            fact.module = Some(imported);
        }
        fact.local = Some(if alias {
            self.name(field(child, c"alias")?, false)?
        } else if from {
            imported
        } else {
            fact.flags = 1; // CBM_PY_NS_IMPORT_BINDS_ROOT
            self.arena.copy(first_segment(imported.bytes()))?
        });
        Ok(fact)
    }

    fn import(&mut self, node: Node<'_>, from: bool) -> Capture {
        let module_node = if from {
            Some(field(node, c"module_name")?)
        } else {
            None
        };
        let (module, level) = if let Some(module) = module_node {
            let (level, rest) = relative_module(self.text(module)?);
            if (level == 0 || !rest.is_empty()) && !identifier(rest, true) {
                return Err(Error::Unsupported);
            }
            (Some(self.arena.copy(rest)?), level as u32)
        } else {
            (None, 0)
        };

        let start = self.output.len;
        for child in import_children(node, module_node) {
            self.push(self.import_fact(child, from, module, level)?)?;
        }
        if self.output.len == start {
            return Err(Error::Unsupported);
        }
        Ok(())
    }

    fn future_import(&mut self, node: Node<'_>) -> Capture {
        let module = self.arena.copy(b"__future__")?;
        let start = self.output.len;
        for (child, field_name) in node.child_fields() {
            if field_name == Some(c"name") {
                self.push(self.import_fact(child, true, Some(module), 0)?)?;
            }
        }
        if self.output.len == start {
            return Err(Error::Unsupported);
        }
        Ok(())
    }

    fn is_type_checking(&self, node: Node<'_>) -> bool {
        if node.kind() != c"if_statement" {
            return false;
        }
        let Some(cond) = node.field(c"condition") else {
            return false;
        };
        let name = if cond.kind() == c"attribute" {
            cond.field(c"attribute")
        } else {
            Some(cond)
        };
        name.is_some_and(|name| {
            name.kind() == c"identifier"
                && self.text(name).is_ok_and(|text| text == b"TYPE_CHECKING")
        })
    }

    // Runtime alternatives withdraw the names they bind. Wildcards and
    // unsupported imports may bind any name in the namespace.
    fn alternative_imports(&mut self, root: Node<'_>) -> Capture {
        walk(root, |node| {
            let from = match node.kind().to_bytes() {
                b"import_from_statement" => true,
                b"import_statement" => false,
                _ => return Ok(true),
            };
            let start = self.output.len;
            let barrier = match self.import(node, from) {
                Ok(()) => self.output.as_slice()[start..]
                    .iter()
                    .any(|fact| fact.kind == Kind::ImportStar),
                Err(Error::Unsupported) => true,
                Err(error) => return Err(error),
            };
            if barrier {
                self.output.len = start;
                self.unknown(Reason::Compound)?;
            } else {
                for index in start..self.output.len {
                    let shadow = Fact::shadow(
                        self.output.as_slice()[index].local,
                        Reason::Unsupported,
                    );
                    // SAFETY: The index is inside the initialized array.
                    unsafe {
                        self.output.items.as_ptr().add(index).write(shadow)
                    };
                }
            }
            Ok(false)
        })
    }

    fn assignment(&mut self, node: Node<'_>) -> Capture {
        let name = self.name(field(node, c"left")?, false)?;
        let right = node.field(c"right");
        if !safe_expr(right, 0) || !safe_expr(node.field(c"type"), 0) {
            self.unknown(Reason::Effect)?;
        }
        let Some(right) = right else {
            return Ok(()); // An annotation alone does not bind its name.
        };

        let augmented = node.kind() == c"augmented_assignment";
        if name.bytes() != b"__all__" {
            return if augmented {
                self.unknown(Reason::Unsupported)
            } else {
                self.push(Fact::shadow(Some(name), Reason::Value))
            };
        }
        if !augmented
            || node.field(c"operator").and_then(|op| self.text(op).ok())
                == Some(b"+=")
        {
            let kind = if augmented {
                Kind::AllAppend
            } else {
                Kind::AllSet
            };
            match self.all_literal(right, kind) {
                Ok(fact) => return self.push(fact),
                Err(Error::Unsupported) => {}
                Err(error) => return Err(error),
            }
        }
        self.push(Fact {
            kind: Kind::AllUnknown,
            reason: Reason::Value,
            ..Fact::default()
        })
    }

    fn all_literal(&self, node: Node<'_>, kind: Kind) -> Capture<Fact<'arena>> {
        let sequence = match node.kind().to_bytes() {
            b"list" => Sequence::List,
            b"tuple" => Sequence::Tuple,
            _ => return Err(Error::Unsupported),
        };
        let count = node.named_child_count() as usize;
        if count > c_int::MAX as usize / size_of::<Name<'_>>() {
            return Err(Error::Limit);
        }
        let names = if count == 0 {
            NonNull::dangling()
        } else {
            self.arena.alloc::<Name<'_>>(count)?
        };
        let mut used = 0;
        for child in node
            .named_children()
            .filter(|child| child.kind() != c"comment")
        {
            if child.kind() != c"string" {
                return Err(Error::Unsupported);
            }
            let text =
                plain_string(self.text(child)?).ok_or(Error::Unsupported)?;
            let name = self.arena.copy(text)?;
            // SAFETY: Filtering named children yields at most count entries.
            unsafe { names.as_ptr().add(used).write(name) };
            used += 1;
        }
        // SAFETY: The array contains exactly used initialized pointers.
        if used != 0 {
            unsafe { ffi_output::written(names.as_ptr(), used) };
        }
        Ok(Fact {
            kind,
            sequence,
            names: if used == 0 {
                ptr::null()
            } else {
                names.as_ptr()
            },
            name_count: used as c_int,
            ..Fact::default()
        })
    }

    fn delete(&mut self, node: Node<'_>, depth: usize) -> Capture {
        if depth > 2 {
            return Err(Error::Unsupported);
        }
        match node.kind().to_bytes() {
            b"identifier" => {
                let name = self.name(node, false)?;
                if name.bytes() == b"__all__" {
                    self.push(Fact {
                        kind: Kind::AllDelete,
                        ..Fact::default()
                    })
                } else {
                    self.push(Fact {
                        kind: Kind::Delete,
                        local: Some(name),
                        ..Fact::default()
                    })
                }
            }
            b"delete_statement" | b"expression_list" => {
                for child in node
                    .named_children()
                    .filter(|child| child.kind() != c"comment")
                {
                    self.delete(child, depth + 1)?;
                }
                Ok(())
            }
            _ => Err(Error::Unsupported),
        }
    }

    fn latest_binding(&self, name: &[u8]) -> Binding {
        for (index, fact) in self.output.as_slice().iter().enumerate().rev() {
            if matches!(fact.kind, Kind::Unknown | Kind::ImportStar) {
                return Binding::Barrier;
            }
            if fact.local.is_some_and(|local| local.bytes() == name) {
                return Binding::Fact(index);
            }
        }
        Binding::Unbound
    }

    fn allowed_call(&mut self, call: Node<'_>) -> Capture<bool> {
        let Some(callee) = call.field(c"function") else {
            return Ok(false);
        };
        if callee.kind() != c"identifier"
            || !self.arguments_safe(call.field(c"arguments"))
        {
            return Ok(false);
        }
        let Ok(name) = self.text(callee) else {
            return Ok(false);
        };
        let Binding::Fact(at) = self.latest_binding(name) else {
            return Ok(false);
        };
        let fact = self.output.as_slice()[at];
        if fact.kind != Kind::OwnDef || fact.definition != Definition::Function {
            return Ok(false);
        }
        let Ok(index) = self
            .functions
            .binary_search_by_key(&at, |function| function.fact)
        else {
            return Ok(false);
        };

        if matches!(self.functions[index].verdict, CallVerdict::Unchecked) {
            self.functions[index].verdict =
                match self.check_function(self.functions[index].node, at) {
                    Ok(shadows) => CallVerdict::Allowed(shadows),
                    Err(Error::Unsupported) => CallVerdict::Effect,
                    Err(error) => return Err(error),
                };
        }
        let CallVerdict::Allowed(shadows) = &self.functions[index].verdict
        else {
            return Ok(false);
        };
        for &name in shadows {
            self.output
                .push(&self.arena, Fact::shadow(Some(name), Reason::Value))?;
        }
        Ok(true)
    }

    fn arguments_safe(&self, args: Option<Node<'_>>) -> bool {
        let Some(args) = args.filter(|args| args.kind() == c"argument_list")
        else {
            return false;
        };
        args.named_children().all(|arg| {
            if safe_expr(Some(arg), 0) {
                return true;
            }
            if arg.kind() != c"call" {
                return false;
            }
            let Some(function) = arg
                .field(c"function")
                .filter(|node| node.kind() == c"identifier")
            else {
                return false;
            };
            self.text(function).is_ok_and(|name| {
                matches!(name, b"locals" | b"globals")
                    && arg
                        .field(c"arguments")
                        .is_some_and(|inner| inner.named_child_count() == 0)
                    && matches!(self.latest_binding(name), Binding::Unbound)
            })
        })
    }

    fn check_function(
        &self,
        function: Node<'_>,
        before: usize,
    ) -> Capture<Vec<Name<'arena>>> {
        let body = field(function, c"body")?;
        let (own, package) =
            self.rel_path.and_then(own_name).ok_or(Error::Unsupported)?;
        let params = self.parameters(field(function, c"parameters")?)?;
        let mut defs = Vec::new();
        defs.try_reserve(before).map_err(|_| Error::Allocation)?;
        for fact in &self.output.as_slice()[..before] {
            if (fact.kind == Kind::OwnDef
                || (fact.kind == Kind::Shadow
                    && matches!(
                        fact.reason,
                        Reason::Decorated | Reason::UnprovenClass
                    )))
                && let Some(name) = fact.local
            {
                defs.push(name.bytes());
            }
        }
        defs.sort_unstable();

        let check = CallCheck {
            own,
            package,
            params,
            defs,
        };
        let mut shadows = Vec::new();
        walk(body, |node| {
            match node.kind().to_bytes() {
                b"global_statement"
                | b"nonlocal_statement"
                | b"future_import_statement" => {
                    return Err(Error::Unsupported);
                }
                kind @ (b"import_from_statement" | b"import_statement") => {
                    self.check_body_import(
                        &check,
                        node,
                        kind == b"import_from_statement",
                        &mut shadows,
                    )?;
                    return Ok(false);
                }
                b"identifier" if check.forbidden(self.text(node)?) => {
                    return Err(Error::Unsupported);
                }
                _ => {}
            }
            Ok(true)
        })?;
        Ok(shadows)
    }

    fn parameters(&self, node: Node<'_>) -> Capture<Vec<&'tree [u8]>> {
        let mut params = Vec::new();
        params
            .try_reserve(node.named_child_count() as usize)
            .map_err(|_| Error::Allocation)?;
        for param in node.named_children() {
            let name = match param.kind().to_bytes() {
                b"comment" | b"keyword_separator" | b"positional_separator" => {
                    continue;
                }
                b"default_parameter" | b"typed_default_parameter" => {
                    field(param, c"name")?
                }
                b"typed_parameter"
                | b"list_splat_pattern"
                | b"dictionary_splat_pattern" => {
                    let inner = first_named(param)?;
                    if matches!(
                        inner.kind().to_bytes(),
                        b"list_splat_pattern" | b"dictionary_splat_pattern"
                    ) {
                        first_named(inner)?
                    } else {
                        inner
                    }
                }
                b"identifier" => param,
                _ => return Err(Error::Unsupported),
            };
            if name.kind() != c"identifier" {
                return Err(Error::Unsupported);
            }
            params.push(self.text(name)?);
        }
        Ok(params)
    }

    fn add_shadow(
        &self,
        shadows: &mut Vec<Name<'arena>>,
        name: &[u8],
    ) -> Capture {
        if !identifier(name, false) {
            return Err(Error::Unsupported);
        }
        shadows.try_reserve(1).map_err(|_| Error::Allocation)?;
        shadows.push(self.arena.copy(name)?);
        Ok(())
    }

    fn check_body_import(
        &self,
        check: &CallCheck<'_>,
        node: Node<'_>,
        from: bool,
        shadows: &mut Vec<Name<'arena>>,
    ) -> Capture {
        let module = if from {
            Some(field(node, c"module_name")?)
        } else {
            None
        };
        let mut into_package = false;
        if let Some(module) = module {
            let (level, rest) = relative_module(self.text(module)?);
            if !rest.is_empty() && !identifier(rest, true) {
                return Err(Error::Unsupported);
            }
            let own = check.path(rest)?;
            let sub = if check.package && level == 1 {
                // from . import x names the package. from .x.y import z installs x.
                into_package = rest.is_empty();
                first_segment(rest)
            } else if let Some((index, next)) = own.filter(|_| check.package) {
                if level == 0 || (level == 2 && index == 0) {
                    into_package = next.is_empty();
                    next
                } else if level > 2 {
                    return Err(Error::Unsupported);
                } else {
                    b""
                }
            } else {
                b""
            };
            if !sub.is_empty() {
                self.add_shadow(shadows, sub)?;
            }
        }

        for child in import_children(node, module) {
            let alias = child.kind() == c"aliased_import";
            let name = match child.kind().to_bytes() {
                b"aliased_import" => field(child, c"name")?,
                b"dotted_name" => child,
                _ => return Err(Error::Unsupported),
            };
            let text = self.text(name)?;
            if alias && check.forbidden(self.text(field(child, c"alias")?)?) {
                return Err(Error::Unsupported);
            }
            if from {
                if check.forbidden(text) {
                    return Err(Error::Unsupported);
                }
                if into_package {
                    self.add_shadow(shadows, text)?;
                }
            } else {
                if !identifier(text, true) {
                    return Err(Error::Unsupported);
                }
                if let Some((_, next)) = check.path(text)? {
                    if alias && next.is_empty() {
                        return Err(Error::Unsupported);
                    }
                    if check.package && !next.is_empty() {
                        self.add_shadow(shadows, next)?;
                    }
                }
            }
        }
        Ok(())
    }
}

struct CallCheck<'a> {
    own: &'a [u8],
    package: bool,
    params: Vec<&'a [u8]>,
    defs: Vec<&'a [u8]>,
}

impl CallCheck<'_> {
    fn forbidden(&self, name: &[u8]) -> bool {
        reaches_namespace(name)
            || name == self.own
            || self.params.contains(&name)
            || self.defs.binary_search(&name).is_ok()
    }

    // Find the first segment naming this module and the segment after it.
    fn path<'a>(&self, text: &'a [u8]) -> Capture<Option<(usize, &'a [u8])>> {
        let mut segments =
            text.split(|&byte| byte == b'.').enumerate().peekable();
        let mut own = None;
        while let Some((index, segment)) = segments.next() {
            if reaches_namespace(segment) {
                return Err(Error::Unsupported);
            }
            if own.is_none() && segment == self.own {
                own = Some((
                    index,
                    segments.peek().map_or(&[][..], |&(_, next)| next),
                ));
            }
        }
        Ok(own)
    }
}

fn field<'tree>(node: Node<'tree>, name: &CStr) -> Capture<Node<'tree>> {
    node.field(name).ok_or(Error::Unsupported)
}

fn first_named(node: Node<'_>) -> Capture<Node<'_>> {
    node.named_children().next().ok_or(Error::Unsupported)
}

fn import_children<'tree>(
    node: Node<'tree>,
    module: Option<Node<'tree>>,
) -> impl Iterator<Item = Node<'tree>> {
    node.named_children().filter(move |child| {
        !module.is_some_and(|module| child.same_as(module))
            && child.kind() != c"comment"
    })
}

fn walk(
    root: Node<'_>,
    mut visit: impl FnMut(Node<'_>) -> Capture<bool>,
) -> Capture {
    // SAFETY: The borrowed root keeps the tree live through the walk.
    let mut cursor = unsafe { TreeCursor::new(*root.as_raw()) };
    loop {
        let raw = cursor.node();
        // SAFETY: Each visited node belongs to the borrowed tree.
        let node = unsafe { Node::from_root(&raw) };
        if visit(node)? && cursor.first_child() {
            continue;
        }
        while !cursor.next_sibling() {
            if !cursor.parent() {
                return Ok(());
            }
        }
    }
}

fn identifier(text: &[u8], dotted: bool) -> bool {
    let mut initial = true;
    for &byte in text {
        if dotted && byte == b'.' && !initial {
            initial = true;
        } else if byte == b'_'
            || byte.is_ascii_alphabetic()
            || (!initial && byte.is_ascii_digit())
        {
            initial = false;
        } else {
            return false;
        }
    }
    !initial
}

fn first_segment(text: &[u8]) -> &[u8] {
    &text[..text
        .iter()
        .position(|&byte| byte == b'.')
        .unwrap_or(text.len())]
}

fn relative_module(text: &[u8]) -> (usize, &[u8]) {
    let level = text.iter().take_while(|&&byte| byte == b'.').count();
    (level, &text[level..])
}

fn plain_string(text: &[u8]) -> Option<&[u8]> {
    let (&quote, rest) = text.split_first()?;
    let (&end, value) = rest.split_last()?;
    (matches!(quote, b'\'' | b'"')
        && end == quote
        && !value
            .iter()
            .any(|&byte| matches!(byte, b'\\' | b'\n' | b'\r') || byte == quote))
    .then_some(value)
}

fn literal_string(node: Node<'_>) -> bool {
    let without_field = |node: Node<'_>| {
        node.kind() == c"string"
            && !node
                .named_children()
                .any(|child| child.kind() == c"interpolation")
    };
    if node.kind() != c"concatenated_string" {
        return without_field(node);
    }
    let mut parts = node
        .named_children()
        .filter(|child| child.kind() != c"comment")
        .peekable();
    parts.peek().is_some() && parts.all(without_field)
}

fn safe_expr(node: Option<Node<'_>>, depth: usize) -> bool {
    let Some(node) = node else {
        return true;
    };
    if depth >= 64 {
        return false;
    }
    match node.kind().to_bytes() {
        b"identifier" | b"integer" | b"float" | b"true" | b"false" | b"none"
        | b"comment" => true,
        b"string" | b"concatenated_string" => literal_string(node),
        b"tuple"
        | b"list"
        | b"parenthesized_expression"
        | b"parameters"
        | b"default_parameter"
        | b"typed_parameter"
        | b"typed_default_parameter"
        | b"list_splat_pattern"
        | b"dictionary_splat_pattern"
        | b"type" => node
            .named_children()
            .all(|child| safe_expr(Some(child), depth + 1)),
        _ => false,
    }
}

fn signature_safe(node: Node<'_>) -> bool {
    safe_expr(node.field(c"parameters"), 0)
        && safe_expr(node.field(c"return_type"), 0)
}

fn class_safe(node: Node<'_>) -> bool {
    node.field(c"superclasses").is_none()
        && node.field(c"body").is_some_and(|body| {
            body.named_children()
                .all(|child| match child.kind().to_bytes() {
                    b"pass_statement" | b"comment" => true,
                    b"function_definition" => signature_safe(child),
                    b"expression_statement"
                        if child.named_child_count() == 1 =>
                    {
                        first_named(child).is_ok_and(literal_string)
                    }
                    _ => false,
                })
        })
}

fn own_name(path: &[u8]) -> Option<(&[u8], bool)> {
    let mut parts = path.rsplitn(2, |&byte| byte == b'/');
    let file = parts.next()?;
    let stem = &file[..file.iter().rposition(|&byte| byte == b'.')?];
    let package = stem == b"__init__";
    let own = if package {
        parts.next()?.rsplit(|&byte| byte == b'/').next()?
    } else {
        stem
    };
    identifier(own, false).then_some((own, package))
}

fn reaches_namespace(name: &[u8]) -> bool {
    matches!(
        name,
        b"globals"
            | b"vars"
            | b"locals"
            | b"exec"
            | b"eval"
            | b"setattr"
            | b"delattr"
            | b"__import__"
            | b"sys"
            | b"importlib"
            | b"__name__"
            | b"__dict__"
            | b"__globals__"
            | b"__builtins__"
            | b"builtins"
            | b"__self__"
            | b"inspect"
            | b"f_globals"
            | b"f_locals"
            | b"f_back"
            | b"gc"
    )
}

/// Capture namespace facts into C's result arena. A null root represents a parse error.
///
/// # Safety
/// C supplies live source and optional path bytes, a live tree for a nonnull
/// root, a result arena allocator, and writable output fields.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_python_namespace_facts(
    root: RawNode,
    source: *const u8,
    source_len: usize,
    rel_path: *const c_char,
    context: *mut c_void,
    allocate: Allocate,
    items: *mut *mut Fact<'_>,
    count: *mut c_int,
    capacity: *mut c_int,
) -> u32 {
    // SAFETY: C validates the source length and keeps the inputs and arena live.
    let source = unsafe { std::slice::from_raw_parts(source, source_len) };
    let rel_path = (!rel_path.is_null())
        .then(|| unsafe { CStr::from_ptr(rel_path).to_bytes() });
    let root_node = (!root.is_null()).then(|| unsafe { Node::from_root(&root) });
    let mut builder = Builder {
        source,
        rel_path,
        arena: Arena {
            context: &context,
            allocate,
        },
        output: FactBuffer {
            items: NonNull::dangling(),
            len: 0,
            cap: 0,
        },
        functions: Vec::new(),
    };
    if let Err(error) = builder.capture(root_node) {
        return match error {
            Error::Unsupported => 1, // CBM_PY_NS_FAILURE_INVALID_INPUT
            Error::Allocation => 2,  // CBM_PY_NS_FAILURE_ALLOCATION
            Error::Limit => 3,       // CBM_PY_NS_FAILURE_LIMIT
        };
    }
    if builder.output.len != 0 {
        // SAFETY: C supplies writable fields and the exported arena range is initialized.
        unsafe {
            ffi_output::written(
                builder.output.items.as_ptr(),
                builder.output.len,
            );
            ffi_output::write(items, builder.output.items.as_ptr().cast());
            ffi_output::write(count, builder.output.len as c_int);
            ffi_output::write(capacity, builder.output.cap as c_int);
        }
    }
    0
}
