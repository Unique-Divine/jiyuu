//! Per-file Perl call and coderef resolution over the borrowed Tree-sitter tree.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::null;

use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_strndup,
    cbm_registry_lookup_func, cbm_registry_lookup_method,
    cbm_registry_lookup_symbol,
};
use crate::perl_packages::Packages;

const WALK_LIMIT: usize = 512;
const EVAL_LIMIT: usize = 8;
const PARENT_SCAN_LIMIT: usize = 6;
const CONFIDENCE: f32 = 0.95;

type Node<'tree> = BorrowedNode<'tree>;

#[repr(C)]
pub(crate) struct FileResult {
    _opaque: [u8; 0],
}

#[repr(C)]
struct FuncInfo {
    qualified_name: *const c_char,
    receiver_type: *const c_char,
    named_return: *const c_char,
}

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_perl_lsp_func_info(func: *const RegisteredFunc) -> FuncInfo;
    fn cbm_perl_lsp_push_call(
        arena: *mut Arena,
        result: *mut FileResult,
        caller: *const c_char,
        callee: *const c_char,
        strategy: *const c_char,
        confidence: f32,
        reference: bool,
        start: u32,
        end: u32,
    );
    fn cbm_perl_lsp_push_usage(
        arena: *mut Arena,
        result: *mut FileResult,
        caller: *const c_char,
        name: *const c_char,
        start: u32,
        end: u32,
    );
}

fn lookup_key(text: &CStr) -> *const c_char {
    // SAFETY: The entire terminated string is initialized, including Rust-owned keys.
    unsafe {
        cbm_ffi_mark_written(text.as_ptr().cast(), text.count_bytes() + 1);
    }
    text.as_ptr()
}

fn c_string(text: &[u8]) -> CString {
    CString::new(text).expect("Perl names are truncated at their first NUL")
}

fn is_string(kind: &[u8]) -> bool {
    matches!(kind, b"string_literal" | b"interpolated_string_literal")
}

fn is_bareword(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"bareword" | b"package" | b"autoquoted_bareword" | b"_bareword"
    )
}

fn is_function_call(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"function_call_expression" | b"ambiguous_function_call_expression"
    )
}

fn is_subroutine(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"subroutine_declaration_statement" | b"method_declaration_statement"
    )
}

fn unquote(text: &[u8]) -> Option<&[u8]> {
    match text {
        [quote @ (b'\'' | b'"'), inner @ .., end] if quote == end => Some(inner),
        _ => None,
    }
}

fn strip_sigil(text: &[u8]) -> &[u8] {
    match text {
        [b'$' | b'@' | b'%' | b'&' | b'*', rest @ ..] => rest,
        _ => text,
    }
}

fn nonempty(text: &[u8]) -> Option<&[u8]> {
    (!text.is_empty()).then_some(text)
}

fn named_child<'tree>(node: Node<'tree>, kind: &CStr) -> Option<Node<'tree>> {
    node.named_children().find(|child| child.kind() == kind)
}

fn decl_target(node: Node<'_>) -> Node<'_> {
    if node.kind() == c"variable_declaration" {
        node.field(c"variable").unwrap_or(node)
    } else {
        node
    }
}

fn assignment_in_statement(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind().to_bytes() {
        b"expression_statement" => named_child(node, c"assignment_expression")
            .or_else(|| {
                named_child(node, c"variable_declaration")
                    .and_then(|decl| named_child(decl, c"assignment_expression"))
            }),
        b"variable_declaration" => named_child(node, c"assignment_expression"),
        b"assignment_expression" => Some(node),
        _ => None,
    }
}

fn is_ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_invocant(text: &[u8]) -> bool {
    text.windows(5).any(|word| word == b"$_[0]")
        || text.windows(5).enumerate().any(|(index, word)| {
            word == b"shift"
                && !(index > 0 && is_ident(text[index - 1]))
                && !text.get(index + 5).copied().is_some_and(is_ident)
        })
}

fn split_qualified(name: &[u8]) -> Option<(&[u8], &[u8])> {
    // The C scan skips both colons before searching for the next separator.
    let mut offset = 0;
    while let Some(next) =
        name[offset..].windows(2).position(|pair| pair == b"::")
    {
        offset += next + 2;
    }
    (offset != 0).then(|| (&name[..offset - 2], &name[offset..]))
}

fn perl_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t'..=b'\r')
}

