//! What a script file passes on, and what its variables are made of.
//!
//! Both are short texts that live with the file in the graph. A call on an
//! imported value follows them to the file that has the function.

use std::collections::HashSet;
use std::ffi::c_char;
use std::ptr::null;

use crate::native_imports::{path_last, strip_quotes};
use crate::native_tree::{BorrowedNode as Node, RawNode, TreeCursor};
use crate::native_type_registry::{Arena, cbm_arena_strndup};

/// A longer text is left out: half a list would look like a whole one.
const LIMIT: usize = 4096;

fn plain_name(text: &[u8]) -> bool {
    !text.is_empty()
        && text.iter().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | 128..)
        })
}

/// `name` or `object.name`, each part a plain name.
fn reference<'s>(node: Node<'_>, source: &'s [u8]) -> Option<&'s [u8]> {
    let text = node.text(source)?;
    let known = match node.kind().to_bytes() {
        b"identifier" | b"shorthand_property_identifier" => plain_name(text),
        b"member_expression" => {
            let mut parts = text.split(|&b| b == b'.');
            parts.next().is_some_and(plain_name)
                && parts.next().is_some_and(plain_name)
                && parts.next().is_none()
        }
        _ => false,
    };
    known.then_some(text)
}

/// The object in `object.name`, or the name itself.
fn first_part(reference: &[u8]) -> &[u8] {
    reference.split(|&b| b == b'.').next().unwrap_or(reference)
}

/// The fixed path after `from`.
fn path_of<'s>(statement: Node<'_>, source: &'s [u8]) -> Option<&'s [u8]> {
    let path = strip_quotes(statement.field(c"source")?.text(source)?);
    (!path.is_empty() && !path.contains(&b';')).then_some(path)
}

/// One name that an `import` statement binds.
struct Import<'s> {
    local: &'s [u8],
    /// `default` and `*` stand for the default export and for all names.
    exported: &'s [u8],
    path: &'s [u8],
}

fn imports<'s>(root: Node<'_>, source: &'s [u8]) -> Vec<Import<'s>> {
    let mut found = Vec::new();
    for statement in root
        .children()
        .filter(|node| node.kind() == c"import_statement")
    {
        let Some(path) = path_of(statement, source) else {
            continue;
        };
        let mut add = |local: Option<Node<'_>>, exported: &'s [u8]| {
            if let Some(local) = local.and_then(|name| name.text(source)) {
                found.push(Import {
                    local,
                    exported,
                    path,
                });
            }
        };
        let clause = statement
            .children()
            .find(|node| node.kind() == c"import_clause");
        for part in clause.iter().flat_map(|clause| clause.named_children()) {
            match part.kind().to_bytes() {
                b"identifier" => add(Some(part), b"default"),
                b"namespace_import" => add(part.named_child(0), b"*"),
                _ => {
                    for name in part.named_children() {
                        let exported =
                            name.field(c"name").and_then(|n| n.text(source));
                        let local = name.field(c"alias");
                        if let Some(exported) = exported {
                            add(
                                local.or_else(|| name.field(c"name")),
                                strip_quotes(exported),
                            );
                        }
                    }
                }
            }
        }
    }
    found
}

/// What a file passes on, as `names@path;names@path`. The path is empty for
/// what is in the file itself, and the names stand for:
///
/// - `*`: every name of the other file, and `all=*` the object of them.
/// - `area=mail`: its `mail` under the name `area`.
/// - `:put=insert`: the file imports `insert` as `put` and uses it for one of
///   its values. `:put=default` and `:put=*` are the other kinds of an import.
/// - `area=mail`, `default=new Mailer` without a path: a value of this file.
/// - `default=~insert` without a path: a function or class of this file.
/// - `!Toc`, `!Toc.insert`, `!Toc.*` without a path: the variable or its member
///   gets another value later.
/// - `?` without a path: the list is not complete.
#[derive(Default)]
struct PassedOn {
    /// Paths with their names, in the order of the file.
    paths: Vec<(Vec<u8>, Vec<u8>)>,
    own: Vec<Vec<u8>>,
}

