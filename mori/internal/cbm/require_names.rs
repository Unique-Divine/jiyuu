//! The names that a declaration takes out of `require(…)` or
//! `await import(…)`.

use std::collections::{HashMap, HashSet};

use crate::native_imports::strip_quotes;
use crate::native_tree::{BorrowedNode as Node, TreeCursor};

/// What a name taken out of `require(…)` or `await import(…)` stands for.
#[derive(Clone, Copy)]
pub(crate) struct Meaning<'source> {
    path: &'source [u8],
    /// The exported name, empty for the whole module.
    member: &'source [u8],
    is_import: bool,
}

/// The meaning of each such name of a file. `None` if the file takes the name
/// from several places, or has a function or class of its own with this name.
/// An import counts for the whole file, a `const` only in its block, so such a
/// name is no import. `await import(…)` nearly always stands in a function, so
/// nothing else in the file may bind its name. The same file loaded again is no
/// other meaning.
pub(crate) struct Taken<'source>(
    HashMap<&'source [u8], Option<Meaning<'source>>>,
);

impl<'source> Taken<'source> {
    pub(crate) fn new(root: Node<'_>, source: &'source [u8]) -> Self {
        let mut found = Vec::new();
        let mut places = HashSet::new();
        each(root, source, |call, member, local| {
            let member = member.map_or(Some(&b""[..]), |m| m.text(source));
            if let (Some(path), Some(member), Some(name)) =
                (path(call, source), member, local.text(source))
            {
                let is_import = is_import(call);
                found.push((
                    name,
                    Meaning {
                        path,
                        member,
                        is_import,
                    },
                ));
                places.insert(local.range().start);
            }
        });
        // A name from `require()` does not change with an `import()`.
        found.sort_by_key(|(_, meaning)| meaning.is_import);
        let mut taken = HashMap::new();
        for (name, meaning) in found {
            let same = |first: &Meaning<'_>| {
                !first.is_import && meaning.is_import
                    || first.path == meaning.path
                        && first.member == meaning.member
            };
            taken
                .entry(name)
                .and_modify(|first: &mut Option<Meaning<'_>>| {
                    *first = first.filter(same);
                })
                .or_insert(Some(meaning));
        }
        if !taken.is_empty() {
            each_callable(root, |name| {
                let own = name.text(source).and_then(|name| taken.get_mut(name));
                if let Some(meaning) = own {
                    *meaning = None;
                }
            });
        }
        if taken.values().flatten().any(|meaning| meaning.is_import) {
            each_binding(root, |name| {
                let own = name.text(source).and_then(|name| taken.get_mut(name));
                if let Some(meaning) = own
                    && !places.contains(&name.range().start)
                {
                    *meaning = meaning.filter(|meaning| {
                        !meaning.is_import
                            || statement_meaning(name, source)
                                == Some((meaning.path, meaning.member))
                    });
                }
            });
        }
        Self(taken)
    }

    /// Whether `name` stands for a part of a module, or for the whole.
    pub(crate) fn has(&self, name: &[u8]) -> bool {
        matches!(self.0.get(name), Some(Some(_)))
    }

    /// Whether `local` stands for what it takes out of `call`: the exported
    /// name `member`, or the whole module without one.
    pub(crate) fn is(
        &self,
        local: Node<'_>,
        call: Node<'_>,
        member: Option<Node<'_>>,
        source: &[u8],
    ) -> bool {
        let member = member.map_or(Some(&b""[..]), |m| m.text(source));
        let meaning = local.text(source).and_then(|name| self.0.get(name));
        matches!(meaning, Some(Some(meaning))
            if path(call, source) == Some(meaning.path)
                && member == Some(meaning.member))
    }
}

/// The fixed path that `call` loads.
pub(crate) fn path<'source>(
    call: Node<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    let argument = call.field(c"arguments")?.named_children().find(|arg| {
        matches!(
            arg.kind().to_bytes(),
            b"string" | b"string_literal" | b"template_string"
        )
    })?;
    let path = strip_quotes(argument.text(source)?);
    let path = match path {
        [b'`', inner @ .., b'`'] if is_import(call) => inner,
        _ => path,
    };
    (!path.is_empty()).then_some(path)
}

