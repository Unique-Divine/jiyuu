//! Path containment, project selector resolution and catalog iteration.
pub(crate) mod catalog;
pub(crate) mod paths;
use std::collections::HashMap;
use std::ffi::{CStr, CString};

#[cfg(not(windows))]
fn contains(root: &CStr, candidate: &CStr) -> bool {
    let root = root.to_bytes();
    candidate.to_bytes().strip_prefix(root).is_some_and(|tail| {
        root.ends_with(b"/") || tail.is_empty() || tail.starts_with(b"/")
    })
}

#[cfg(windows)]
use paths::contains;

pub(crate) struct Containment {
    root: Option<CString>,
    verdicts: HashMap<CString, bool>,
}

impl Containment {
    pub(crate) fn new(root: &CStr) -> Self {
        Self {
            root: paths::canonical(root, false),
            verdicts: HashMap::new(),
        }
    }

    pub(crate) fn contains(&mut self, path: &CStr) -> bool {
        let Some(root) = &self.root else {
            return false;
        };
        if let Some(&inside) = self.verdicts.get(path) {
            return inside;
        }
        let inside =
            paths::canonical(path, false).is_some_and(|p| contains(root, &p));
        self.verdicts.insert(path.to_owned(), inside);
        inside
    }
}

#[derive(Default)]
struct Owner {
    depth: usize,
    name: Option<CString>,
}

impl Owner {
    fn consider(&mut self, path: &CStr, root: &CStr, name: &CStr) {
        if !contains(root, path) {
            return;
        }
        let depth = root.count_bytes();
        if depth > self.depth {
            self.depth = depth;
            self.name = Some(name.to_owned());
        } else if depth == self.depth {
            self.name = None;
        }
    }
}

#[test]
fn deepest_unambiguous_root() {
    let mut owner = Owner::default();
    for (root, name) in [
        (c"/repo", c"one"),
        (c"/repo", c"two"),
        (c"/repo/lib", c"nested"),
        (c"/repo/lib/a", c"partial"),
    ] {
        owner.consider(c"/repo/lib/abc", root, name);
    }
    assert_eq!(owner.name.as_deref(), Some(c"nested"));
    owner.consider(c"/repo/lib/abc", c"/repo/lib", c"duplicate");
    assert!(owner.name.is_none());
}
