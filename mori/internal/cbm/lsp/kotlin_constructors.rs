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
use crate::kotlin_ast_signature::{child_kind, type_kind};
use crate::kotlin_expression_nodes::kt_type_qn_of;
use crate::kotlin_member_lookup::kt_join_dot;
use crate::kotlin_primary_constructor::primary_constructor;
use crate::kotlin_trailing_lambda::trailing_lambda;
use crate::kotlin_type_imports::is_type_parameter;
use crate::kotlin_type_node::{
    KotlinContext, cbm_kotlin_eval_expression_type, cbm_kotlin_type_node_text,
};
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, TypeRegistry, cbm_arena_alloc, cbm_arena_strndup,
    cbm_registry_lookup_type,
};
use crate::registry_overloads::{
    cbm_registry_fallback, cbm_registry_visit_overloads,
};

type Name = *const c_char;

/// The largest number of arguments of a Kotlin function with a `vararg`. Any other
/// negative number means that nothing is known.
const VARARG: c_int = -1;

const PRIMARY: &CStr = c"<primary>";
pub(crate) const SECONDARY: &CStr = c"<init>";

#[repr(C)]
struct View {
    arena: *mut Arena,
    registry: *mut TypeRegistry,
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
    pub(crate) fn cbm_kotlin_redirect_calls(
        ctx: *mut KotlinContext,
        to: *mut c_void,
    ) -> *mut c_void;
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
    fn cbm_kotlin_navigation_member_text(
        ctx: *mut KotlinContext,
        navigation: &RawNode,
    ) -> *mut c_char;
    fn cbm_type_is_unknown(ty: Type) -> bool;
    fn cbm_kotlin_type_is_alias(
        registry: *const TypeRegistry,
        qualified: Name,
    ) -> bool;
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
            let ty = match entry.get(end + 1..) {
                None | Some([b'?', ..]) => b"?",
                Some(ty) => ty,
            };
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

/// The text of the file.
///
/// # Safety
///
/// The context is live and keeps its source for `'a`.
pub(crate) unsafe fn context_source<'a>(ctx: *const KotlinContext) -> &'a [u8] {
    // SAFETY: The caller lends the context, whose source has this many bytes.
    unsafe {
        let view = cbm_kotlin_constructor_view(ctx);
        std::slice::from_raw_parts(
            view.source.cast::<u8>(),
            usize::try_from(view.source_len).unwrap_or(0),
        )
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
        if let Some(entries) =
            primary_constructor(node, context_source(ctx), None)
        {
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
    /// A type parameter of the function or class around the call.
    TypeParameter,
    /// The last part of the name of the type.
    Class(&'a [u8]),
}

#[derive(Clone)]
struct Argument<'a> {
    name: Option<Vec<u8>>,
    /// `*list` passes the items of an array, which only a `vararg` takes.
    spread: bool,
    ty: Known<'a>,
}

/// A library class that no other class extends. A value of another class never fits it.
pub(crate) fn is_final(name: &[u8]) -> bool {
    matches!(
        name,
        b"Array"
            | b"Boolean"
            | b"BooleanArray"
            | b"Byte"
            | b"ByteArray"
            | b"Char"
            | b"CharArray"
            | b"Double"
            | b"DoubleArray"
            | b"Float"
            | b"FloatArray"
            | b"Int"
            | b"IntArray"
            | b"Long"
            | b"LongArray"
            | b"Pair"
            | b"Short"
            | b"ShortArray"
            | b"String"
            | b"Triple"
            | b"UByteArray"
            | b"UIntArray"
            | b"ULongArray"
            | b"UShortArray"
    )
}

/// The value that the name `it` means here. In the lambda of `text.let { .. }` that is
/// `text`. None in a lambda of `forEach` or of a function that Mori does not know: there the
/// resolver only has the type of something near it. Outside a lambda without parameters, `it`
/// is a name like any other.
unsafe fn meant_by_it<'tree>(
    ctx: *mut KotlinContext,
    value: BorrowedNode<'tree>,
) -> Option<BorrowedNode<'tree>> {
    let mut node = value;
    while let Some(parent) = node.parent() {
        node = parent;
        if node.kind() != c"lambda_literal"
            || child_kind(node, c"lambda_parameters").is_some()
        {
            continue;
        }
        while let Some(parent) = node.parent() {
            node = parent;
            if node.kind() == c"call_expression" {
                break;
            }
        }
        let callee = child_kind(node, c"navigation_expression")?;
        // SAFETY: The callee belongs to the tree of the context.
        let passes_receiver = unsafe {
            let member = cbm_kotlin_navigation_member_text(ctx, callee.as_raw());
            !member.is_null()
                && matches!(
                    CStr::from_ptr(member).to_bytes(),
                    b"let" | b"also" | b"takeIf" | b"takeUnless"
                )
        };
        return callee.named_children().next().filter(|_| passes_receiver);
    }
    Some(value)
}

/// The value of each argument between the parentheses.
fn values(
    call: BorrowedNode<'_>,
) -> impl Iterator<Item = Option<BorrowedNode<'_>>> {
    let suffix = child_kind(call, c"call_suffix").unwrap_or(call);
    child_kind(suffix, c"value_arguments")
        .into_iter()
        .flat_map(BorrowedNode::named_children)
        .filter(|child| child.kind() == c"value_argument")
        .map(|argument| argument.named_children().last())
}