impl PassedOn {
    fn add(&mut self, path: &[u8], name: &[u8]) {
        if path.is_empty() {
            self.own.push(name.to_vec());
            return;
        }
        match self.paths.iter_mut().find(|(known, _)| known == path) {
            Some((_, names)) => {
                names.push(b',');
                names.extend(name);
            }
            None => self.paths.push((path.to_vec(), name.to_vec())),
        }
    }

    /// What does not fit is left out, the names of other files last.
    fn text(mut self) -> Vec<u8> {
        self.own.sort_by_key(|name| !name.starts_with(b"!"));
        let paths = self.paths.into_iter();
        let own = self.own.into_iter().map(|name| (Vec::new(), name));
        let mut out = Vec::new();
        let mut complete = true;
        for (path, names) in paths.chain(own) {
            if out.len() + names.len() + path.len() + 4 > LIMIT {
                complete = false;
                continue;
            }
            if !out.is_empty() {
                out.push(b';');
            }
            out.extend(names);
            out.push(b'@');
            out.extend(path);
        }
        if !complete {
            out.extend(if out.is_empty() { &b"?@"[..] } else { b";?@" });
        }
        out
    }
}

fn is_callable(declaration: Node<'_>) -> bool {
    matches!(
        declaration.kind().to_bytes(),
        b"function_declaration"
            | b"generator_function_declaration"
            | b"class_declaration"
            | b"abstract_class_declaration"
    )
}

/// The declaration in `export const Toc = …`, or the statement itself.
fn declaration(statement: Node<'_>) -> Node<'_> {
    match statement.field(c"declaration") {
        Some(inner) if statement.kind() == c"export_statement" => inner,
        _ => statement,
    }
}

/// The names of an `export` statement go to `out`, and the names of this file
/// that they stand for to `used`.
fn export<'s>(
    statement: Node<'_>,
    source: &'s [u8],
    callables: &HashSet<&[u8]>,
    out: &mut PassedOn,
    used: &mut HashSet<&'s [u8]>,
) {
    let path = match statement.field(c"source") {
        Some(_) => match path_of(statement, source) {
            Some(path) => path,
            None => return out.add(b"", b"?"),
        },
        None => b"",
    };
    let clause = statement
        .children()
        .find(|node| node.kind() == c"export_clause");
    if let Some(clause) = clause {
        for specifier in clause
            .named_children()
            .filter(|node| node.kind() == c"export_specifier")
        {
            let name = specifier.field(c"name").and_then(|n| n.text(source));
            let alias = specifier
                .field(c"alias")
                .map_or(name, |alias| alias.text(source));
            if let (Some(name), Some(alias)) = (name, alias)
                && plain_name(name)
                && plain_name(alias)
            {
                if path.is_empty() {
                    used.insert(name);
                }
                if name == alias {
                    out.add(path, name);
                } else {
                    out.add(path, &[alias, b"=", name].concat());
                }
            }
        }
        return;
    }
    if !path.is_empty() {
        // `export * as all from` makes an object of the file.
        let object = statement
            .children()
            .find(|node| node.kind() == c"namespace_export");
        match object.map(|object| {
            object.named_child(0).and_then(|name| name.text(source))
        }) {
            Some(Some(name)) if plain_name(name) => {
                out.add(path, &[name, b"=*"].concat());
            }
            Some(_) => {}
            None => out.add(path, b"*"),
        }
        return;
    }
    if !statement.children().any(|node| node.kind() == c"default") {
        return;
    }
    let declared = statement
        .field(c"declaration")
        .filter(|declaration| is_callable(*declaration))
        .and_then(|declaration| declaration.field(c"name")?.text(source));
    let value = statement.field(c"value").and_then(without_type);
    let text = match (declared, value) {
        (Some(name), _) => [b"~", name].concat(),
        (None, Some(value)) => match reference(value, source) {
            Some(name) if callables.contains(name) => [b"~", name].concat(),
            Some(name) if plain_name(name) => {
                used.insert(name);
                name.to_vec()
            }
            _ => made_of(value, source, used),
        },
        (None, None) => Vec::new(),
    };
    // Without a value it is known that there is a default, and no more.
    out.add(b"", &[b"default=", text.as_slice()].concat());
}

