//! Register the top-level paths reported by rustdoc JSON.

use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_slice, cbm_type_unknown,
};
use crate::native_type_registry::{Arena, TypeRegistry};
use crate::pkgmap::json::{Document, Value};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;
use std::slice;

const MAX_TYPE_ITEMS: usize = 8;
const MAX_PATH_BYTES: usize = 1023;

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_type_reference(arena: *mut Arena, element: Type) -> Type;
    fn cbm_type_tuple(
        arena: *mut c_void,
        elements: *const Type,
        count: c_int,
    ) -> Type;
    fn cbm_type_template(
        arena: *mut c_void,
        name: *const c_char,
        args: *const Type,
        count: c_int,
    ) -> Type;
    fn cbm_rustdoc_register_type(
        registry: *mut TypeRegistry,
        arena: *mut Arena,
        qn: *const c_char,
        name: *const c_char,
        is_interface: bool,
    );
    fn cbm_rustdoc_register_function(
        registry: *mut TypeRegistry,
        arena: *mut Arena,
        qn: *const c_char,
        name: *const c_char,
        returns: Type,
    );
}

fn join_path(
    path: Value<'_>,
    prefix: &[u8],
    buffer: &mut [u8; MAX_PATH_BYTES + 1],
) -> Option<usize> {
    let parts = path.array()?;
    let mut length = prefix.len().min(MAX_PATH_BYTES);
    buffer[..length].copy_from_slice(&prefix[..length]);
    for (index, part) in parts.filter_map(Value::string).enumerate() {
        if index == 0 && !prefix.is_empty() && part == prefix {
            continue;
        }
        if length > 0 && length < MAX_PATH_BYTES {
            buffer[length] = b'.';
            length += 1;
        }
        let size = part.len().min(MAX_PATH_BYTES - length);
        buffer[length..length + size].copy_from_slice(&part[..size]);
        length += size;
        if length == MAX_PATH_BYTES {
            break;
        }
    }
    (length != 0).then_some(length)
}

struct Registry {
    registry: *mut TypeRegistry,
    arena: *mut Arena,
}

impl Registry {
    fn parse_type(&self, value: Value<'_>) -> Type {
        // SAFETY: The caller lends the arena for ingestion. The C constructors
        // copy names and child arrays, and every child is an arena type or the
        // native unknown singleton.
        unsafe {
            if let Some(primitive) = value.get(c"primitive").c_string() {
                return cbm_type_builtin(self.arena, primitive.as_ptr());
            }
            let resolved = value.get(c"resolved_path");
            if resolved.is_object() {
                let Some(name) = resolved.get(c"name").c_string() else {
                    return cbm_type_unknown();
                };
                let args =
                    resolved.get(c"args").get(c"angle_bracketed").get(c"args");
                if let Some(args) = args.array() {
                    let mut types = [null(); MAX_TYPE_ITEMS];
                    let mut count = 0;
                    for arg in args
                        .map(|arg| arg.get(c"type"))
                        .filter(|arg| !arg.is_missing())
                        .take(MAX_TYPE_ITEMS)
                    {
                        types[count] = self.parse_type(arg);
                        count += 1;
                    }
                    if count > 0 {
                        cbm_ffi_mark_written(
                            types.as_ptr().cast(),
                            size_of_val(&types[..count]),
                        );
                        return cbm_type_template(
                            self.arena.cast(),
                            name.as_ptr(),
                            types.as_ptr(),
                            count as c_int,
                        );
                    }
                }
                return cbm_type_named(self.arena, name.as_ptr());
            }
            let borrowed = value.get(c"borrowed_ref");
            if borrowed.is_object() {
                return cbm_type_reference(
                    self.arena,
                    self.parse_type(borrowed.get(c"type")),
                );
            }
            let slice = value.get(c"slice");
            if !slice.is_missing() {
                return cbm_type_slice(self.arena, self.parse_type(slice));
            }
            let array = value.get(c"array");
            if array.is_object() {
                return cbm_type_slice(
                    self.arena,
                    self.parse_type(array.get(c"type")),
                );
            }
            if let Some(tuple) = value.get(c"tuple").array() {
                let count = tuple.len().min(MAX_TYPE_ITEMS);
                if count == 0 {
                    return cbm_type_builtin(self.arena, c"()".as_ptr());
                }
                let mut types = [null(); MAX_TYPE_ITEMS];
                for (slot, item) in types.iter_mut().zip(tuple) {
                    *slot = self.parse_type(item);
                }
                if count == 1 {
                    return types[0];
                }
                cbm_ffi_mark_written(
                    types.as_ptr().cast(),
                    size_of_val(&types[..count]),
                );
                return cbm_type_tuple(
                    self.arena.cast(),
                    types.as_ptr(),
                    count as c_int,
                );
            }
            cbm_type_unknown()
        }
    }