/// Whether the source itself says that a value has this type. That is a literal, or a local
/// name whose declaration writes the type or a literal. Any other type is worked out, from
/// the short lists of library functions among others, and can be wrong.
///
/// # Safety
///
/// The value belongs to the tree of the live context.
unsafe fn is_certain(
    ctx: *mut KotlinContext,
    value: BorrowedNode<'_>,
    class: Option<&[u8]>,
) -> bool {
    // SAFETY: Every node belongs to the tree of the context, whose arena owns the texts.
    let text = |node: BorrowedNode<'_>| unsafe {
        let text = cbm_kotlin_type_node_text(ctx, node.as_raw());
        (!text.is_null()).then(|| CStr::from_ptr(text).to_bytes())
    };
    let is_literal =
        |node: BorrowedNode<'_>| node.kind().to_bytes().ends_with(b"_literal");
    if is_literal(value) || matches!(text(value), Some(b"true" | b"false")) {
        return true;
    }
    if !value.kind().to_bytes().ends_with(b"identifier") {
        return false;
    }
    if text(value) == Some(b"it") {
        // SAFETY: The value belongs to the tree of the context.
        match unsafe { meant_by_it(ctx, value) } {
            Some(meant) if meant.same_as(value) => {}
            // SAFETY: As above.
            Some(meant) => return unsafe { is_certain(ctx, meant, class) },
            None => return false,
        }
    }
    let names = |node: BorrowedNode<'_>| {
        child_kind(node, c"simple_identifier").and_then(text) == text(value)
    };
    let mut node = value;
    while let Some(parent) = node.parent() {
        match parent.kind().to_bytes() {
            // A member can hide the name, also one of a parent in another file.
            b"class_body" | b"enum_class_body" | b"object_literal" => {
                return false;
            }
            b"catch_block" if names(parent) => return false,
            _ => {}
        }
        let before: Vec<_> = parent
            .indexed_children()
            .take_while(|child| !child.same_as(node))
            .collect();
        // The value of a property does not see the property.
        let own = parent.kind() == c"property_declaration";
        node = parent;
        for &place in before.iter().rev().filter(|_| !own) {
            let holder = match place.kind().to_bytes() {
                b"property_declaration" => {
                    child_kind(place, c"multi_variable_declaration")
                        .unwrap_or(place)
                }
                b"variable_declaration"
                | b"when_subject"
                | b"multi_variable_declaration"
                | b"lambda_parameters"
                | b"function_value_parameters" => place,
                _ => continue,
            };
            let mut vararg = false;
            for child in std::iter::once(holder).chain(holder.indexed_children())
            {
                if child.kind() == c"parameter_modifiers" {
                    vararg = text(child).is_some_and(|words| {
                        words.windows(6).any(|word| word == b"vararg")
                    });
                    continue;
                }
                if !matches!(
                    child.kind().to_bytes(),
                    b"variable_declaration" | b"parameter"
                ) {
                    continue;
                }
                if !names(child) {
                    vararg = false;
                    continue;
                }
                let written = child.indexed_children().find(|&ty| type_kind(ty));
                return match (written, class) {
                    _ if vararg => false,
                    (Some(_), None) => true,
                    (Some(ty), Some(class)) => text(ty).is_some_and(|ty| {
                        let end = ty
                            .iter()
                            .position(|byte| b"<?".contains(byte))
                            .unwrap_or(ty.len());
                        last_part(ty[..end].trim_ascii()) == class
                    }),
                    (None, _) => {
                        holder.kind() == c"property_declaration"
                            && holder
                                .named_children()
                                .last()
                                .is_some_and(is_literal)
                    }
                };
            }
        }
    }
    false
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

