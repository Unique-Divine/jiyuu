//! Choose between the primary and the secondary constructors of a Kotlin class.
//!
//! The graph has no node for a primary constructor, so a call to it targets the class.
//! A secondary constructor is the method `app.Box.Box`. The registry has a row for each:
//! the primary one under a name that no source can spell.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_func, cbm_type_named};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_expression_nodes::kt_type_qn_of;
use crate::kotlin_member_lookup::{
    cbm_kotlin_lookup_property_type, kt_join_dot,
};
use crate::kotlin_primary_constructor::primary_constructor;
use crate::kotlin_trailing_lambda::trailing_lambda;
use crate::kotlin_type_node::{KotlinContext, cbm_kotlin_type_node_text};
use crate::native_scope::{cbm_scope_contains, cbm_scope_lookup};
use crate::native_tree::BorrowedNode;
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_alloc, cbm_arena_strndup,
};
use crate::registry_overloads::{
    cbm_registry_fallback, cbm_registry_visit_overloads,
};

type Name = *const c_char;

const PRIMARY: &CStr = c"<primary>";

#[repr(C)]
struct View {
    arena: *mut Arena,
    registry: *mut TypeRegistry,
    scope: *const c_void,
    enclosing_class: Name,
    source: Name,
    source_len: c_int,
}

/// The parameters of a registered constructor. The lists end with null and can be null.
#[repr(C)]
struct Parameters {
    names: *const Name,
    types: *const Type,
    min: c_int,
    max: c_int,
}

unsafe extern "C" {
    fn cbm_kotlin_constructor_view(ctx: *const KotlinContext) -> View;
    fn cbm_kotlin_constructor_parameters(
        row: *const RegisteredFunc,
    ) -> Parameters;
    fn cbm_kotlin_add_constructor(
        registry: *mut TypeRegistry,
        name: Name,
        qualified: Name,
        class: Name,
        signature: Type,
        min_args: c_int,
        max_args: c_int,
    );
    fn cbm_type_is_unknown(ty: Type) -> bool;
}

/// The items as a list in the arena that ends with null. Null if there is no memory.
pub(crate) unsafe fn arena_list<T>(
    arena: *mut Arena,
    items: &[*const T],
) -> *mut *const T {
    // SAFETY: One slot per item and one for the end fit in this allocation.
    unsafe {
        let list =
            cbm_arena_alloc(arena, (items.len() + 1) * size_of::<*const T>())
                .cast::<*const T>();
        if !list.is_null() {
            ptr::copy_nonoverlapping(items.as_ptr(), list, items.len());
            list.add(items.len()).write(ptr::null());
            ffi_output::written(list, items.len() + 1);
        }
        list
    }
}

/// Register the primary constructor of a class from its entries, as
/// [`primary_constructor`] writes them.
///
/// # Safety
///
/// The registry and the arena are live, and the class is a C string that lives as long.
pub(crate) unsafe fn register_primary(
    registry: *mut TypeRegistry,
    arena: *mut Arena,
    class: Name,
    entries: &[u8],
) {
    let (mut names, mut types) = (Vec::new(), Vec::new());
    let (mut min, mut vararg) = (0, false);
    // SAFETY: The arena copies the names, and the registry borrows them from it.
    unsafe {
        let copy = |text: &[u8]| {
            cbm_arena_strndup(arena, text.as_ptr().cast(), text.len())
                .cast_const()
        };
        for entry in entries
            .split(|&byte| byte == b'|')
            .filter(|entry| !entry.is_empty())
        {
            let start = entry
                .iter()
                .position(|byte| !b"~-=*".contains(byte))
                .unwrap_or(entry.len());
            let (marks, entry) = entry.split_at(start);
            let end = entry
                .iter()
                .position(|&byte| byte == b':')
                .unwrap_or(entry.len());
            let ty = entry.get(end + 1..).unwrap_or(b"?");
            names.push(copy(&entry[..end]));
            types.push(cbm_type_named(arena.cast(), copy(ty)));
            vararg |= marks.contains(&b'*');
            min += c_int::from(!marks.iter().any(|mark| b"=*".contains(mark)));
        }
        let max = if vararg {
            -1
        } else {
            c_int::try_from(names.len()).unwrap_or(-1)
        };
        let signature = cbm_type_func(
            arena.cast(),
            arena_list(arena, &names),
            arena_list(arena, &types),
            ptr::null_mut(),
        );
        cbm_kotlin_add_constructor(
            registry,
            ffi_output::c_str(PRIMARY),
            kt_join_dot(arena.cast(), class, ffi_output::c_str(PRIMARY)),
            class,
            signature,
            min,
            max,
        );
    }
}

