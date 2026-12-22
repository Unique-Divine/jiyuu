//! The config command uses the same settings storage as the daemon.

use std::ffi::{CStr, CString};
use std::io::{self, Write};

use crate::args::Config as Command;

use crate::settings::runtime::UiConfig;
use crate::settings::store::{ConfigStore, Key, UI_ENABLED, UI_PORT, strtol};

enum OpenError {
    MissingHome,
    Database,
}

trait Config {
    fn read(&mut self, key: &Key) -> Vec<u8>;

    // Returns whether the daemon needs a restart. The backend reports errors
    // on `err`.
    fn write(
        &mut self,
        key: &Key,
        value: Option<&CStr>,
        err: &mut dyn Write,
    ) -> Result<bool, ()>;
}

/// The settings that the C program still owns.
trait Native {
    fn ui(&self) -> UiConfig;
    fn save_ui(&self, config: UiConfig) -> bool;
    /// Validates a value for an index-policy key; `None` for other keys.
    fn check_index_policy(
        &self,
        key: &CStr,
        value: &CStr,
    ) -> Option<Result<(), Vec<u8>>>;
}

/// The config store, with the UI keys routed to the UI settings.
struct Settings<N> {
    store: ConfigStore,
    native: N,
}

fn is_ui(key: &Key) -> bool {
    key.name == UI_ENABLED || key.name == UI_PORT
}

fn report(err: &mut dyn Write, parts: &[&[u8]]) {
    for part in parts {
        // The command exits with the operation status even if stderr fails.
        let _ = err.write_all(part);
    }
}

impl<N: Native> Settings<N> {
    fn write_ui(
        &self,
        key: &Key,
        value: &CStr,
        err: &mut dyn Write,
    ) -> Result<(), ()> {
        let mut ui = self.native.ui();
        let name = key.name.to_bytes();
        if key.name == UI_ENABLED {
            ui.enabled = match value.to_bytes() {
                b"true" => true,
                b"false" => false,
                _ => {
                    report(
                        err,
                        &[b"error: ", name, b" must be true or false\n"],
                    );
                    return Err(());
                }
            };
        } else {
            let port = strtol(value.to_bytes())
                .filter(|port| (1..=65535).contains(port));
            let Some(port) = port else {
                report(
                    err,
                    &[
                        b"error: ",
                        name,
                        b" must be a port between 1 and 65535\n",
                    ],
                );
                return Err(());
            };
            ui.port = port as std::ffi::c_int;
        }
        if !self.native.save_ui(ui) {
            report(
                err,
                &[b"error: could not write the UI configuration file\n"],
            );
            return Err(());
        }
        Ok(())
    }
}

impl<N: Native> Config for Settings<N> {
    fn read(&mut self, key: &Key) -> Vec<u8> {
        if is_ui(key) {
            let ui = self.native.ui();
            return if key.name == UI_ENABLED {
                ui.enabled.to_string()
            } else {
                ui.port.to_string()
            }
            .into_bytes();
        }
        self.store
            .get(key.name.to_bytes())
            .unwrap_or_else(|| key.default.to_bytes().to_vec())
    }

    fn write(
        &mut self,
        key: &Key,
        value: Option<&CStr>,
        err: &mut dyn Write,
    ) -> Result<bool, ()> {
        let name = key.name.to_bytes();
        if is_ui(key) {
            return self
                .write_ui(key, value.unwrap_or(key.default), err)
                .map(|()| true);
        }
        let Some(value) = value else {
            // Preserve the standalone command's reset behavior.
            let _ = self.store.delete(name);
            return Ok(false);
        };
        if let Some(Err(message)) =
            self.native.check_index_policy(key.name, value)
        {
            report(err, &[b"error: ", &message, b"\n"]);
            return Err(());
        }
        if self.store.set(name, value.to_bytes()).is_err() {
            report(err, &[b"error: failed to set ", name, b"\n"]);
            return Err(());
        }
        Ok(false)
    }
}

