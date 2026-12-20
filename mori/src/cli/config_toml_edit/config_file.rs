//! File operations are shared with the managed text editor. The TOML test
//! hook is independent and runs at the same publication phases.

use std::io;
use std::path::Path;

use crate::config_text_edit::file::{Snapshot, Target};

pub(super) struct ConfigFile<'a> {
    target: Target<'a>,
    snapshot: Snapshot,
}

impl<'a> ConfigFile<'a> {
    pub fn read(path: &'a Path) -> io::Result<Self> {
        let target = Target::open_validated(path)?;
        let snapshot = target.read()?;
        Ok(Self { target, snapshot })
    }

    pub fn bytes(&self) -> &[u8] {
        self.snapshot.content().unwrap_or_default()
    }

    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        #[cfg(test)]
        let run = |phase, path: &Path| rust_hook::run(&phase, path);
        #[cfg(not(test))]
        let run = |_, _: &Path| {};
        self.target.write_toml(&self.snapshot, data, run)
    }
}

/// One-shot race hook for the tests.
#[cfg(test)]
pub(super) mod rust_hook {
    use std::cell::RefCell;
    use std::path::Path;

    pub(in crate::config_toml_edit) use crate::config_text_edit::file::WritePhase;

    type Hook = (WritePhase, Box<dyn FnOnce(&Path)>);

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(in crate::config_toml_edit) fn hook(
        phase: WritePhase,
        action: impl FnOnce(&Path) + 'static,
    ) {
        HOOK.with(|slot| {
            assert!(slot.replace(Some((phase, Box::new(action)))).is_none())
        });
    }

    pub(super) fn run(phase: &WritePhase, path: &Path) {
        let action = HOOK.with(|slot| {
            let mut slot = slot.borrow_mut();
            let due = slot.as_ref().is_some_and(|(at, _)| {
                std::mem::discriminant(at) == std::mem::discriminant(phase)
            });
            if due {
                slot.take().map(|(_, action)| action)
            } else {
                None
            }
        });
        if let Some(action) = action {
            action(path);
        }
    }
}
