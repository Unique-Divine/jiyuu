//! Parse C++ template type nodes using the native type arena and registry.

use std::ffi::{c_char, c_void};
use std::ptr::null;

use crate::c_qualified_name::cbm_rust_c_build_qn;
use crate::ffi_output::{c_str, written};
use crate::go_eval::native::{Type, cbm_type_named, cbm_type_unknown};
use crate::java_type_node::cbm_arena_sprintf;
use crate::native_tree::{BorrowedNode, RawNode};
use crate::native_type_registry::{
    Arena, TypeRegistry, cbm_registry_lookup_type,
};
use crate::node_helpers::cbm_node_text;
use crate::ts_type_text::ffi::cbm_type_template;

#[repr(C)]
pub(crate) struct TemplateTypeParser {
    pub(crate) native: *mut c_void,
    pub(crate) arena: *mut Arena,
    pub(crate) registry: *const TypeRegistry,
    pub(crate) source: *const c_char,
    module: *const c_char,
    namespace: *const c_char,
    pub(crate) namespace_alias:
        unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char,
    pub(crate) parse_argument:
        unsafe extern "C" fn(*mut c_void, *const RawNode) -> Type,
}

impl TemplateTypeParser {
    /// The spelling and parser view must stay live throughout lookup.
    unsafe fn resolve_name(
        &self,
        name: *const c_char,
        qualified: bool,
    ) -> *const c_char {
        // SAFETY: The arena and registry own the strings involved in each lookup.
        unsafe {
            if !cbm_registry_lookup_type(self.registry, name).is_null() {
                return name;
            }
            let arena = self.arena.cast();
            let format = c_str(c"%s.%s");
            if !self.module.is_null() {
                let candidate =
                    cbm_arena_sprintf(arena, format, self.module, name);
                if !cbm_registry_lookup_type(self.registry, candidate).is_null()
                {
                    return candidate;
                }
            }
            if qualified {
                return name;
            }
            if !self.namespace.is_null() {
                let candidate =
                    cbm_arena_sprintf(arena, format, self.namespace, name);
                if !cbm_registry_lookup_type(self.registry, candidate).is_null()
                {
                    return candidate;
                }
                if !self.module.is_null() {
                    let candidate = cbm_arena_sprintf(
                        arena,
                        c_str(c"%s.%s.%s"),
                        self.module,
                        self.namespace,
                        name,
                    );
                    if !cbm_registry_lookup_type(self.registry, candidate)
                        .is_null()
                    {
                        return candidate;
                    }
                }
            }
            let candidate = cbm_arena_sprintf(arena, c_str(c"std.%s"), name);
            if !cbm_registry_lookup_type(self.registry, candidate).is_null() {
                return candidate;
            }
            name
        }
    }
}

/// The caller lends its parser context, a live template node, and its optional
/// scope node. The argument callback may reenter the parser.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_c_parse_template_type(
    parser: &TemplateTypeParser,
    node: RawNode,
    scope: RawNode,
    qualified: bool,
) -> Type {
    // SAFETY: The caller keeps all view fields and the source tree live. The
    // view does not borrow mutable state from the recursive C parser.
    unsafe {
        let arena = parser.arena.cast();
        let mut prefix = if scope.is_null() {
            null()
        } else {
            cbm_node_text(arena, scope, parser.source)
        };
        if !prefix.is_null() {
            let alias = (parser.namespace_alias)(parser.native, prefix);
            if !alias.is_null() {
                prefix = alias;
            }
        }

        let node = BorrowedNode::from_root(&node);
        let Some(leaf) = node.field(c"name") else {
            return cbm_type_unknown();
        };
        let leaf = cbm_node_text(arena, *leaf.as_raw(), parser.source);
        if leaf.is_null() {
            return cbm_type_unknown();
        }
        let text = if prefix.is_null() {
            leaf.cast_const()
        } else {
            cbm_arena_sprintf(arena, c_str(c"%s::%s"), prefix, leaf)
        };
        let name = parser
            .resolve_name(cbm_rust_c_build_qn(parser.arena, text), qualified);

        // The type constructor adds a terminator to its arena copy.
        let mut types = [null(); 15];
        let mut count = 0;
        if let Some(arguments) = node.field(c"arguments") {
            for argument in arguments.named_children() {
                let argument = if argument.kind() == c"type_descriptor" {
                    let Some(first) = argument.named_children().next() else {
                        continue;
                    };
                    first
                } else {
                    argument
                };
                written(argument.as_raw(), 1);
                types[count] =
                    (parser.parse_argument)(parser.native, argument.as_raw());
                count += 1;
                if count == types.len() {
                    break;
                }
            }
        }
        if count == 0 {
            return cbm_type_named(arena, name);
        }
        written(types.as_ptr(), count);
        cbm_type_template(arena, name, types.as_ptr(), count as i32)
    }
}