/// The type of an argument.
///
/// # Safety
///
/// The value belongs to the tree of the live context.
unsafe fn argument_type<'a>(
    ctx: *mut KotlinContext,
    value: BorrowedNode<'_>,
) -> Known<'a> {
    match value.kind().to_bytes() {
        b"integer_literal" | b"hex_literal" | b"bin_literal" => Known::Integer,
        b"long_literal" => Known::Class(b"Long"),
        b"real_literal" => {
            // SAFETY: The caller lends the value and its context.
            let text = unsafe { cbm_kotlin_type_node_text(ctx, value.as_raw()) };
            let float = !text.is_null()
                // SAFETY: The text is a C string in the arena of the context.
                && unsafe { CStr::from_ptr(text) }
                    .to_bytes()
                    .last()
                    .is_some_and(|last| matches!(last, b'f' | b'F'));
            Known::Class(if float { b"Float" } else { b"Double" })
        }
        b"lambda_literal" | b"annotated_lambda" => Known::Lambda,
        // SAFETY: The caller lends the value and its context.
        b"infix_expression" if unsafe { is_pair(ctx, value) } => {
            Known::Class(b"Pair")
        }
        // SAFETY: As above. The type lives in the arena or in the registry.
        _ => match unsafe {
            class_of(cbm_kotlin_eval_expression_type(ctx, value.as_raw()))
        } {
            // `null` and `TODO()` fit more than one parameter.
            Known::Class(b"Nothing" | b"Any") => Known::Nothing,
            // SAFETY: The context keeps its source alive.
            Known::Class(name)
                if unsafe { is_own_parameter(ctx, value, name) } =>
            {
                Known::TypeParameter
            }
            known => known,
        },
    }
}

/// Whether the type of the value is one of the Kotlin library. The project can have a class
/// `Pair` or `Array` too, and that can have parents.
unsafe fn is_library_value(
    ctx: *mut KotlinContext,
    value: BorrowedNode<'_>,
) -> bool {
    if value.kind().to_bytes().ends_with(b"_literal") {
        return true;
    }
    // SAFETY: The value belongs to the tree of the live context. The type lives in the arena
    // or in the registry.
    unsafe {
        let name =
            kt_type_qn_of(cbm_kotlin_eval_expression_type(ctx, value.as_raw()));
        !name.is_null()
            && CStr::from_ptr(name).to_bytes().starts_with(b"kotlin.")
    }
}

/// Whether the name is a type parameter of the function or class around the value.
unsafe fn is_own_parameter(
    ctx: *mut KotlinContext,
    value: BorrowedNode<'_>,
    name: &[u8],
) -> bool {
    // SAFETY: The context lends its source for this call.
    unsafe {
        let view = cbm_kotlin_constructor_view(ctx);
        let len = usize::try_from(view.source_len).unwrap_or(0);
        !view.source.is_null()
            && is_type_parameter(
                value,
                name,
                std::slice::from_raw_parts(view.source.cast(), len),
            )
    }
}

/// Whether the expression is `a to b`.
unsafe fn is_pair(ctx: *mut KotlinContext, value: BorrowedNode<'_>) -> bool {
    value.named_children().nth(1).is_some_and(|operator| {
        // SAFETY: The operator belongs to the tree of the context.
        unsafe {
            let text = cbm_kotlin_type_node_text(ctx, operator.as_raw());
            !text.is_null() && CStr::from_ptr(text) == c"to"
        }
    })
}