fn field(out: &mut impl Write, bytes: &[u8], width: usize) -> io::Result<()> {
    const SPACES: &[u8; 25] = b"                         ";
    out.write_all(bytes)?;
    out.write_all(&SPACES[..width.saturating_sub(bytes.len())])
}

/// The key table that `mori config --help` ends with.
fn key_table(keys: &[Key]) -> String {
    let mut table = String::from("Config keys:\n");
    for key in keys {
        table += &format!(
            "  {:<25}  default={:<10}  {}\n",
            key.name.to_string_lossy(),
            key.default.to_string_lossy(),
            key.help.to_string_lossy(),
        );
    }
    table.truncate(table.trim_end().len());
    table
}

#[cfg(feature = "native-engine-abi")]
pub(crate) fn key_help() -> String {
    key_table(&crate::settings::store::KEYS)
}

fn run<B: Config>(
    command: &Command,
    keys: &[Key],
    open: impl FnOnce() -> Result<B, OpenError>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    // Keep the standalone command's error ordering and database side effects.
    let mut cfg = match open() {
        Ok(cfg) => cfg,
        Err(error) => {
            err.write_all(match error {
                OpenError::MissingHome => {
                    b"error: HOME not set (use USERPROFILE on Windows)\n"
                }
                OpenError::Database => b"error: cannot open config database\n",
            })?;
            return Ok(1);
        }
    };

    let (name, value) = match command {
        Command::List => {
            out.write_all(b"Configuration:\n")?;
            for key in keys {
                out.write_all(b"  ")?;
                field(out, key.name.to_bytes(), 25)?;
                out.write_all(b" = ")?;
                field(out, &cfg.read(key), 10)?;
                out.write_all(b"\n")?;
            }
            return Ok(0);
        }
        Command::Get { key } | Command::Reset { key } => (key, None),
        Command::Set { key, value } => (key, Some(value)),
    };
    let name = name.as_encoded_bytes();
    let Some(key) = keys.iter().find(|key| key.name.to_bytes() == name) else {
        err.write_all(b"error: unknown config key: ")?;
        err.write_all(name)?;
        err.write_all(b"\nKnown keys:")?;
        for key in keys {
            err.write_all(b" ")?;
            err.write_all(key.name.to_bytes())?;
        }
        err.write_all(b"\n")?;
        return Ok(1);
    };

    match (command, value) {
        (Command::Get { .. }, _) => {
            out.write_all(&cfg.read(key))?;
            out.write_all(b"\n")?;
        }
        (_, Some(value)) => {
            // An argument cannot hold a NUL byte.
            let Ok(value) = CString::new(value.as_encoded_bytes()) else {
                return Ok(1);
            };
            let Ok(restart) = cfg.write(key, Some(&value), err) else {
                return Ok(1);
            };
            out.write_all(name)?;
            out.write_all(b" = ")?;
            out.write_all(value.to_bytes())?;
            out.write_all(b"\n")?;
            if restart {
                out.write_all(
                    b"  (restart the daemon for this to take effect)\n",
                )?;
            }
        }
        _ => {
            if cfg.write(key, None, err).is_err() {
                return Ok(1);
            }
            out.write_all(name)?;
            out.write_all(b" reset to default\n")?;
        }
    }
    Ok(0)
}

#[cfg(feature = "native-engine-abi")]
pub(crate) use native::{c_stdio_flush, c_stdio_write, command};

#[cfg(feature = "native-engine-abi")]
mod native {
    use std::ffi::{c_char, c_int};
    use std::slice;

    use libc::FILE;

    use super::*;
    use crate::settings::ffi;
    use crate::settings::store::KEYS;

    unsafe extern "C" {
        fn cbm_get_home_dir() -> *const c_char;
    }

    // The C entry point and native test runner must use the same CRT streams.
    // In particular, Windows _dup2 changes the CRT fd without changing the
    // Win32 standard handle that Rust's std::io would write to.
    #[cfg(all(unix, not(target_vendor = "apple")))]
    unsafe extern "C" {
        static mut stdout: *mut FILE;
        static mut stderr: *mut FILE;
    }

