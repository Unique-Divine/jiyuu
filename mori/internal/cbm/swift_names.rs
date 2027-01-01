//! Find the local names of Swift code and where each one is in scope.
//!
//! Every block hands its end to the names in it. Asking a node for its parent would search the
//! tree from the root, which takes long in a large file.

use std::ffi::c_void;

use crate::native_tree::{BorrowedNode, RawNode};

/// What a local name holds. C has the same values in `SwiftNameValue`.
#[derive(Clone, Copy)]
#[repr(C)]
enum Value {
    Other,
    /// What the same name means outside: `if let put`, `let put = put`.
    Outer,
    /// `let put = self.put`
    OwnMember,
}

/// Takes a name, the bytes of its scope, its value and, for a function, the line of its
/// declaration.
type StoreName =
    unsafe extern "C" fn(*mut c_void, *const u8, usize, u32, u32, Value, u32);

fn end(node: BorrowedNode<'_>) -> usize {
    node.range().end
}

fn own_name(node: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    node.field(c"name")
        .filter(|name| name.kind() == c"simple_identifier")
}

/// The body of a loop or an `if`, without its `else`.
fn body(statement: BorrowedNode<'_>) -> Option<BorrowedNode<'_>> {
    statement
        .children()
        .take_while(|child| child.kind() != c"else")
        .find(|child| child.kind() == c"statements")
}

struct Names<'source, Store> {
    source: &'source [u8],
    store: Store,
}