/// Register the primary constructor of a class in the file of the context.
///
/// # Safety
///
/// The context is live, and the node is a class of its tree.
pub(crate) unsafe fn register_source_primary(
    ctx: *mut KotlinContext,
    class: Name,
    node: BorrowedNode<'_>,
) {
    // SAFETY: The context keeps its source and its registry alive.
    unsafe {
        let view = cbm_kotlin_constructor_view(ctx);
        let source = std::slice::from_raw_parts(
            view.source.cast::<u8>(),
            usize::try_from(view.source_len).unwrap_or(0),
        );
        if let Some(entries) = primary_constructor(node, source, None) {
            register_primary(view.registry, view.arena, class, &entries);
        }
    }
}

/// What is known of the type of an argument.
#[derive(Clone, Copy, PartialEq)]
enum Known<'a> {
    Nothing,
    /// An integer literal fits every integer type.
    Integer,
    Lambda,
    /// The last part of the name of the type.
    Class(&'a [u8]),
}

struct Argument<'a> {
    name: Option<Vec<u8>>,
    ty: Known<'a>,
}

/// The library types that no other class extends.
fn is_basic(name: &[u8]) -> bool {
    matches!(
        name,
        b"Boolean"
            | b"Byte"
            | b"Char"
            | b"Double"
            | b"Float"
            | b"Int"
            | b"Long"
            | b"Short"
            | b"String"
    )
}

fn last_part(name: &[u8]) -> &[u8] {
    name.rsplit(|&byte| byte == b'.').next().unwrap_or(name)
}

/// The name in the type, if it has one.
unsafe fn class_of<'a>(ty: Type) -> Known<'a> {
    // SAFETY: A type and its name live as long as the arena of the resolver.
    unsafe {
        if ty.is_null() || cbm_type_is_unknown(ty) {
            return Known::Nothing;
        }
        let name = kt_type_qn_of(ty);
        if name.is_null() {
            return Known::Nothing;
        }
        Known::Class(last_part(CStr::from_ptr(name).to_bytes()))
    }
}

/// The type of an argument, from the literal or the name alone. A full evaluation would
/// report the calls inside of the argument twice.
unsafe fn argument_type<'a>(
    ctx: *mut KotlinContext,
    view: &View,
    value: BorrowedNode<'_>,
) -> Known<'a> {
    match value.kind().to_bytes() {
        b"integer_literal" => Known::Integer,
        b"string_literal" | b"multiline_string_literal" => {
            Known::Class(b"String")
        }
        b"boolean_literal" => Known::Class(b"Boolean"),
        b"character_literal" => Known::Class(b"Char"),
        b"lambda_literal" | b"annotated_lambda" => Known::Lambda,
        // SAFETY: The context keeps its scope, its registry and their types alive.
        b"simple_identifier" => unsafe {
            let name = cbm_kotlin_type_node_text(ctx, value.as_raw());
            if name.is_null() {
                Known::Nothing
            } else if cbm_scope_contains(view.scope.cast(), name) {
                class_of(cbm_scope_lookup(view.scope.cast(), name))
            } else {
                class_of(cbm_kotlin_lookup_property_type(
                    view.registry,
                    view.enclosing_class,
                    name,
                ))
            }
        },
        _ => Known::Nothing,
    }
}

unsafe fn arguments<'a>(
    ctx: *mut KotlinContext,
    view: &View,
    call: BorrowedNode<'_>,
) -> Vec<Argument<'a>> {
    let suffix = child_kind(call, c"call_suffix").unwrap_or(call);
    let mut found: Vec<_> = child_kind(suffix, c"value_arguments")
        .into_iter()
        .flat_map(BorrowedNode::named_children)
        .filter(|child| child.kind() == c"value_argument")
        .map(|argument| {
            // SAFETY: The argument belongs to the tree of the context.
            unsafe {
                let named = argument.children().any(|c| c.kind() == c"=");
                let name = argument
                    .named_children()
                    .next()
                    .filter(|_| named)
                    .map(|node| cbm_kotlin_type_node_text(ctx, node.as_raw()))
                    .filter(|name| !name.is_null())
                    .map(|name| CStr::from_ptr(name).to_bytes().to_vec());
                let ty = argument
                    .named_children()
                    .last()
                    .map_or(Known::Nothing, |value| {
                        argument_type(ctx, view, value)
                    });
                Argument { name, ty }
            }
        })
        .collect();
    if trailing_lambda(call).is_some() {
        found.push(Argument {
            name: None,
            ty: Known::Lambda,
        });
    }
    found
}

fn accepts(parameter: Known<'_>, argument: Known<'_>) -> bool {
    let Known::Class(parameter) = parameter else {
        return true;
    };
    !is_basic(parameter)
        || match argument {
            Known::Nothing => true,
            Known::Integer => {
                matches!(parameter, b"Byte" | b"Int" | b"Long" | b"Short")
            }
            Known::Lambda => false,
            Known::Class(name) => name == parameter,
        }
}

/// How well a constructor fits: not at all, by its number of arguments and their names,
/// or by their known types too.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Fit {
    No,
    Count,
    Types,
}

