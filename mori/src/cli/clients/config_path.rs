use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub enum EditTarget {
    Direct(PathBuf),
    Followed {
        path: PathBuf,
        base: PathBuf,
        parent: File,
        file: File,
    },
}

pub fn config_edit_path_follow_add_root(root: &Path) -> io::Result<()> {
    todo!()
}

pub fn config_edit_path_follow_clear() {
    todo!()
}

pub fn config_edit_target_open(path: &Path) -> io::Result<EditTarget> {
    todo!()
}

impl EditTarget {
    pub fn create_temp(&self, name: &OsStr, mode: u32) -> io::Result<File> {
        todo!()
    }

    pub fn commit(&self, name: &OsStr) -> io::Result<()> {
        todo!()
    }

    pub fn unlink(&self, name: &OsStr) -> io::Result<()> {
        todo!()
    }
}

pub fn config_edit_path_refusal(path: &Path) -> Option<String> {
    todo!()
}