impl<Store: FnMut(&[u8], usize, usize, Value, u32)> Names<'_, Store> {
    fn put(&mut self, name: BorrowedNode<'_>, start: usize, end: usize) {
        self.put_value(name, start, end, Value::Other);
    }

    fn put_value(
        &mut self,
        name: BorrowedNode<'_>,
        start: usize,
        end: usize,
        value: Value,
    ) {
        if let Some(name) = name.text(self.source) {
            (self.store)(name, start, end, value, 0);
        }
    }

    fn value(
        &self,
        name: BorrowedNode<'_>,
        value: Option<BorrowedNode<'_>>,
    ) -> Value {
        let name = name.text(self.source);
        let value = value.and_then(|value| value.text(self.source));
        // `self?` is the own object in a closure with `[weak self]`.
        let member = value.and_then(|value| {
            let member = value
                .strip_prefix(b"self.")
                .or_else(|| value.strip_prefix(b"self?."))?;
            Some(member.strip_suffix(b"!").unwrap_or(member))
        });
        if value == name {
            Value::Outer
        } else if member == name {
            Value::OwnMember
        } else {
            Value::Other
        }
    }

    /// The names that a pattern binds: `put` in `(put, n)` and `.some(let put)`. Without `let`
    /// or `var` a pattern only compares, except in a declaration and in `for`.
    fn pattern(
        &mut self,
        pattern: BorrowedNode<'_>,
        binds: bool,
        start: usize,
        end: usize,
    ) {
        let binds = binds
            || pattern
                .children()
                .any(|part| part.kind() == c"value_binding_pattern");
        let name = pattern.field(c"bound_identifier").or_else(|| {
            let mut parts = pattern.children();
            parts.next().filter(|part| {
                part.kind() == c"simple_identifier" && parts.next().is_none()
            })
        });
        if let Some(name) = name.filter(|_| binds) {
            self.put(name, start, end);
        }
        for part in pattern.children().filter(|part| part.kind() == c"pattern") {
            self.pattern(part, binds, start, end);
        }
    }

    /// The names of `if`, `guard` and `while`. Each is in scope after its own value: after `b`
    /// in `if let a = b, c`.
    fn conditions(&mut self, statement: BorrowedNode<'_>, end: usize) {
        let parts: Vec<_> = statement.child_fields().collect();
        // In `case let .some(a)` the `let` stands before the pattern, for all names up to `=`.
        let mut binds = false;
        for (i, &(part, field)) in parts.iter().enumerate() {
            binds = part.kind() == c"value_binding_pattern"
                || binds && part.kind() != c"=";
            let mut rest = parts[i + 1..]
                .iter()
                .map(|(part, _)| *part)
                .skip_while(|part| part.kind() == c"type_annotation");
            let value = rest
                .next()
                .filter(|part| part.kind() == c"=")
                .and_then(|_| rest.next());
            let start = self::end(value.unwrap_or(part));
            if field == Some(c"bound_identifier") {
                let value = self.value(part, value.or(Some(part)));
                self.put_value(part, start, end, value);
            } else if part.kind() == c"pattern" {
                self.pattern(part, binds, start, end);
            }
        }
    }

    /// The names that the statements of a block declare for the rest of it.
    fn block(&mut self, block: BorrowedNode<'_>) {
        let close = end(block);
        for statement in block.children() {
            match statement.kind().to_bytes() {
                b"property_declaration" => {
                    let mut parts = statement.child_fields().peekable();
                    while let Some((part, field)) = parts.next() {
                        if field != Some(c"name") {
                            continue;
                        }
                        let mut value = None;
                        while let Some((part, field)) =
                            parts.next_if(|(_, field)| *field != Some(c"name"))
                        {
                            if field == Some(c"value") {
                                value = Some(part);
                            }
                        }
                        let start = end(value.unwrap_or(part));
                        match self.value(part, value) {
                            Value::Other => {
                                self.pattern(part, true, start, close);
                            }
                            same => {
                                self.put_value(part, start, close, same);
                            }
                        }
                    }
                }
                b"guard_statement" => self.conditions(statement, close),
                // A local function can be called before its declaration.
                b"function_declaration" => {
                    if let Some(name) = own_name(statement)
                        .and_then(|name| name.text(self.source))
                    {
                        let line = statement.rows().0 + 1;
                        (self.store)(
                            name,
                            block.range().start,
                            close,
                            Value::Other,
                            line,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    fn closure(&mut self, closure: BorrowedNode<'_>) {
        let parameters = closure.field(c"type").and_then(|ty| {
            ty.children()
                .find(|part| part.kind() == c"lambda_function_type_parameters")
        });
        // `[put]` captures the name that is in scope outside anyway.
        let captures = closure
            .field(c"captures")
            .into_iter()
            .flat_map(BorrowedNode::children)
            .filter(|item| item.field(c"value").is_some());
        for part in parameters
            .into_iter()
            .flat_map(BorrowedNode::children)
            .chain(captures)
        {
            if let Some(name) = own_name(part) {
                self.put(name, end(part), end(closure));
            }
        }
    }

    fn collect(&mut self, node: BorrowedNode<'_>) {
        match node.kind().to_bytes() {
            b"statements" => self.block(node),
            b"lambda_literal" => self.closure(node),
            b"if_statement" | b"while_statement" => {
                if let Some(body) = body(node) {
                    self.conditions(node, end(body));
                }
            }
            b"for_statement" => {
                if let (Some(item), Some(all), Some(body)) =
                    (node.field(c"item"), node.field(c"collection"), body(node))
                {
                    self.pattern(item, true, end(all), end(body));
                }
            }
            b"switch_entry" | b"catch_block" => {
                for part in node.children() {
                    let pattern = if part.kind() == c"switch_pattern" {
                        part.named_child(0)
                    } else {
                        Some(part)
                    };
                    if let Some(pattern) =
                        pattern.filter(|part| part.kind() == c"pattern")
                    {
                        self.pattern(pattern, false, end(part), end(node));
                    }
                }
            }
            // A function, an initializer or a subscript.
            _ => {
                for part in
                    node.children().filter(|part| part.kind() == c"parameter")
                {
                    if let Some(name) = own_name(part) {
                        self.put(name, end(part), end(node));
                    }
                }
            }
        }
    }
}

/// # Safety
/// C lends a live Swift node and its source. The sink copies a name that it keeps, and uses
/// only the supplied context.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_extract_swift_names(
    node: &RawNode,
    source: *const u8,
    source_len: usize,
    context: *mut c_void,
    store: StoreName,
) {
    // SAFETY: C keeps the node, tree and source live during the call.
    let node = unsafe { BorrowedNode::from_root(node) };
    let source = unsafe { std::slice::from_raw_parts(source, source_len) };
    let store = |name: &[u8], start: usize, end: usize, value, line| {
        let (start, end) = (start as u32, end as u32);
        // SAFETY: The name is a span of the source.
        unsafe {
            store(context, name.as_ptr(), name.len(), start, end, value, line);
        };
    };
    Names { source, store }.collect(node);
}
