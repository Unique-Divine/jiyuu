//! Arena-backed pending links for C and C++ expression evaluation.

use std::ffi::c_int;
use std::ptr;

use crate::ffi_output::{write, written};
use crate::native_tree::RawNode;
use crate::native_type_registry::{Arena, cbm_arena_alloc};

const INITIAL_CAPACITY: c_int = 64;

/// The caller owns the stack state. A nonzero capacity describes live
/// storage whose first `len` entries are initialized. The arena owns any
/// new storage. Failure leaves the stack intact.
#[unsafe(no_mangle)]
pub(super) unsafe extern "C" fn cbm_rust_c_eval_chain_push(
    arena: *mut Arena,
    nodes: &mut *mut RawNode,
    len: &mut c_int,
    capacity: &mut c_int,
    link: RawNode,
) -> bool {
    // SAFETY: The caller lends the initialized prefix and writable slots.
    // Arena growth allocates distinct storage and retains the old buffer.
    unsafe {
        if *len == *capacity {
            let next = if *capacity == 0 {
                INITIAL_CAPACITY
            } else {
                let Some(next) = capacity.checked_mul(2) else {
                    return false;
                };
                next
            };
            let Some(bytes) = (next as usize).checked_mul(size_of::<RawNode>())
            else {
                return false;
            };
            let grown = cbm_arena_alloc(arena, bytes).cast::<RawNode>();
            if grown.is_null() {
                return false;
            }
            if *len > 0 {
                ptr::copy_nonoverlapping(*nodes, grown, *len as usize);
                written(grown, *len as usize);
            }
            *nodes = grown;
            *capacity = next;
        }
        write((*nodes).add(*len as usize), link);
        *len += 1;
        true
    }
}
