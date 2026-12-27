use std::{ffi::CString, fs, os::unix::ffi::OsStrExt, path::PathBuf};

pub(crate) struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        // The per-user macOS temporary path can exceed sockaddr_un::sun_path
        // once the daemon appends its runtime directory and socket name.
        #[cfg(target_os = "macos")]
        let parent = PathBuf::from("/private/tmp");
        #[cfg(not(target_os = "macos"))]
        let parent = std::env::temp_dir();
        Self::under(&parent)
    }

    pub(crate) fn under(parent: &std::path::Path) -> Self {
        let path = parent.join("mori-daemon.XXXXXX");
        let mut bytes = CString::new(path.as_os_str().as_bytes())
            .unwrap()
            .into_bytes_with_nul();
        // SAFETY: the writable template ends with six Xs and a NUL.
        let dir = unsafe { libc::mkdtemp(bytes.as_mut_ptr().cast()) };
        assert!(!dir.is_null(), "{}", std::io::Error::last_os_error());
        bytes.pop();
        Self(std::ffi::OsStr::from_bytes(&bytes).into())
    }

    pub fn path(&self, file: &str) -> CString {
        CString::new(self.0.join(file).as_os_str().as_bytes()).unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