unsafe fn list<'a, T>(items: *const *const T) -> &'a [*const T] {
    if items.is_null() {
        return &[];
    }
    // SAFETY: The registry keeps the list, which ends with null.
    unsafe {
        let mut len = 0;
        while !(*items.add(len)).is_null() {
            len += 1;
        }
        std::slice::from_raw_parts(items, len)
    }
}

unsafe fn fit(row: *const RegisteredFunc, arguments: &[Argument<'_>]) -> Fit {
    // SAFETY: The registry owns the row with its names and types.
    unsafe {
        let takes = cbm_kotlin_constructor_parameters(row);
        let count = c_int::try_from(arguments.len()).unwrap_or(c_int::MAX);
        if count < takes.min || (takes.max >= 0 && count > takes.max) {
            return Fit::No;
        }
        let names = list(takes.names);
        let types = list(takes.types);
        let mut result = Fit::Types;
        for (index, argument) in arguments.iter().enumerate() {
            let place = match &argument.name {
                // The parameters of a Java constructor have no names.
                Some(_) if names.is_empty() => continue,
                Some(name) => {
                    let Some(place) = names.iter().position(|&own| {
                        CStr::from_ptr(own).to_bytes() == name.as_slice()
                    }) else {
                        return Fit::No;
                    };
                    place
                }
                // A lambda behind the call is the last argument, and a `vararg`
                // takes all that follow.
                None if index + 1 == arguments.len()
                    && argument.ty == Known::Lambda
                    && !types.is_empty() =>
                {
                    types.len() - 1
                }
                None => index.min(types.len().saturating_sub(1)),
            };
            let parameter =
                types.get(place).map_or(Known::Nothing, |&ty| class_of(ty));
            if !accepts(parameter, argument.ty) {
                result = Fit::Count;
            }
        }
        result
    }
}

struct Search<'a> {
    arguments: &'a [Argument<'a>],
    found: bool,
    best: Fit,
}

unsafe extern "C" fn visit(
    ctx: *mut c_void,
    _index: c_int,
    row: *const RegisteredFunc,
    _signature: Type,
    _min_params: c_int,
) -> bool {
    // SAFETY: The synchronous visitor lends the search and a live row.
    unsafe {
        let search = &mut *ctx.cast::<Search<'_>>();
        let fit = fit(row, search.arguments);
        search.found = true;
        if fit > search.best {
            search.best = fit;
        }
    }
    false
}

/// The best fit of the constructors with this name, and none if the class has none.
unsafe fn best(
    registry: *const TypeRegistry,
    class: Name,
    name: Name,
    arguments: &[Argument<'_>],
) -> Option<Fit> {
    let mut search = Search {
        arguments,
        found: false,
        best: Fit::No,
    };
    let mut layer = registry;
    // SAFETY: The caller lends the registry and both names.
    unsafe {
        while !layer.is_null() {
            cbm_registry_visit_overloads(
                layer,
                class,
                name,
                visit,
                (&raw mut search).cast(),
            );
            layer = cbm_registry_fallback(layer);
        }
    }
    search.found.then_some(search.best)
}

/// What a call that constructs this class targets: the class itself, or `app.Box.Box`
/// for a secondary constructor. The number of arguments and their names decide, then
/// the types that are certain. If both kinds fit alike, the class is the target.
///
/// # Safety
///
/// The context is live, the class is a C string and the call belongs to its tree.
pub(crate) unsafe fn constructor_target(
    ctx: *mut KotlinContext,
    class: Name,
    call: BorrowedNode<'_>,
) -> Name {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let view = cbm_kotlin_constructor_view(ctx);
        let arguments = arguments(ctx, &view, call);
        let qualified = CStr::from_ptr(class).to_bytes();
        let short = class.add(qualified.len() - last_part(qualified).len());
        // The pass over one file has the name of its own source, the other pass that
        // of the graph.
        let secondary = [ffi_output::c_str(c"<init>"), short]
            .into_iter()
            .filter_map(|name| best(view.registry, class, name, &arguments))
            .reduce(|a, b| if b > a { b } else { a });
        let Some(secondary) = secondary else {
            return class;
        };
        let primary =
            best(view.registry, class, ffi_output::c_str(PRIMARY), &arguments);
        if primary.is_some_and(|primary| primary >= secondary) {
            class
        } else {
            kt_join_dot(view.arena.cast(), class, short)
        }
    }
}

/// Whether a method is a stored secondary constructor, as `app.Box.Box`. A call `Box(..)`
/// constructs the class and is no call on `this`.
///
/// # Safety
///
/// Both are C strings.
pub(crate) unsafe fn is_stored_constructor(qn: Name, name: Name) -> bool {
    // SAFETY: The caller lends both strings.
    let (qn, name) = unsafe {
        (
            CStr::from_ptr(qn).to_bytes(),
            CStr::from_ptr(name).to_bytes(),
        )
    };
    let mut parts = qn.rsplit(|&byte| byte == b'.');
    parts.next() == Some(name) && parts.next() == Some(name)
}