/// The path and the exported name that an `import` statement binds to `name`.
/// The exported name is empty for the whole module.
fn statement_meaning<'source>(
    name: Node<'_>,
    source: &'source [u8],
) -> Option<(&'source [u8], &'source [u8])> {
    let mut node = name.parent()?;
    let member = match node.kind().to_bytes() {
        b"import_specifier" => strip_quotes(node.field(c"name")?.text(source)?),
        b"namespace_import" => b"",
        _ => b"default",
    };
    while node.kind() != c"import_statement" {
        node = node.parent()?;
    }
    Some((strip_quotes(node.field(c"source")?.text(source)?), member))
}

/// Whether `node` has the value of the expression in it: `await`, a pair of
/// brackets, or a TypeScript form that only changes the type.
pub(crate) fn is_wrapper(node: Node<'_>) -> bool {
    matches!(
        node.kind().to_bytes(),
        b"await_expression"
            | b"parenthesized_expression"
            | b"as_expression"
            | b"satisfies_expression"
            | b"non_null_expression"
    )
}

/// The call of `require`, or of an `import` that is awaited, whose value `node`
/// has. The path is not read here.
fn load<'tree>(node: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
    let (mut node, mut awaited) = (node, false);
    while is_wrapper(node) {
        awaited |= node.kind() == c"await_expression";
        node = node.named_children().next()?;
    }
    let function = (node.kind() == c"call_expression")
        .then(|| node.field(c"function"))
        .flatten()?;
    let loads = awaited && function.kind() == c"import"
        || function.kind() == c"identifier"
            && function.text(source) == Some(b"require");
    loads.then_some(node)
}

/// The name in `a = 1`, or the node itself without a default.
fn bare(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind().to_bytes() {
        b"object_assignment_pattern" | b"assignment_pattern" => {
            node.children().next()
        }
        _ => Some(node),
    }
}

/// One entry of an object pattern as the exported and the local name.
/// A rest element, a nested pattern and a computed key give no name.
fn entry(node: Node<'_>) -> Option<(Node<'_>, Node<'_>)> {
    if node.kind() == c"pair_pattern" {
        let key = node
            .field(c"key")
            .filter(|key| key.kind() == c"property_identifier")?;
        let local = node
            .field(c"value")
            .and_then(bare)
            .filter(|value| value.kind() == c"identifier")?;
        return Some((key, local));
    }
    let name = bare(node).filter(|name| {
        name.kind() == c"shorthand_property_identifier_pattern"
    })?;
    Some((name, name))
}

/// The names that a `variable_declarator` takes out of `require(…)`, each as
/// the exported and the local one: `{ a, b: c } = require(…)` or
/// `c = require(…).b`. Empty for every other declaration.
pub(crate) fn names<'tree>(
    declarator: Node<'tree>,
    source: &[u8],
) -> Vec<(Node<'tree>, Node<'tree>)> {
    let (Some(name), Some(value)) =
        (declarator.field(c"name"), declarator.field(c"value"))
    else {
        return Vec::new();
    };
    if name.kind() == c"object_pattern" && load(value, source).is_some() {
        return name.named_children().filter_map(entry).collect();
    }
    let member = (name.kind() == c"identifier"
        && value.kind() == c"member_expression")
        .then(|| value.field(c"object"))
        .flatten()
        .filter(|object| load(*object, source).is_some())
        .and_then(|_| value.field(c"property"));
    member.map(|member| (member, name)).into_iter().collect()
}

/// The name of a function or class that `node` declares, also as the value of
/// a variable.
fn callable<'tree>(node: Node<'tree>) -> Option<Node<'tree>> {
    let declares = match node.kind().to_bytes() {
        b"function_declaration"
        | b"generator_function_declaration"
        | b"class_declaration"
        | b"abstract_class_declaration" => true,
        b"variable_declarator" => node.field(c"value").is_some_and(|value| {
            matches!(
                value.kind().to_bytes(),
                b"arrow_function"
                    | b"function_expression"
                    | b"generator_function"
                    | b"class"
            )
        }),
        _ => false,
    };
    declares.then(|| node.field(c"name")).flatten()
}

/// Visit the name of every function and class below `root`.
fn each_callable(root: Node<'_>, mut visit: impl FnMut(Node<'_>)) {
    each_node(root, |node| {
        if let Some(name) = callable(node) {
            visit(name);
        }
    });
}