unsafe fn arguments<'a>(
    ctx: *mut KotlinContext,
    call: BorrowedNode<'_>,
    counts: impl Fn(BorrowedNode<'_>) -> bool,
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
                    .filter(|&value| !spread && counts(value))
                    .map_or(Known::Nothing, |value| argument_type(ctx, value));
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
        Known::Lambda | Known::TypeParameter => !is_final(parameter),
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
/// A value of type `T` rarely fits a class, so it is taken to mean a type parameter too,
/// which the parameters store as unknown.
fn same(parameter: Known<'_>, argument: Known<'_>) -> bool {
    if argument == Known::TypeParameter {
        return matches!(parameter, Known::Nothing | Known::Class(b"?"));
    }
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

/// How well a constructor fits, and what the known types say if two fit alike: one more for
/// each argument that has the type of its parameter, and one less for each other argument
/// whose parameter takes nearly anything. Kotlin prefers the more specific parameter.
type Score = (Fit, i32);

unsafe fn fit(
    row: *const RegisteredFunc,
    arguments: &[Argument<'_>],
    known: &dyn Fn(Type) -> Known<'static>,
) -> Score {
    // SAFETY: The registry owns the row with its names and types.
    unsafe {
        let takes = cbm_kotlin_constructor_parameters(row);
        let count = c_int::try_from(arguments.len()).unwrap_or(c_int::MAX);
        let vararg = takes.max < 0;
        let spread = arguments.iter().any(|argument| argument.spread);
        if !vararg && (spread || count > takes.max) {
            return (Fit::No, 0);
        }
        if count < takes.min {
            return (Fit::No, 0);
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
        let mut evidence = 0;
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
                        return (Fit::No, 0);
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
            // The row does not say where a `vararg` stands. A value without a name can
            // belong to it, so any parameter up to this place can be meant.
            let first = if takes.max == VARARG
                && argument.name.is_none()
                && argument.ty != Known::Lambda
            {
                0
            } else {
                place
            };
            let parameter = (first..=place)
                .rev()
                .map(|place| {
                    types.get(place).map_or(Known::Nothing, |&ty| known(ty))
                })
                .max_by_key(|&ty| {
                    (same(ty, argument.ty), accepts(ty, argument.ty))
                })
                .unwrap_or(Known::Nothing);
            if same(parameter, argument.ty) {
                evidence += 1;
                continue;
            }
            if !accepts(parameter, argument.ty) {
                result = Fit::Count;
            } else if result > Fit::Types {
                result = Fit::Types;
            }
            if !matches!(parameter, Known::Class(name) if !is_open(name)) {
                evidence -= 1;
            }
        }
        (result, evidence)
    }
}

struct Search<'a> {
    arguments: &'a [Argument<'a>],
    known: &'a dyn Fn(Type) -> Known<'static>,
    found: bool,
    best: Score,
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
        let fit = fit(row, search.arguments, search.known);
        search.found = true;
        if fit > search.best {
            search.best = fit;
        }
    }
    false
}