    fn ingest(&self, doc: &Document, prefix: &[u8]) -> c_int {
        let root = doc.root();
        let paths = root.get(c"paths");
        let mut count = 0;
        for (key, item) in root.get(c"index").pairs() {
            let (Some(id), Some(name)) =
                (key.c_string(), item.get(c"name").c_string())
            else {
                continue;
            };
            let inner = item.get(c"inner");
            if !inner.is_object() {
                continue;
            }
            let path = paths.get(id);
            let mut joined = [0; MAX_PATH_BYTES + 1];
            let qn = join_path(path.get(c"path"), prefix, &mut joined).map_or(
                null(),
                |length| {
                    // SAFETY: The slice and its trailing NUL are initialized.
                    unsafe {
                        cbm_ffi_mark_written(joined.as_ptr().cast(), length + 1)
                    };
                    joined.as_ptr().cast()
                },
            );

            // SAFETY: The registry and arena are live. The registration
            // bridge copies the borrowed names before returning.
            unsafe {
                match path.get(c"kind").string() {
                    Some(b"struct" | b"enum" | b"union" | b"trait") => {
                        let is_interface =
                            path.get(c"kind").string() == Some(b"trait");
                        cbm_rustdoc_register_type(
                            self.registry,
                            self.arena,
                            qn,
                            name.as_ptr(),
                            is_interface,
                        );
                    }
                    Some(b"function") if !qn.is_null() => {
                        let output =
                            inner.get(c"function").get(c"decl").get(c"output");
                        let returns = if output.is_missing() || output.is_null()
                        {
                            let unit = c"()";
                            cbm_ffi_mark_written(
                                unit.as_ptr().cast(),
                                unit.to_bytes_with_nul().len(),
                            );
                            cbm_type_builtin(self.arena, unit.as_ptr())
                        } else {
                            self.parse_type(output)
                        };
                        cbm_rustdoc_register_function(
                            self.registry,
                            self.arena,
                            qn,
                            name.as_ptr(),
                            returns,
                        );
                    }
                    _ => continue,
                }
            }
            count += 1;
        }
        count
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_rustdoc_ingest(
    registry: *mut TypeRegistry,
    arena: *mut Arena,
    json: *const c_char,
    len: c_int,
    prefix: *const c_char,
) -> c_int {
    if registry.is_null() || arena.is_null() || json.is_null() {
        return 0;
    }
    // SAFETY: The caller supplies readable JSON through len or its NUL
    // terminator. A nonnull prefix is NUL-terminated.
    let (json, prefix) = unsafe {
        let json = if len > 0 {
            slice::from_raw_parts(json.cast(), len as usize)
        } else {
            CStr::from_ptr(json).to_bytes()
        };
        let prefix = if prefix.is_null() {
            &[]
        } else {
            CStr::from_ptr(prefix).to_bytes()
        };
        (json, prefix)
    };
    Document::read(json)
        .map_or(0, |doc| Registry { registry, arena }.ingest(&doc, prefix))
}