    #[cfg(target_vendor = "apple")]
    unsafe extern "C" {
        #[link_name = "__stdoutp"]
        static mut stdout: *mut FILE;
        #[link_name = "__stderrp"]
        static mut stderr: *mut FILE;
    }

    #[cfg(windows)]
    unsafe extern "C" {
        fn __acrt_iob_func(index: std::ffi::c_uint) -> *mut FILE;
    }

    struct NativeStream {
        error_stream: bool,
    }

    impl NativeStream {
        fn file(&self) -> *mut FILE {
            // SAFETY: the C runtime owns its standard streams for the life
            // of the process; this copies the pointer.
            #[cfg(unix)]
            unsafe {
                if self.error_stream { stderr } else { stdout }
            }
            // SAFETY: indexes 1 and 2 are the C runtime's stdout and stderr.
            #[cfg(windows)]
            unsafe {
                __acrt_iob_func(if self.error_stream { 2 } else { 1 })
            }
        }
    }

    impl Write for NativeStream {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            // Config exits with the operation status even if writing to the
            // stream fails.
            // SAFETY: `bytes` is readable for its length and the stream is
            // the C runtime's.
            unsafe {
                libc::fwrite(bytes.as_ptr().cast(), 1, bytes.len(), self.file());
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            // SAFETY: flushes the C runtime's own stream.
            unsafe { libc::fflush(self.file()) };
            Ok(())
        }
    }

    /// Writes to the C runtime's stdout or stderr, so the bytes keep their
    /// order with what C prints.
    pub(crate) fn c_stdio_write(error_stream: bool, bytes: &[u8]) {
        let _ = NativeStream { error_stream }.write(bytes);
    }

    /// Flushes the C runtime's stdout or stderr.
    pub(crate) fn c_stdio_flush(error_stream: bool) {
        let _ = NativeStream { error_stream }.flush();
    }

    struct CProgram;

    impl Native for CProgram {
        fn ui(&self) -> UiConfig {
            ffi::ui_config()
        }

        fn save_ui(&self, config: UiConfig) -> bool {
            ffi::save_ui_config(config)
        }

        fn check_index_policy(
            &self,
            key: &CStr,
            value: &CStr,
        ) -> Option<Result<(), Vec<u8>>> {
            ffi::check_index_policy(key, value)
        }
    }

    fn open() -> Result<Settings<CProgram>, OpenError> {
        // SAFETY: The C entry point has completed process setup.
        if unsafe { cbm_get_home_dir() }.is_null() {
            return Err(OpenError::MissingHome);
        }
        let store = ffi::open_default_store().ok_or(OpenError::Database)?;
        Ok(Settings {
            store,
            native: CProgram,
        })
    }

    pub(crate) fn command(command: &Command) -> c_int {
        let mut output = NativeStream {
            error_stream: false,
        };
        let mut error = NativeStream { error_stream: true };
        let status =
            run(command, &KEYS, open, &mut output, &mut error).unwrap_or(1);
        let _ = output.flush();
        let _ = error.flush();
        status
    }

    /// `mori config <args>` for the C tests.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn cbm_cmd_config(
        argc: c_int,
        argv: *const *const c_char,
    ) -> c_int {
        // SAFETY: the caller passes `argc` live NUL-terminated strings.
        let args = unsafe {
            let argv = if argc > 0 && !argv.is_null() {
                slice::from_raw_parts(argv, argc as usize)
            } else {
                &[]
            };
            argv.iter().map(|&arg| CStr::from_ptr(arg).to_bytes())
        };
        let args = crate::startup::os_args(
            [b"mori".as_slice(), b"config"].into_iter().chain(args),
        );
        match crate::args::parse(crate::args::command("", None, None), args) {
            Ok(crate::args::Invocation {
                command: crate::args::Parsed::Config(config),
                ..
            }) => command(&config),
            Ok(_) => 2,
            Err(error) => {
                let _ = error.print();
                error.exit_code()
            }
        }
    }
}

#[cfg(test)]
mod tests;
