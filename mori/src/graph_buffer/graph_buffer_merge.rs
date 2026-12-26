use std::cmp::Reverse;
use std::collections::{HashMap, TryReserveError};
use std::ffi::{CStr, c_char, c_int};

use crate::native_graph_buffer::Node;

type AccountRemap = extern "C" fn(usize, bool);

pub(super) struct IdRemap {
    pub(super) ids: HashMap<i64, i64>,
    accounted_bytes: usize,
    account: AccountRemap,
}

impl IdRemap {
    pub(super) fn new(account: AccountRemap) -> Self {
        Self {
            ids: HashMap::new(),
            accounted_bytes: 0,
            account,
        }
    }

    pub(super) fn reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), TryReserveError> {
        self.ids.try_reserve(additional)?;
        // HashMap guarantees storage for this many entries. This is a live
        // byte floor independent of the table's private layout and allocator.
        let bytes = self.ids.capacity() * size_of::<(i64, i64)>();
        if bytes > self.accounted_bytes {
            (self.account)(bytes - self.accounted_bytes, true);
            self.accounted_bytes = bytes;
        }
        Ok(())
    }
}

impl Drop for IdRemap {
    fn drop(&mut self) {
        if self.accounted_bytes != 0 {
            (self.account)(self.accounted_bytes, false);
        }
    }
}

/// Choose the same canonical definition as native upsert. Full ties refresh
/// the existing definition with the incoming one.
///
/// The caller has already handled the structural container guard.
///
/// # Safety
/// Both pointers and their non-null string fields stay readable for the call.
pub(super) unsafe fn mori_gbuf_source_wins(
    existing: *const Node,
    existing_rank: c_int,
    source: *const Node,
    source_rank: c_int,
) -> bool {
    unsafe fn text(field: &*const c_char) -> &[u8] {
        if field.is_null() {
            return b"";
        }
        // SAFETY: the caller lends the initialized NUL-terminated field.
        unsafe { CStr::from_ptr(*field).to_bytes() }
    }

    // SAFETY: the caller lends both nodes and their fields for comparison.
    unsafe {
        let existing = &*existing;
        let source = &*source;
        (
            source_rank,
            Reverse(text(&source.file_path)),
            source.start_line,
            text(&source.name),
            text(&source.label),
        ) >= (
            existing_rank,
            Reverse(text(&existing.file_path)),
            existing.start_line,
            text(&existing.name),
            text(&existing.label),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::{IdRemap, TryReserveError};

    thread_local! {
        static LIVE_BYTES: Cell<usize> = const { Cell::new(0) };
    }

    extern "C" fn account(bytes: usize, add: bool) {
        LIVE_BYTES.with(|live| {
            let current = live.get();
            live.set(if add {
                current + bytes
            } else {
                current - bytes
            });
        });
    }

    #[test]
    fn remap_capacity_charge_is_released_after_success_or_failed_growth() {
        for fail in [false, true] {
            let populate = || -> Result<(), TryReserveError> {
                let mut remap = IdRemap::new(account);
                assert_eq!(LIVE_BYTES.get(), 0);
                for id in 0..128 {
                    remap.reserve(1)?;
                    remap.ids.insert(id, id + 1);
                    assert_eq!(
                        LIVE_BYTES.get(),
                        remap.ids.capacity() * size_of::<(i64, i64)>()
                    );
                }
                if fail {
                    remap.reserve(usize::MAX)?;
                }
                Ok(())
            };
            assert_eq!(populate().is_err(), fail);
            assert_eq!(LIVE_BYTES.get(), 0);
        }
    }
}