/// The best fit of the constructors or methods with this name, and none if the class has none.
unsafe fn best(
    registry: *const TypeRegistry,
    class: Name,
    name: Name,
    arguments: &[Argument<'_>],
    known: &dyn Fn(Type) -> Known<'static>,
) -> Option<Score> {
    let mut search = Search {
        arguments,
        known,
        found: false,
        best: (Fit::No, 0),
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

/// Whether Mori knows a constructor of this class. An object or an interface has none.
///
/// # Safety
///
/// The context is live, and the class is a C string.
pub(crate) unsafe fn has_constructor(
    ctx: *mut KotlinContext,
    class: Name,
) -> bool {
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let registry = cbm_kotlin_constructor_view(ctx).registry;
        [PRIMARY, SECONDARY].into_iter().any(|name| {
            best(registry, class, ffi_output::c_str(name), &[], &|ty| {
                class_of(ty)
            })
            .is_some()
        })
    }
}

/// The target of a call that constructs a class, and how certain it is.
pub(crate) struct Target {
    pub(crate) qualified: Name,
    pub(crate) confidence: f32,
}

/// What a call that constructs this class targets: the class itself, or `app.Box.Box`
/// for a secondary constructor. The one that fits better decides, see [`Fit`]. If both
/// kinds fit alike, the class is the target. If the types only allow both, the arguments
/// of exactly the right type decide, and else it is the secondary one, but not with
/// certainty.
///
/// # Safety
///
/// The context is live, the class is a C string and the call belongs to its tree.
pub(crate) unsafe fn constructor_target(
    ctx: *mut KotlinContext,
    class: Name,
    call: BorrowedNode<'_>,
) -> Target {
    let certain = |qualified| Target {
        qualified,
        confidence: 0.95,
    };
    // SAFETY: The caller lends the context, whose registry owns every row.
    unsafe {
        let view = cbm_kotlin_constructor_view(ctx);
        let fit_of = |name, arguments| {
            best(
                view.registry,
                class,
                ffi_output::c_str(name),
                arguments,
                &|ty| class_of(ty),
            )
        };
        if fit_of(SECONDARY, &[]).is_none() {
            return certain(class);
        }
        // Only the type of this call is of interest if nothing takes its target.
        // This also keeps the work on nested calls small.
        let calls = cbm_kotlin_redirect_calls(ctx, ptr::null_mut());
        if calls.is_null() {
            return certain(class);
        }
        let arguments = arguments(ctx, call, |_| true);
        cbm_kotlin_redirect_calls(ctx, calls);

        let secondary = fit_of(SECONDARY, &arguments);
        let primary = fit_of(PRIMARY, &arguments);
        let qualified = CStr::from_ptr(class).to_bytes();
        let short = class.add(qualified.len() - last_part(qualified).len());
        let method = kt_join_dot(view.arena.cast(), class, short);
        let (Some(primary), Some(secondary)) = (primary, secondary) else {
            return certain(method);
        };
        // Both fit, as far as the known types say. An equal score of a type parameter
        // decides nothing either: the type `() -> T` is as unknown as `T`. Without one,
        // it is the same constructor of an `expect` and an `actual` class.
        let generic = arguments
            .iter()
            .any(|argument| argument.ty == Known::TypeParameter);
        let open = generic && primary.0 >= Fit::Types && primary == secondary
            || primary.0 == Fit::Types && secondary.0 == Fit::Types;
        let takes_secondary =
            secondary > primary || (open && secondary == primary);
        Target {
            qualified: if takes_secondary { method } else { class },
            confidence: if open { 0.65 } else { 0.95 },
        }
    }
}

/// The arguments of a call, with the types that say for certain what a parameter is not.
pub(crate) struct KnownArguments {
    registry: *const TypeRegistry,
    arguments: Vec<Argument<'static>>,
    /// The same with every type that the resolver works out. It can be wrong, so it only
    /// tells which of several functions fits better.
    likely: Vec<Argument<'static>>,
}

impl KnownArguments {
    /// Only literals and plain names count. The type of a nested call would be worked out
    /// once more for each call around it.
    ///
    /// # Safety
    ///
    /// The context is live, and the call belongs to its tree.
    pub(crate) unsafe fn new(
        ctx: *mut KotlinContext,
        call: BorrowedNode<'_>,
    ) -> Self {
        // SAFETY: The caller lends the context and the call.
        unsafe {
            // Only the types are of interest here, not the uses of the names.
            let calls = cbm_kotlin_redirect_calls(ctx, ptr::null_mut());
            let mut arguments = arguments(ctx, call, |value| {
                let kind = value.kind().to_bytes();
                if kind.ends_with(b"_literal") {
                    return true;
                }
                if !kind.ends_with(b"identifier") {
                    return false;
                }
                let name = cbm_kotlin_type_node_text(ctx, value.as_raw());
                name.is_null()
                    || CStr::from_ptr(name) != c"it"
                    || meant_by_it(ctx, value).is_some()
            });
            let likely = arguments.clone();
            for (argument, value) in arguments.iter_mut().zip(values(call)) {
                let certain = match argument.ty {
                    // A value of a class that others extend can be of any of them.
                    Known::Class(name) => {
                        is_final(name)
                            && value.is_some_and(|value| {
                                is_certain(ctx, value, Some(name))
                                    && is_library_value(ctx, value)
                            })
                    }
                    Known::TypeParameter => {
                        value.is_some_and(|value| is_certain(ctx, value, None))
                    }
                    _ => true,
                };
                if !certain {
                    argument.ty = Known::Nothing;
                }
            }
            cbm_kotlin_redirect_calls(ctx, calls);
            Self {
                registry: cbm_kotlin_constructor_view(ctx).registry,
                arguments,
                likely,
            }
        }
    }

    /// How many arguments seem to have exactly the type that the function declares for
    /// them, or `None` if it cannot take them.
    ///
    /// # Safety
    ///
    /// The registry owns the row.
    pub(crate) unsafe fn exact(
        &self,
        function: *const RegisteredFunc,
    ) -> Option<i32> {
        // SAFETY: The caller lends the row.
        unsafe {
            self.fit(function)
                .then(|| fit(function, &self.likely, &|ty| class_of(ty)).1)
        }
    }

    /// The class of a parameter, if it names one for certain. The text `Text` can be an
    /// alias of `String`, and `Element` a type parameter.
    unsafe fn class(&self, ty: Type) -> Known<'static> {
        // SAFETY: The registry owns the type and its row.
        unsafe {
            match class_of(ty) {
                Known::Class(name) if !is_final(name) => {
                    let row = cbm_registry_lookup_type(
                        self.registry,
                        kt_type_qn_of(ty),
                    );
                    if row.is_null()
                        || cbm_kotlin_type_is_alias(
                            self.registry,
                            kt_type_qn_of(ty),
                        )
                    {
                        Known::Nothing
                    } else {
                        Known::Class(name)
                    }
                }
                known => known,
            }
        }
    }

    /// Whether they rule out every method `class.name`.
    ///
    /// # Safety
    ///
    /// The registry is live, and the names are C strings.
    pub(crate) unsafe fn rule_out(&self, class: Name, name: Name) -> bool {
        self.arguments.iter().any(|argument| {
            matches!(argument.ty, Known::Class(_) | Known::Integer)
        })
            // SAFETY: The caller lends the registry and the names.
            && unsafe {
                best(self.registry, class, name, &self.arguments, &|ty| {
                    self.class(ty)
                })
            }
            .is_some_and(|score| score.0 < Fit::Types)
    }

    /// Whether the function in a property can take them, by its parameters as
    /// [`function_parameters`](crate::kotlin_type_imports::function_parameters) writes them.
    pub(crate) fn fit_property(&self, parameters: &[u8]) -> bool {
        let list = parameters
            .strip_prefix(b"(")
            .and_then(|list| list.strip_suffix(b")"))
            .unwrap_or(b"*");
        if list == b"*" {
            return true;
        }
        let names = list
            .split(|&byte| byte == b',')
            .filter(|name| !name.is_empty());
        names.clone().count() == self.arguments.len()
            && names
                .zip(&self.arguments)
                .all(|(name, argument)| accepts(Known::Class(name), argument.ty))
    }

    /// Whether the function can take them.
    ///
    /// # Safety
    ///
    /// The registry owns the row.
    pub(crate) unsafe fn fit(&self, function: *const RegisteredFunc) -> bool {
        // SAFETY: The caller lends the row.
        unsafe {
            fit(function, &self.arguments, &|ty| self.class(ty)).0 >= Fit::Types
        }
    }

    /// Whether every argument has the type of its parameter for certain.
    ///
    /// # Safety
    ///
    /// The registry owns the row.
    pub(crate) unsafe fn surely_fit(
        &self,
        function: *const RegisteredFunc,
    ) -> bool {
        // SAFETY: The caller lends the row.
        let (fit, same) =
            unsafe { fit(function, &self.arguments, &|ty| self.class(ty)) };
        fit >= Fit::Types
            && usize::try_from(same).is_ok_and(|n| n == self.arguments.len())
    }
}

#[cfg(test)]
mod tests {
    use super::Known::{Class, Integer, Lambda, Nothing, TypeParameter};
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
        assert!(same(Class(b"?"), TypeParameter));
        assert!(!same(Class(b"Dog"), TypeParameter));
    }
}
