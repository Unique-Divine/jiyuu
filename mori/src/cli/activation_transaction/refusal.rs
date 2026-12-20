//! Why the last stage on this thread was refused, for the diagnostic the
//! install commands print.

use std::cell::RefCell;
use std::ffi::CStr;

const NOTE_MAX: usize = 511;

thread_local! {
    static NOTE: RefCell<String> = const { RefCell::new(String::new()) };
    #[cfg(all(test, target_os = "linux"))]
    static HOME: RefCell<Option<(std::ffi::CString, libc::uid_t)>> = const {
        RefCell::new(None)
    };
}

pub(super) fn clear() {
    NOTE.with(|note| note.borrow_mut().clear());
}

/// Record the first refusal since the last clear.
pub(super) fn note(predicate: &str, detail: &str, object: Option<&CStr>) {
    NOTE.with(|note| {
        let mut note = note.borrow_mut();
        if !note.is_empty() {
            return;
        }
        *note = format!("{predicate} ({detail})");
        if let Some(path) = object {
            note.push_str(" at ");
            note.push_str(&path.to_string_lossy());
        }
        let mut end = note.len().min(NOTE_MAX);
        while !note.is_char_boundary(end) {
            end -= 1;
        }
        note.truncate(end);
    });
}

pub(crate) fn refusal_note() -> String {
    NOTE.with(|note| note.borrow().clone())
}

/// The directory that holds home directories and the user who owns it.
#[cfg(target_os = "linux")]
pub(super) fn home_root() -> (std::ffi::CString, libc::uid_t) {
    #[cfg(test)]
    if let Some(home) = HOME.with(|home| home.borrow().clone()) {
        return home;
    }
    (c"/home".to_owned(), 0)
}

/// Stand a fixture tree in for /home on this thread. Its tests need the C.
#[cfg(all(test, target_os = "linux", feature = "c-backend"))]
pub(super) fn set_home_root_for_test(
    home: Option<(std::ffi::CString, libc::uid_t)>,
) {
    HOME.with(|slot| *slot.borrow_mut() = home);
}