enum Visit<'tree> {
    Node(Node<'tree>, usize),
    LeaveSub(*const c_char),
}

struct Resolver<'file> {
    source: &'file [u8],
    module: Option<&'file CStr>,
    arena: *mut Arena,
    result: *mut FileResult,
    registry: *const TypeRegistry,
    packages: Packages,
    package: &'file [u8],
    package_scopes: Vec<(usize, &'file [u8])>,
    imports: HashMap<&'file [u8], CString>,
    scopes: Vec<HashMap<&'file [u8], &'file [u8]>>,
    caller: *const c_char,
}

impl<'file> Resolver<'file> {
    fn text(&self, node: Node<'_>) -> &'file [u8] {
        // The legacy text helpers pass NUL-terminated strings to strcmp/strlen.
        let bytes = node.text(self.source).unwrap_or_default();
        bytes.split(|&byte| byte == 0).next().unwrap_or_default()
    }

    fn field_text(&self, node: Node<'_>, field: &CStr) -> Option<&'file [u8]> {
        nonempty(self.text(node.field(field)?))
    }

    fn package_name(&self, node: Node<'_>) -> Option<&'file [u8]> {
        let name = node
            .field(c"name")
            .or_else(|| named_child(node, c"package"))?;
        nonempty(self.text(name))
    }

    fn set_package(&mut self, node: Node<'_>) {
        if let Some(package) = self.package_name(node) {
            if let Some(block) = named_child(node, c"block") {
                self.package_scopes.push((block.range().end, self.package));
            }
            self.package = package;
        }
    }

    fn leave_packages_before(&mut self, node: Node<'_>) {
        if self.package_scopes.is_empty() {
            return;
        }
        // Both walks visit nodes in source order. End the innermost
        // package's scope before the first node outside its block.
        let start = node.range().start;
        while let Some(&(end, previous)) = self.package_scopes.last() {
            if start < end {
                break;
            }
            self.package = previous;
            self.package_scopes.pop();
        }
    }

    fn resolve_package_name(&self, name: &'file [u8]) -> &'file [u8] {
        if name == b"__PACKAGE__" {
            self.package
        } else {
            name
        }
    }

    fn exact(&self, qn: &CStr) -> Option<*const RegisteredFunc> {
        // SAFETY: The registry and the input key remain live through the lookup.
        let func =
            unsafe { cbm_registry_lookup_func(self.registry, lookup_key(qn)) };
        (!func.is_null()).then_some(func)
    }

    fn symbol(
        &self,
        package: &CStr,
        name: &CStr,
    ) -> Option<*const RegisteredFunc> {
        // SAFETY: The registry borrows both terminated keys for this call.
        let func = unsafe {
            cbm_registry_lookup_symbol(
                self.registry,
                lookup_key(package),
                lookup_key(name),
            )
        };
        (!func.is_null()).then_some(func)
    }

    fn method(
        &self,
        package: &[u8],
        name: &CStr,
        super_call: bool,
    ) -> Option<*const RegisteredFunc> {
        self.packages.lookup(
            &c_string(package),
            name,
            super_call,
            |qn| self.exact(qn),
            |package, method| {
                // SAFETY: The registry and both lookup keys are live for this call.
                let func = unsafe {
                    cbm_registry_lookup_method(
                        self.registry,
                        lookup_key(package),
                        lookup_key(method),
                    )
                };
                (!func.is_null()).then_some(func)
            },
        )
    }

    fn function(
        &self,
        name: &[u8],
    ) -> Option<(*const RegisteredFunc, &'static CStr)> {
        if let Some((package, short_name)) = split_qualified(name) {
            let short_name = c_string(short_name);
            let target = self
                .method(package, &short_name, false)
                .or_else(|| self.symbol(&c_string(package), &short_name))?;
            return Some((target, c"perl_static_call"));
        }
        if let Some(target) =
            self.imports.get(name).and_then(|qn| self.exact(qn))
        {
            return Some((target, c"perl_imported_function"));
        }
        let target = self.symbol(self.module?, &c_string(name))?;
        Some((target, c"perl_function_local"))
    }

    fn func_info(&self, target: *const RegisteredFunc) -> FuncInfo {
        // SAFETY: All targets come from the live registry in this resolver.
        unsafe { cbm_perl_lsp_func_info(target) }
    }

    fn return_type(&self, target: *const RegisteredFunc) -> Option<&'file [u8]> {
        let named = self.func_info(target).named_return;
        // SAFETY: A non-null return name belongs to the registry, which lives through the walk.
        (!named.is_null()).then(|| unsafe { CStr::from_ptr(named).to_bytes() })
    }

    fn emit(
        &mut self,
        target: *const RegisteredFunc,
        strategy: &'static CStr,
        site: Node<'_>,
    ) {
        let callee = self.func_info(target).qualified_name;
        if self.caller.is_null() || callee.is_null() {
            return;
        }
        let range = site.range();
        // SAFETY: The result arena owns the caller and the registry owns the callee.
        // Strategy strings have static storage. The result is exclusive to this walk.
        unsafe {
            cbm_perl_lsp_push_call(
                self.arena,
                self.result,
                self.caller,
                callee,
                lookup_key(strategy),
                CONFIDENCE,
                strategy == c"perl_coderef",
                range.start as u32,
                range.end as u32,
            );
        }
    }

    fn eval_bless(&self, call: Node<'_>) -> Option<&'file [u8]> {
        if self.field_text(call, c"function")? != b"bless" {
            return None;
        }
        let args = call.field(c"arguments").unwrap_or(call);
        let class = args
            .named_children()
            .filter(|node| node.kind() != c"function")
            .nth(1);
        let Some(class) = class else {
            return nonempty(self.package);
        };
        let kind = class.kind().to_bytes();
        let text = self.text(class);
        if is_string(kind) {
            nonempty(unquote(text)?).map(|name| self.resolve_package_name(name))
        } else if is_bareword(kind) && text != b"__PACKAGE__" {
            nonempty(text).map(|name| self.resolve_package_name(name))
        } else {
            nonempty(self.package)
        }
    }

    fn receiver(&self, node: Node<'_>, depth: usize) -> Option<&'file [u8]> {
        if is_bareword(node.kind().to_bytes()) {
            nonempty(self.text(node)).map(|name| self.resolve_package_name(name))
        } else {
            self.eval(node, depth)
        }
    }

    fn eval_method(&self, call: Node<'_>, depth: usize) -> Option<&'file [u8]> {
        let method = self.field_text(call, c"method")?;
        let invocant = call.field(c"invocant")?;
        let kind = invocant.kind().to_bytes();
        if method == b"new" {
            let name = if is_bareword(kind) {
                nonempty(self.text(invocant))
            } else if is_string(kind) {
                unquote(self.text(invocant)).and_then(nonempty)
            } else {
                None
            };
            if let Some(name) = name {
                return Some(self.resolve_package_name(name));
            }
        }
        let class = self.receiver(invocant, depth)?;
        self.return_type(self.method(class, &c_string(method), false)?)
    }

    fn eval(&self, node: Node<'_>, depth: usize) -> Option<&'file [u8]> {
        if depth >= EVAL_LIMIT {
            return None;
        }
        let depth = depth + 1;
        match node.kind().to_bytes() {
            b"scalar" | b"scalar_variable" => {
                let name = strip_sigil(self.text(node));
                self.scopes
                    .iter()
                    .rev()
                    .find_map(|scope| scope.get(name).copied())
            }
            b"method_call_expression" => self.eval_method(node, depth),
            kind if is_function_call(kind) => {
                self.eval_bless(node).or_else(|| {
                    let (target, _) =
                        self.function(self.field_text(node, c"function")?)?;
                    self.return_type(target)
                })
            }
            b"assignment_expression" => self.eval(node.field(c"right")?, depth),
            b"variable_declaration" => {
                self.eval(named_child(node, c"assignment_expression")?, depth)
            }
            b"parenthesized_expression" | b"list_expression" => {
                self.eval(node.named_children().next()?, depth)
            }
            _ => None,
        }
    }

    fn scalar_target(&self, assign: Node<'_>) -> Option<&'file [u8]> {
        let var = decl_target(assign.field(c"left")?);
        matches!(var.kind().to_bytes(), b"scalar" | b"scalar_variable")
            .then(|| strip_sigil(self.text(var)))
    }

    fn bind(&mut self, name: &'file [u8], class: &'file [u8]) {
        self.scopes
            .last_mut()
            .expect("file scope is always present")
            .insert(name, class);
    }

    fn observe_assignment(&mut self, assign: Node<'_>) {
        if let Some(name) = self.scalar_target(assign).and_then(nonempty)
            && let Some(class) =
                assign.field(c"right").and_then(|node| self.eval(node, 0))
        {
            self.bind(name, class);
        }
    }

    fn infer_invocant(&mut self, body: Node<'_>) {
        let Some(package) = nonempty(self.package) else {
            return;
        };
        for stmt in body.named_children() {
            let Some(assign) = assignment_in_statement(stmt) else {
                continue;
            };
            if let Some(name) = self.scalar_target(assign)
                && assign
                    .field(c"right")
                    .is_some_and(|right| is_invocant(self.text(right)))
            {
                if !name.is_empty() {
                    self.bind(name, package);
                }
                break;
            }
        }
    }

    fn exact_coderef_name(&self, node: Node<'_>) -> Option<&'file [u8]> {
        let text = self.text(node);
        let start = text.iter().position(|&byte| !perl_space(byte))?;
        let name = &text[start..];
        let name = name.strip_prefix(b"\\&")?;
        let first = *name.first()?;
        if !(first.is_ascii_alphabetic() || first == b'_') {
            return None;
        }
        let end = name
            .iter()
            .position(|&byte| !(is_ident(byte) || byte == b':'))
            .unwrap_or(name.len());
        name[end..]
            .iter()
            .copied()
            .all(perl_space)
            .then_some(&name[..end])
    }

    fn emit_coderef(&mut self, node: Node<'_>) {
        if let Some(name) = self.exact_coderef_name(node)
            && let Some((target, _)) = self.function(name)
        {
            self.emit(target, c"perl_coderef", node);
        }
    }

    fn resolve_function(&mut self, call: Node<'_>) {
        if let Some(args) = call.field(c"arguments") {
            match args.kind().to_bytes() {
                b"refgen_expression" => self.emit_coderef(args),
                b"list_expression" => {
                    for arg in args
                        .named_children()
                        .filter(|arg| arg.kind() == c"refgen_expression")
                    {
                        self.emit_coderef(arg);
                    }
                }
                _ => {}
            }
        }

        if let Some(name) = self.field_text(call, c"function")
            && name != b"bless"
            && let Some((target, strategy)) = self.function(name)
        {
            self.emit(target, strategy, call);
        }
    }

    fn resolve_method(&mut self, call: Node<'_>) {
        let Some(method) = self.field_text(call, c"method") else {
            return;
        };
        if let Some(method) = method.strip_prefix(b"SUPER::") {
            if !method.is_empty()
                && let Some(target) =
                    self.method(self.package, &c_string(method), true)
            {
                self.emit(target, c"perl_method_super", call);
            }
            return;
        }

        let Some(invocant) = call.field(c"invocant") else {
            return;
        };
        if let Some(class) = self.receiver(invocant, 0)
            && let Some(target) = self.method(class, &c_string(method), false)
        {
            let receiver = self.func_info(target).receiver_type;
            // SAFETY: A non-null receiver is a terminated string owned by the registry.
            let same = !receiver.is_null()
                && unsafe { CStr::from_ptr(receiver).to_bytes() == class };
            let strategy = if !same {
                c"perl_method_inherited"
            } else if is_bareword(invocant.kind().to_bytes()) {
                c"perl_method_static"
            } else {
                c"perl_method_typed"
            };
            self.emit(target, strategy, call);
        }
    }

    fn observe_coderef(&mut self, node: Node<'_>) {
        if self.caller.is_null() {
            return;
        }
        if let Some(parent) = node.parent() {
            let container = if parent.kind() == c"list_expression" {
                parent
            } else {
                node
            };
            if let Some(call) = container.parent()
                && is_function_call(call.kind().to_bytes())
                && call
                    .field(c"arguments")
                    .is_some_and(|args| args.same_as(container))
            {
                return;
            }
        }
        if let Some(name) = self.exact_coderef_name(node) {
            let name = c_string(name);
            let range = node.range();
            // SAFETY: The result and caller stay live. C copies the name before returning.
            unsafe {
                cbm_perl_lsp_push_usage(
                    self.arena,
                    self.result,
                    self.caller,
                    lookup_key(&name),
                    range.start as u32,
                    range.end as u32,
                );
            }
        }
    }

    fn add_parent(&mut self, name: &[u8]) {
        let package = nonempty(self.package).unwrap_or(b"main");
        self.packages
            .add_parent(&c_string(package), &c_string(name));
    }

    fn collect_parents(&mut self, node: Node<'_>, depth: usize) {
        if depth > PARENT_SCAN_LIMIT {
            return;
        }
        let kind = node.kind().to_bytes();
        if is_string(kind) {
            if let Some(name) = unquote(self.text(node)).and_then(nonempty)
                && name != b"-norequire"
            {
                self.add_parent(name);
            }
        } else if is_bareword(kind) {
            let name = self.text(node);
            if !matches!(name, b"" | b"parent" | b"base")
                && !name.starts_with(b"-")
            {
                self.add_parent(name);
            }
        } else if kind == b"quoted_word_list" {
            for word in node.named_children() {
                for name in self.text(word).split(|&byte| perl_space(byte)) {
                    if !matches!(name, b"" | b"-norequire") {
                        self.add_parent(name);
                    }
                }
            }
        } else {
            for child in node.named_children() {
                self.collect_parents(child, depth + 1);
            }
        }
    }

    fn collect_use(&mut self, node: Node<'_>) {
        let Some(module_node) = node.field(c"module") else {
            return;
        };
        let module = self.text(module_node);
        match module {
            b"" => {}
            b"parent" | b"base" => {
                for child in node
                    .named_children()
                    .filter(|child| !child.same_as(module_node))
                {
                    self.collect_parents(child, 0);
                }
            }
            _ => {
                if let Some(words) = named_child(node, c"quoted_word_list") {
                    let mut dotted = Vec::with_capacity(module.len());
                    let mut rest = module;
                    while let Some(sep) =
                        rest.windows(2).position(|pair| pair == b"::")
                    {
                        dotted.extend_from_slice(&rest[..sep]);
                        dotted.push(b'.');
                        rest = &rest[sep + 2..];
                    }
                    dotted.extend_from_slice(rest);
                    for word in words.named_children() {
                        let name = strip_sigil(self.text(word));
                        if name.first().is_some_and(|&byte| {
                            byte.is_ascii_alphabetic() || byte == b'_'
                        }) {
                            self.imports.entry(name).or_insert_with(|| {
                                c_string(
                                    &[dotted.as_slice(), b".", name].concat(),
                                )
                            });
                        }
                    }
                }
            }
        }
    }

    fn collect_isa(&mut self, node: Node<'_>) {
        let Some(left) = node.field(c"left") else {
            return;
        };
        let name = strip_sigil(self.text(decl_target(left)));
        let first_isa = name.windows(3).position(|word| word == b"ISA");
        if name != b"ISA"
            && !first_isa.is_some_and(|pos| {
                pos > 0 && name[pos - 1] == b':' && name.len() == pos + 3
            })
        {
            return;
        }
        // The Perl grammar can put a '(' token in the right field and expose the RHS
        // expressions as siblings. Scan named children after the '=' token.
        for child in node
            .children()
            .skip_while(|child| child.is_named() || child.kind() != c"=")
            .filter(|child| child.is_named())
        {
            self.collect_parents(child, 0);
        }
    }

    fn collect_declarations(&mut self, root: Node<'_>) {
        let mut pending = vec![(root, 0)];
        while let Some((node, depth)) = pending.pop() {
            self.leave_packages_before(node);
            match node.kind().to_bytes() {
                b"package_statement" => self.set_package(node),
                b"use_statement" => {
                    self.collect_use(node);
                    continue;
                }
                b"assignment_expression" => self.collect_isa(node),
                _ => {}
            }
            if depth + 1 < WALK_LIMIT && node.child_count() != 0 {
                let start = pending.len();
                pending.extend(node.children().map(|child| (child, depth + 1)));
                pending[start..].reverse();
            }
        }
    }

    fn collect_sub(&mut self, node: Node<'_>, package: &[u8]) {
        if is_subroutine(node.kind().to_bytes())
            && let Some(name) = self.field_text(node, c"name")
        {
            self.packages.add_sub(
                &c_string(package),
                &c_string(name),
                self.module,
            );
        }
    }

    fn collect_package_subs(
        &mut self,
        root: Node<'_>,
        mut package: &'file [u8],
        depth: usize,
    ) {
        for node in root.named_children() {
            if node.kind() == c"package_statement" {
                let named_package = self.package_name(node).unwrap_or(package);
                if let Some(block) = named_child(node, c"block") {
                    if depth + 1 < WALK_LIMIT {
                        self.collect_package_subs(
                            block,
                            named_package,
                            depth + 1,
                        );
                    }
                } else {
                    package = named_package;
                    for child in node.named_children() {
                        self.collect_sub(child, package);
                    }
                }
            } else {
                self.collect_sub(node, package);
            }
        }
    }

    fn enter_sub<'tree>(
        &mut self,
        node: Node<'tree>,
        depth: usize,
        pending: &mut Vec<Visit<'tree>>,
    ) {
        let Some(body) =
            node.field(c"body").or_else(|| named_child(node, c"block"))
        else {
            return;
        };
        pending.push(Visit::LeaveSub(self.caller));
        self.scopes.push(HashMap::new());
        if let Some(name) = self.field_text(node, c"name") {
            let qn = self
                .module
                .map(|module| [module.to_bytes(), b".", name].concat());
            let bytes = qn.as_deref().unwrap_or(name);
            // SAFETY: C copies the initialized byte slice into the result arena.
            self.caller = unsafe {
                cbm_ffi_mark_written(bytes.as_ptr().cast(), bytes.len());
                cbm_arena_strndup(
                    self.arena.cast(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                )
            };
        }
        self.infer_invocant(body);
        if depth < WALK_LIMIT {
            pending.push(Visit::Node(body, depth));
        }
    }

    fn resolve_body<'tree>(&mut self, pending: &mut Vec<Visit<'tree>>) {
        while let Some(visit) = pending.pop() {
            let (node, depth) = match visit {
                Visit::Node(node, depth) => (node, depth),
                Visit::LeaveSub(caller) => {
                    self.scopes.pop();
                    self.caller = caller;
                    continue;
                }
            };
            self.leave_packages_before(node);
            match node.kind().to_bytes() {
                kind if is_subroutine(kind)
                    || kind == b"anonymous_subroutine_expression" =>
                {
                    self.enter_sub(node, depth + 1, pending);
                    continue;
                }
                b"package_statement" => self.set_package(node),
                b"assignment_expression" => self.observe_assignment(node),
                b"variable_declaration" => {
                    if let Some(assign) =
                        named_child(node, c"assignment_expression")
                    {
                        self.observe_assignment(assign);
                    }
                }
                b"refgen_expression" => self.observe_coderef(node),
                b"method_call_expression" => self.resolve_method(node),
                kind if is_function_call(kind) => self.resolve_function(node),
                _ => {}
            }
            if depth + 1 < WALK_LIMIT && node.child_count() != 0 {
                let start = pending.len();
                pending.extend(
                    node.children().map(|child| Visit::Node(child, depth + 1)),
                );
                pending[start..].reverse();
            }
        }
    }

    fn resolve_file(&mut self, root: Node<'_>) {
        self.collect_declarations(root);
        self.collect_package_subs(root, b"main", 0);
        self.package = b"";
        self.package_scopes.clear();

        let mut pending = Vec::new();
        for node in root.children() {
            self.leave_packages_before(node);
            match node.kind().to_bytes() {
                b"package_statement" => {
                    self.set_package(node);
                    pending.extend(
                        node.named_children().map(|child| Visit::Node(child, 0)),
                    );
                    pending.reverse();
                }
                kind if is_subroutine(kind) => {
                    self.enter_sub(node, 0, &mut pending)
                }
                _ => pending.push(Visit::Node(node, 0)),
            }
            self.resolve_body(&mut pending);
        }
    }
}

/// # Safety
/// C keeps the tree, source, module name, registry, and arena live throughout
/// the call. The result may be written only by this walk.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_perl_resolve_file(
    root: *const RawNode,
    source: *const u8,
    source_len: usize,
    arena: *mut Arena,
    result: *mut FileResult,
    registry: *const TypeRegistry,
    module: *const c_char,
) {
    // SAFETY: The bridge supplies the live tree, source slice, and optional C string.
    let (root, source, module) = unsafe {
        (
            BorrowedNode::from_root(&*root),
            std::slice::from_raw_parts(source, source_len),
            (!module.is_null()).then(|| CStr::from_ptr(module)),
        )
    };
    Resolver {
        source,
        module,
        arena,
        result,
        registry,
        packages: Packages::default(),
        package: b"",
        package_scopes: Vec::new(),
        imports: HashMap::new(),
        scopes: vec![HashMap::new()],
        caller: null(),
    }
    .resolve_file(root);
}
