//! Choose between the primary and the secondary constructors of a Kotlin class.
//!
//! The graph has no node for a primary constructor, so a call to it targets the class.
//! A secondary constructor is the method `app.Box.Box`. The registry has a row for each,
//! under names that no source can spell. So a call `Box(..)` finds only a real method of
//! that name on `this`.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use crate::ffi_output;
use crate::go_eval::native::{Type, cbm_type_func, cbm_type_named};
use crate::kotlin_ast_signature::child_kind;
use crate::kotlin_bare_call::stdlib_return;
use crate::kotlin_expression_nodes::{
    kotlin_resolve_function_name, kt_type_qn_of,
};
use crate::kotlin_member_lookup::{
    cbm_kotlin_lookup_property_type, kt_join_dot,
};
use crate::kotlin_names::is_class;
use crate::kotlin_primary_constructor::primary_constructor;
use crate::kotlin_trailing_lambda::trailing_lambda;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_type_node_text, kotlin_resolve_class_name,
};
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
pub(crate) const SECONDARY: &CStr = c"<init>";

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
        if let Some(entries) = primary_constructor(node, source) {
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
    /// `*list` passes the items of an array, which only a `vararg` takes.
    spread: bool,
    ty: Known<'a>,
}

/// A library class that no other class extends. A value of another class never fits it.
fn is_final(name: &[u8]) -> bool {
    matches!(
        name,
        b"Boolean"
            | b"Byte"
            | b"Char"
            | b"Double"
            | b"Float"
            | b"Int"
            | b"Long"
            | b"Pair"
            | b"Short"
            | b"String"
            | b"Triple"
    ) || name.ends_with(b"Array")
}

/// What a value of a final class can also be passed as. A name such as `T` or `K1` can be a
/// type parameter, which the stored types do not mark.
fn is_open(name: &[u8]) -> bool {
    matches!(
        name,
        b"?" | b"Any"
            | b"CharSequence"
            | b"Comparable"
            | b"Number"
            | b"Serializable"
    ) || (name.len() <= 2 && name.first().is_some_and(u8::is_ascii_uppercase))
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
        b"integer_literal" | b"hex_literal" | b"bin_literal" => Known::Integer,
        b"long_literal" => Known::Class(b"Long"),
        b"string_literal" | b"multiline_string_literal" => {
            Known::Class(b"String")
        }
        b"boolean_literal" => Known::Class(b"Boolean"),
        b"character_literal" => Known::Class(b"Char"),
        b"lambda_literal" | b"annotated_lambda" => Known::Lambda,
        // SAFETY: The value belongs to the tree of the context.
        b"infix_expression" => unsafe {
            let operator = value
                .named_children()
                .nth(1)
                .map_or(ptr::null_mut(), |node| {
                    cbm_kotlin_type_node_text(ctx, node.as_raw())
                });
            if !operator.is_null() && CStr::from_ptr(operator) == c"to" {
                Known::Class(b"Pair")
            } else {
                Known::Nothing
            }
        },
        // SAFETY: As above. The class name lives in the registry or the arena.
        b"call_expression" => unsafe { made_by(ctx, value) },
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

/// The class that a call such as `Dog(1)` or `listOf(1)` makes.
unsafe fn made_by<'a>(
    ctx: *mut KotlinContext,
    call: BorrowedNode<'_>,
) -> Known<'a> {
    // SAFETY: The call belongs to the tree of the live context.
    unsafe {
        let name = child_kind(call, c"simple_identifier")
            .map_or(ptr::null_mut(), |node| {
                cbm_kotlin_type_node_text(ctx, node.as_raw())
            });
        if name.is_null() {
            return Known::Nothing;
        }
        let class = kotlin_resolve_class_name(ctx, name);
        if !class.is_null() && is_class(ctx, class) {
            return Known::Class(last_part(CStr::from_ptr(class).to_bytes()));
        }
        let function = kotlin_resolve_function_name(ctx, name);
        if function.is_null() {
            return Known::Nothing;
        }
        stdlib_return(CStr::from_ptr(function))
            // `TODO()` fits every parameter.
            .filter(|&class| class != c"kotlin.Nothing")
            .map_or(Known::Nothing, |class| {
                Known::Class(last_part(class.to_bytes()))
            })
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
                let spread = argument.children().any(|child| {
                    matches!(
                        child.kind().to_bytes(),
                        b"*" | b"spread_expression"
                    )
                });
                let ty = argument
                    .named_children()
                    .last()
                    .filter(|_| !spread)
                    .map_or(Known::Nothing, |value| {
                        argument_type(ctx, view, value)
                    });
                Argument { name, spread, ty }
            }
        })
        .collect();
    if trailing_lambda(call).is_some() {
        found.push(Argument {
            name: None,
            spread: false,
            ty: Known::Lambda,
        });
    }
    found
}