fn passed_on(root: Node<'_>, source: &[u8]) -> Vec<u8> {
    let mut out = PassedOn::default();
    let mut used = HashSet::new();
    let mut made = HashSet::new();
    let mut callables = HashSet::new();
    let declarations = || root.children().map(declaration);
    for declaration in declarations() {
        if is_callable(declaration) {
            callables
                .extend(declaration.field(c"name").and_then(|n| n.text(source)));
            continue;
        }
        if !matches!(
            declaration.kind().to_bytes(),
            b"lexical_declaration" | b"variable_declaration"
        ) {
            continue;
        }
        for variable in declaration.named_children() {
            let (Some(name), Some(value)) =
                (variable.field(c"name"), variable.field(c"value"))
            else {
                continue;
            };
            let Some(name) = name.text(source).filter(|n| plain_name(n)) else {
                continue;
            };
            if matches!(
                value.kind().to_bytes(),
                b"arrow_function" | b"function_expression"
            ) {
                callables.insert(name);
            } else if !made_of(value, source, &mut used).is_empty() {
                made.insert(name);
            }
        }
    }
    for statement in root
        .children()
        .filter(|node| node.kind() == c"export_statement")
    {
        export(statement, source, &callables, &mut out, &mut used);
    }
    let imports = imports(root, source);
    for import in &imports {
        if used.contains(import.local) && plain_name(import.local) {
            let name = [b":", import.local, b"=", import.exported].concat();
            out.add(import.path, &name);
        }
    }
    // The edge of `export … from '@/kit'` has only the name `kit`. With an
    // import of this name it is not clear which one an edge belongs to.
    for (path, names) in &mut out.paths {
        let last = path_last(path);
        if !path.starts_with(b".")
            && imports
                .iter()
                .any(|import| import.local == last && import.path != path)
        {
            *names = b"?".to_vec();
        }
    }
    if !made.is_empty() {
        changed_later(root, source, &made, &mut out);
    }
    out.text()
}