/// The names that `node` binds at run time, other than those of functions and
/// classes: variables, parameters, assignments and `import` statements.
fn is_binding(node: Node<'_>) -> bool {
    let mut node = node;
    loop {
        let Some(parent) = node.parent() else {
            return false;
        };
        let is =
            |name: Option<Node<'_>>| name.is_some_and(|name| name.same_as(node));
        match parent.kind().to_bytes() {
            b"object_pattern" | b"array_pattern" | b"rest_pattern" => {}
            b"pair_pattern" if is(parent.field(c"value")) => {}
            b"object_assignment_pattern" | b"assignment_pattern"
                if is(parent.children().next()) => {}
            b"variable_declarator" => return is(parent.field(c"name")),
            b"assignment_expression" | b"for_in_statement" => {
                return is(parent.field(c"left"));
            }
            b"arrow_function" | b"catch_clause" => {
                return is(parent.field(c"parameter"));
            }
            b"required_parameter" | b"optional_parameter" => {
                let is_type = parent
                    .parent()
                    .and_then(Node::parent)
                    .map(|owner| owner.kind().to_bytes())
                    .is_some_and(|kind| {
                        kind.ends_with(b"_type") || kind.ends_with(b"_signature")
                    });
                return !is_type && is(parent.field(c"pattern"));
            }
            b"import_specifier" => {
                let name = parent.field(c"alias");
                return is(name.or_else(|| parent.field(c"name")));
            }
            b"formal_parameters" | b"import_clause" | b"namespace_import" => {
                return true;
            }
            _ => return false,
        }
        node = parent;
    }
}

/// Visit every name below `root` that [`is_binding`] is true for.
fn each_binding(root: Node<'_>, mut visit: impl FnMut(Node<'_>)) {
    each_node(root, |node| {
        if matches!(
            node.kind().to_bytes(),
            b"identifier" | b"shorthand_property_identifier_pattern"
        ) && is_binding(node)
        {
            visit(node);
        }
    });
}

/// Whether `source` can have a call of `require` or `import`.
fn has_load(source: &[u8]) -> bool {
    source.windows(7).any(|bytes| bytes == b"require")
        || source.windows(6).enumerate().any(|(at, bytes)| {
            bytes == b"import"
                && source[at + 6..].iter().find(|b| !b.is_ascii_whitespace())
                    == Some(&b'(')
        })
}

/// Visit every name below `root` that stands for a part of `require(…)` or
/// `await import(…)`, with that call and the exported name. A variable for the
/// whole of `await import(…)` has no exported name. Unlike an `import`
/// statement, they can stand at any depth.
pub(crate) fn each(
    root: Node<'_>,
    source: &[u8],
    mut visit: impl FnMut(Node<'_>, Option<Node<'_>>, Node<'_>),
) {
    if !has_load(source) {
        return;
    }
    each_node(root, |node| {
        if node.kind() != c"variable_declarator" {
            return;
        }
        let Some(value) = node.field(c"value") else {
            return;
        };
        let whole = load(value, source);
        let call = whole.or_else(|| load(value.field(c"object")?, source));
        let Some(call) = call else {
            return;
        };
        for (member, local) in names(node, source) {
            visit(call, Some(member), local);
        }
        let name = node
            .field(c"name")
            .filter(|name| name.kind() == c"identifier");
        if let Some(name) = name.filter(|_| whole.is_some() && is_import(call)) {
            visit(call, None, name);
        }
    });
}

/// Whether `call` is an `import(…)`.
fn is_import(call: Node<'_>) -> bool {
    call.field(c"function")
        .is_some_and(|function| function.kind() == c"import")
}

fn each_node(root: Node<'_>, mut visit: impl FnMut(Node<'_>)) {
    // SAFETY: The borrow of `root` keeps its tree live through this walk.
    let mut cursor = unsafe { TreeCursor::new(*root.as_raw()) };
    loop {
        let raw = cursor.node();
        // SAFETY: The cursor and its nodes borrow the live tree.
        visit(unsafe { Node::from_root(&raw) });
        if cursor.first_child() {
            continue;
        }
        while !cursor.next_sibling() {
            if !cursor.parent() {
                return;
            }
        }
    }
}