/// Whether a parameter can take an argument, as far as their types are known.
fn accepts(parameter: Known<'_>, argument: Known<'_>) -> bool {
    let Known::Class(parameter) = parameter else {
        return true;
    };
    match argument {
        Known::Nothing => true,
        Known::Integer => {
            is_open(parameter)
                || matches!(parameter, b"Byte" | b"Int" | b"Long" | b"Short")
        }
        Known::Lambda => !is_final(parameter),
        Known::Class(name) => {
            name == parameter
                || if is_final(name) {
                    is_open(parameter)
                } else {
                    !is_final(parameter)
                }
        }
    }
}

/// Whether an argument has the type of the parameter itself, not only one that fits.
fn same(parameter: Known<'_>, argument: Known<'_>) -> bool {
    matches!(parameter, Known::Class(_))
        && (parameter == argument
            || (argument == Known::Integer && parameter == Known::Class(b"Int")))
}

/// How well a constructor fits, from the worst to the best.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
enum Fit {
    No,
    /// By the number of arguments and their names.
    Count,
    /// No known type of an argument rules it out.
    Types,
    /// Every argument is known to have the type of its parameter. A constructor with a
    /// `vararg` stays below this, because Kotlin prefers one without it.
    Same,
    /// And no parameter needs its default value.
    Exact,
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
        let vararg = takes.max < 0;
        let spread = arguments.iter().any(|argument| argument.spread);
        if !vararg && (spread || count > takes.max) {
            return Fit::No;
        }
        if count < takes.min {
            return Fit::No;
        }
        let names = list(takes.names);
        let types = list(takes.types);
        let mut result = if vararg {
            Fit::Types
        } else if arguments.len() < types.len() {
            Fit::Same
        } else {
            Fit::Exact
        };
        for (index, argument) in arguments.iter().enumerate() {
            let place = match &argument.name {
                // The parameters of a Java constructor have no names.
                Some(_) if names.is_empty() => {
                    if result > Fit::Types {
                        result = Fit::Types;
                    }
                    continue;
                }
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
            } else if !same(parameter, argument.ty) && result > Fit::Types {
                result = Fit::Types;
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
/// for a secondary constructor. The one that fits better decides, see [`Fit`]. If both
/// kinds fit alike, the class is the target.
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
        let secondary = best(
            view.registry,
            class,
            ffi_output::c_str(SECONDARY),
            &arguments,
        );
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

#[cfg(test)]
mod tests {
    use super::Known::{Class, Integer, Lambda, Nothing};
    use super::{accepts, same};

    #[test]
    fn known_types_rule_out_a_parameter() {
        for (parameter, argument, fits) in [
            ("Int", Integer, true),
            ("String", Integer, false),
            ("Dog", Integer, false),
            ("T", Integer, true),
            ("?", Class(b"Int"), true),
            ("Any", Class(b"String"), true),
            ("List", Class(b"String"), false),
            ("Array", Class(b"Column"), false),
            ("Column", Class(b"Array"), false),
            // A class can extend another one, or be an alias of it.
            ("Animal", Class(b"Dog"), true),
            ("Int", Class(b"List"), false),
            ("Int", Lambda, false),
            ("Handler", Lambda, true),
            ("Int", Nothing, true),
        ] {
            assert_eq!(
                accepts(Class(parameter.as_bytes()), argument),
                fits,
                "{parameter}"
            );
        }
        assert!(accepts(Nothing, Integer));
    }

    #[test]
    fn only_a_known_type_is_the_same() {
        assert!(same(Class(b"Dog"), Class(b"Dog")));
        assert!(same(Class(b"Int"), Integer));
        assert!(!same(Class(b"Long"), Integer));
        assert!(!same(Class(b"Animal"), Class(b"Dog")));
        assert!(!same(Class(b"Dog"), Nothing));
        assert!(!same(Nothing, Nothing));
    }
}