/// The variables of `made` that get another value after their declaration.
fn changed_later(
    root: Node<'_>,
    source: &[u8],
    made: &HashSet<&[u8]>,
    out: &mut PassedOn,
) {
    let mut found = HashSet::new();
    each_node(root, |node| {
        let target = match node.kind().to_bytes() {
            b"assignment_expression" | b"augmented_assignment_expression" => {
                node.field(c"left")
            }
            b"for_in_statement" if node.field(c"kind").is_none() => {
                node.field(c"left")
            }
            // `Object.assign(Toc, …)`, and `defineProperty`.
            b"call_expression" => {
                let object = node
                    .field(c"function")
                    .and_then(|function| function.text(source))
                    .filter(|function| {
                        *function == b"Object.assign"
                            || function.starts_with(b"Object.define")
                    })
                    .and_then(|_| node.field(c"arguments")?.named_child(0))
                    .and_then(|object| object.text(source))
                    .filter(|object| made.contains(object));
                if let Some(object) = object {
                    found.insert([object, b".*"].concat());
                }
                None
            }
            _ => None,
        };
        let Some(target) = target else {
            return;
        };
        let object = target
            .field(c"object")
            .and_then(|object| object.text(source))
            .filter(|object| made.contains(object));
        if let Some(object) = object {
            let member = target
                .field(c"property")
                .and_then(|member| member.text(source))
                .filter(|member| plain_name(member))
                .unwrap_or(b"*");
            found.insert([object, b".", member].concat());
        } else if target.kind() != c"member_expression"
            && target.kind() != c"subscript_expression"
        {
            // One name, or several in `[Toc, other] = …`.
            each_node(target, |name| {
                if let Some(name) =
                    name.text(source).filter(|name| made.contains(name))
                {
                    found.insert(name.to_vec());
                }
            });
        }
    });
    let mut found: Vec<_> = found.into_iter().collect();
    found.sort_unstable();
    for name in found {
        out.add(b"", &[b"!", name.as_slice()].concat());
    }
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

/// `load` in `load as Loader`, `load satisfies Loader` or `(load)`.
pub(crate) fn without_type(mut value: Node<'_>) -> Option<Node<'_>> {
    while matches!(
        value.kind().to_bytes(),
        b"as_expression"
            | b"satisfies_expression"
            | b"non_null_expression"
            | b"parenthesized_expression"
    ) {
        value = value.named_child(0)?;
    }
    Some(value)
}

/// The name of a member: also in `'insert': …` and `['insert']: …`. `None` if
/// it is known only at run time, and empty if no call can write it.
fn member_name<'s>(key: Node<'_>, source: &'s [u8]) -> Option<&'s [u8]> {
    let key = match key.kind().to_bytes() {
        b"computed_property_name" => key
            .named_child(0)
            .filter(|inner| inner.kind() == c"string")?,
        _ => key,
    };
    let name = strip_quotes(key.text(source)?);
    Some(if plain_name(name) { name } else { b"" })
}

/// `new Mailer`, or `{...base,near,far=other.far,own=,?}` for an object.
/// Nothing is known of the value of `own`, but it hides that of `base`. After
/// `?` no member is known. Empty if nothing leads to a function. The names
/// that it is made of go to `used`.
fn made_of<'s>(
    value: Node<'_>,
    source: &'s [u8],
    used: &mut HashSet<&'s [u8]>,
) -> Vec<u8> {
    let Some(value) = without_type(value) else {
        return Vec::new();
    };
    if value.kind() == c"new_expression" {
        let class = value
            .field(c"constructor")
            .and_then(|class| reference(class, source));
        used.extend(class.map(first_part));
        return class.map_or_else(Vec::new, |class| [b"new ", class].concat());
    }
    if value.kind() != c"object" {
        return Vec::new();
    }
    let mut parts: Vec<Vec<u8>> = Vec::new();
    let mut names = Vec::new();
    for member in value.named_children() {
        let (key, from) = match member.kind().to_bytes() {
            b"comment" => continue,
            b"spread_element" => {
                let from = member
                    .named_child(0)
                    .and_then(|from| reference(from, source));
                parts.push(from.map_or_else(
                    || b"?".to_vec(),
                    |from| [b"...", from].concat(),
                ));
                names.extend(from);
                continue;
            }
            b"shorthand_property_identifier" => {
                let name = reference(member, source);
                (name, name)
            }
            b"pair" => (
                member
                    .field(c"key")
                    .and_then(|key| member_name(key, source)),
                member
                    .field(c"value")
                    .and_then(without_type)
                    .and_then(|from| reference(from, source)),
            ),
            b"method_definition" => (
                member
                    .field(c"name")
                    .and_then(|name| member_name(name, source)),
                None,
            ),
            _ => (None, None),
        };
        parts.push(match (key, from) {
            (Some(b""), _) => continue,
            (Some(key), Some(from)) if key == from => key.to_vec(),
            (Some(key), from) => [key, b"=", from.unwrap_or_default()].concat(),
            (None, _) => b"?".to_vec(),
        });
        names.extend(from);
    }
    if names.is_empty() {
        return Vec::new();
    }
    used.extend(names.into_iter().map(first_part));
    [b"{", parts.join(&b',').as_slice(), b"}"].concat()
}

/// # Safety
/// `arena` is live. The text is copied into it.
unsafe fn in_arena(arena: *mut Arena, text: &[u8]) -> *const c_char {
    if text.is_empty() || text.len() > LIMIT {
        return null();
    }
    // SAFETY: The caller lends the arena, and the length is that of the slice.
    unsafe { cbm_arena_strndup(arena, text.as_ptr().cast(), text.len()) }
}

/// # Safety
/// The caller keeps the tree, its source and the arena live during the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_passed_on(
    root: RawNode,
    arena: *mut Arena,
    source: *const c_char,
) -> *const c_char {
    // SAFETY: The source holds at least the bytes of its own tree.
    unsafe {
        let root = Node::from_root(&root);
        let text =
            std::slice::from_raw_parts(source.cast::<u8>(), root.range().end);
        in_arena(arena, &passed_on(root, text))
    }
}

/// # Safety
/// The caller keeps the tree, its source and the arena live during the call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_made_of(
    value: RawNode,
    arena: *mut Arena,
    source: *const c_char,
) -> *const c_char {
    if value.is_null() {
        return null();
    }
    // SAFETY: The source holds at least the bytes up to the end of this node.
    unsafe {
        let value = Node::from_root(&value);
        let text =
            std::slice::from_raw_parts(source.cast::<u8>(), value.range().end);
        in_arena(arena, &made_of(value, text, &mut HashSet::new()))
    }
}
