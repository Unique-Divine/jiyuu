//! Append synthetic definitions for the graph targets of Python builtin calls.

use std::ffi::{CStr, c_char, c_void};

const BUILTINS: [(&CStr, &CStr, &CStr); 12] = [
    (c"builtins.len", c"len", c"Function"),
    (c"builtins.print", c"print", c"Function"),
    (c"builtins.str", c"str", c"Class"),
    (c"builtins.int", c"int", c"Class"),
    (c"builtins.list", c"list", c"Class"),
    (c"builtins.dict", c"dict", c"Class"),
    (c"builtins.range", c"range", c"Class"),
    (c"builtins.str.upper", c"upper", c"Method"),
    (c"builtins.str.lower", c"lower", c"Method"),
    (c"builtins.list.append", c"append", c"Method"),
    (c"builtins.list.pop", c"pop", c"Method"),
    (c"builtins.dict.get", c"get", c"Method"),
];

type PushDefinition = unsafe extern "C" fn(
    defs: *mut c_void,
    arena: *mut c_void,
    qualified_name: *const c_char,
    name: *const c_char,
    label: *const c_char,
    file_path: *const c_char,
    line: u32,
);

/// # Safety
/// C lends a live definition array and its arena to the append callback.
/// The callback may retain the static strings.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_py_inject_builtins(
    defs: *mut c_void,
    arena: *mut c_void,
    push: PushDefinition,
) {
    for (qualified_name, name, label) in BUILTINS {
        // SAFETY: The caller supplies the array, arena, and callback.
        unsafe {
            push(
                defs,
                arena,
                qualified_name.as_ptr(),
                name.as_ptr(),
                label.as_ptr(),
                c"<python-builtins>".as_ptr(),
                1,
            );
        }
    }
}
