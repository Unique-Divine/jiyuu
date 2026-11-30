//! Process-spawning call spellings and program extraction.

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ptr, slice};

use crate::ffi_output;
use crate::lang_specs::lang;
use crate::native_hash_table::{
    HashTable, cbm_ht_create, cbm_ht_free, cbm_ht_get, cbm_ht_set,
};

const EXPANSION_SIZE: usize = 512;
const LITERAL_SIZE: usize = 256;
const PROGRAM_MAX: usize = 64;
const DYNAMIC: &[u8] = b"<dynamic>";
const ANY_LITERAL: i8 = -2;
const SEPARATORS: &[u8] = b".:/\\";
const QUOTES: &[u8] = b"\"'\x60";

#[repr(u8)]
#[derive(Clone, Copy)]
enum Rule {
    Qualified,
    Bare,
    BareImported,
    StringReceiver,
}

/// Matches cbm_spawn_api_t in spawn_patterns.h.
#[repr(C)]
pub(crate) struct SpawnApi {
    api: *const c_char,
    module: *const c_char,
    rule: Rule,
    arg: i8,
    alt: i8,
}

// SAFETY: the two pointers refer to immutable static C strings.
unsafe impl Sync for SpawnApi {}

impl SpawnApi {
    const fn qualified(api: &'static CStr, arg: i8, alt: i8) -> Self {
        Self {
            api: api.as_ptr(),
            module: ptr::null(),
            rule: Rule::Qualified,
            arg,
            alt,
        }
    }

    const fn bare(api: &'static CStr, arg: i8, alt: i8) -> Self {
        Self {
            rule: Rule::Bare,
            ..Self::qualified(api, arg, alt)
        }
    }

    const fn imported(
        api: &'static CStr,
        module: &'static CStr,
        arg: i8,
        alt: i8,
    ) -> Self {
        Self {
            module: module.as_ptr(),
            rule: Rule::BareImported,
            ..Self::qualified(api, arg, alt)
        }
    }

    const fn receiver(api: &'static CStr, arg: i8, alt: i8) -> Self {
        Self {
            rule: Rule::StringReceiver,
            ..Self::qualified(api, arg, alt)
        }
    }

    fn spelling(&self) -> &'static CStr {
        // SAFETY: the API rows are constructed from static C strings.
        unsafe { CStr::from_ptr(self.api) }
    }
}

/* libc / POSIX / Win32. posix_spawn and _spawn* take the path second;
 * CreateProcess names the program first or only in its command line. */
static C_FAMILY: &[SpawnApi] = &[
    SpawnApi::bare(c"system", 0, -1),
    SpawnApi::bare(c"std::system", 0, -1),
    SpawnApi::bare(c"_wsystem", 0, -1),
    SpawnApi::bare(c"popen", 0, -1),
    SpawnApi::bare(c"_popen", 0, -1),
    SpawnApi::bare(c"_wpopen", 0, -1),
    SpawnApi::bare(c"execl", 0, -1),
    SpawnApi::bare(c"execle", 0, -1),
    SpawnApi::bare(c"execlp", 0, -1),
    SpawnApi::bare(c"execv", 0, -1),
    SpawnApi::bare(c"execve", 0, -1),
    SpawnApi::bare(c"execvp", 0, -1),
    SpawnApi::bare(c"execvpe", 0, -1),
    SpawnApi::bare(c"fexecve", 0, -1),
    SpawnApi::bare(c"posix_spawn", 1, -1),
    SpawnApi::bare(c"posix_spawnp", 1, -1),
    SpawnApi::bare(c"_execl", 0, -1),
    SpawnApi::bare(c"_execv", 0, -1),
    SpawnApi::bare(c"_execlp", 0, -1),
    SpawnApi::bare(c"_execvp", 0, -1),
    SpawnApi::bare(c"_spawnl", 1, -1),
    SpawnApi::bare(c"_spawnle", 1, -1),
    SpawnApi::bare(c"_spawnlp", 1, -1),
    SpawnApi::bare(c"_spawnv", 1, -1),
    SpawnApi::bare(c"_spawnve", 1, -1),
    SpawnApi::bare(c"_spawnvp", 1, -1),
    SpawnApi::bare(c"_wspawnv", 1, -1),
    SpawnApi::bare(c"_wspawnvp", 1, -1),
    SpawnApi::bare(c"CreateProcess", 0, 1),
    SpawnApi::bare(c"CreateProcessA", 0, 1),
    SpawnApi::bare(c"CreateProcessW", 0, 1),
    SpawnApi::bare(c"ShellExecute", 2, -1),
    SpawnApi::bare(c"ShellExecuteA", 2, -1),
    SpawnApi::bare(c"ShellExecuteW", 2, -1),
    SpawnApi::bare(c"ShellExecuteExA", 0, -1),
    SpawnApi::bare(c"ShellExecuteExW", 0, -1),
    SpawnApi::bare(c"WinExec", 0, -1),
];

static PYTHON: &[SpawnApi] = &[
    SpawnApi::qualified(c"subprocess.run", 0, -1),
    SpawnApi::qualified(c"subprocess.call", 0, -1),
    SpawnApi::qualified(c"subprocess.check_call", 0, -1),
    SpawnApi::qualified(c"subprocess.check_output", 0, -1),
    SpawnApi::qualified(c"subprocess.Popen", 0, -1),
    SpawnApi::qualified(c"subprocess.getoutput", 0, -1),
    SpawnApi::qualified(c"subprocess.getstatusoutput", 0, -1),
    SpawnApi::qualified(c"os.system", 0, -1),
    SpawnApi::qualified(c"os.popen", 0, -1),
    SpawnApi::qualified(c"os.startfile", 0, -1),
    SpawnApi::qualified(c"os.execl", 0, -1),
    SpawnApi::qualified(c"os.execle", 0, -1),
    SpawnApi::qualified(c"os.execlp", 0, -1),
    SpawnApi::qualified(c"os.execlpe", 0, -1),
    SpawnApi::qualified(c"os.execv", 0, -1),
    SpawnApi::qualified(c"os.execve", 0, -1),
    SpawnApi::qualified(c"os.execvp", 0, -1),
    SpawnApi::qualified(c"os.execvpe", 0, -1),
    SpawnApi::qualified(c"os.posix_spawn", 0, -1),
    SpawnApi::qualified(c"os.posix_spawnp", 0, -1),
    SpawnApi::qualified(c"os.spawnl", 1, -1),
    SpawnApi::qualified(c"os.spawnle", 1, -1),
    SpawnApi::qualified(c"os.spawnlp", 1, -1),
    SpawnApi::qualified(c"os.spawnlpe", 1, -1),
    SpawnApi::qualified(c"os.spawnv", 1, -1),
    SpawnApi::qualified(c"os.spawnve", 1, -1),
    SpawnApi::qualified(c"os.spawnvp", 1, -1),
    SpawnApi::qualified(c"os.spawnvpe", 1, -1),
    SpawnApi::qualified(c"asyncio.create_subprocess_exec", 0, -1),
    SpawnApi::qualified(c"asyncio.create_subprocess_shell", 0, -1),
    SpawnApi::qualified(c"pexpect.spawn", 0, -1),
    SpawnApi::qualified(c"pexpect.run", 0, -1),
];

/* Node's child_process (also behind `node:`), the destructured-require form,
 * execa / cross-spawn, and the Bun and Deno globals. */
static JS_FAMILY: &[SpawnApi] = &[
    SpawnApi::qualified(c"child_process.spawn", 0, -1),
    SpawnApi::qualified(c"child_process.spawnSync", 0, -1),
    SpawnApi::qualified(c"child_process.exec", 0, -1),
    SpawnApi::qualified(c"child_process.execSync", 0, -1),
    SpawnApi::qualified(c"child_process.execFile", 0, -1),
    SpawnApi::qualified(c"child_process.execFileSync", 0, -1),
    SpawnApi::qualified(c"child_process.fork", 0, -1),
    SpawnApi::imported(c"spawn", c"child_process", 0, -1),
    SpawnApi::imported(c"spawnSync", c"child_process", 0, -1),
    SpawnApi::imported(c"exec", c"child_process", 0, -1),
    SpawnApi::imported(c"execSync", c"child_process", 0, -1),
    SpawnApi::imported(c"execFile", c"child_process", 0, -1),
    SpawnApi::imported(c"execFileSync", c"child_process", 0, -1),
    SpawnApi::imported(c"fork", c"child_process", 0, -1),
    SpawnApi::qualified(c"execa.execa", 0, -1),
    SpawnApi::qualified(c"execa.execaSync", 0, -1),
    SpawnApi::qualified(c"execa.execaCommand", 0, -1),
    SpawnApi::qualified(c"execa.execaCommandSync", 0, -1),
    SpawnApi::qualified(c"cross-spawn.spawn", 0, -1),
    SpawnApi::qualified(c"cross-spawn.sync", 0, -1),
    SpawnApi::qualified(c"Bun.spawn", 0, -1),
    SpawnApi::qualified(c"Bun.spawnSync", 0, -1),
    SpawnApi::qualified(c"Deno.Command", 0, -1),
    SpawnApi::qualified(c"Deno.run", 0, -1),
];

static GO: &[SpawnApi] = &[
    SpawnApi::qualified(c"os/exec.Command", 0, -1),
    SpawnApi::qualified(c"os/exec.CommandContext", 1, -1),
    SpawnApi::qualified(c"golang.org/x/sys/execabs.Command", 0, -1),
    SpawnApi::qualified(c"golang.org/x/sys/execabs.CommandContext", 1, -1),
    SpawnApi::qualified(c"os.StartProcess", 0, -1),
    SpawnApi::qualified(c"syscall.Exec", 0, -1),
    SpawnApi::qualified(c"syscall.ForkExec", 0, -1),
    SpawnApi::qualified(c"syscall.StartProcess", 0, -1),
];

static RUST: &[SpawnApi] = &[
    SpawnApi::qualified(c"std::process::Command::new", 0, -1),
    SpawnApi::qualified(c"tokio::process::Command::new", 0, -1),
    SpawnApi::qualified(c"async_process::Command::new", 0, -1),
    SpawnApi::qualified(c"async_std::process::Command::new", 0, -1),
    SpawnApi::qualified(c"smol::process::Command::new", 0, -1),
    SpawnApi::qualified(c"duct::cmd", 0, -1),
];

/* java.lang is implicit, so the class name alone is the spelling. */
static JVM: &[SpawnApi] = &[
    SpawnApi::bare(c"ProcessBuilder", 0, -1),
    SpawnApi::qualified(c"java.lang.ProcessBuilder", 0, -1),
    SpawnApi::bare(c"Runtime.getRuntime().exec", 0, -1),
    SpawnApi::receiver(c".execute", 0, -1),
];

static DOTNET: &[SpawnApi] = &[
    SpawnApi::bare(c"Process.Start", 0, -1),
    SpawnApi::qualified(c"System.Diagnostics.Process.Start", 0, -1),
    SpawnApi::bare(c"ProcessStartInfo", 0, -1),
    SpawnApi::qualified(c"System.Diagnostics.ProcessStartInfo", 0, -1),
    SpawnApi::bare(c"Cli.Wrap", 0, -1),
];

static RUBY: &[SpawnApi] = &[
    SpawnApi::bare(c"system", 0, -1),
    SpawnApi::bare(c"exec", 0, -1),
    SpawnApi::bare(c"spawn", 0, -1),
    SpawnApi::bare(c"Kernel.system", 0, -1),
    SpawnApi::bare(c"Kernel.exec", 0, -1),
    SpawnApi::bare(c"Kernel.spawn", 0, -1),
    SpawnApi::bare(c"Process.spawn", 0, -1),
    SpawnApi::bare(c"Process.exec", 0, -1),
    SpawnApi::bare(c"IO.popen", 0, -1),
    SpawnApi::bare(c"PTY.spawn", 0, -1),
    SpawnApi::bare(c"Open3.popen2", 0, -1),
    SpawnApi::bare(c"Open3.popen2e", 0, -1),
    SpawnApi::bare(c"Open3.popen3", 0, -1),
    SpawnApi::bare(c"Open3.capture2", 0, -1),
    SpawnApi::bare(c"Open3.capture2e", 0, -1),
    SpawnApi::bare(c"Open3.capture3", 0, -1),
    SpawnApi::bare(c"Open3.pipeline", 0, -1),
];

static PHP: &[SpawnApi] = &[
    SpawnApi::bare(c"exec", 0, -1),
    SpawnApi::bare(c"shell_exec", 0, -1),
    SpawnApi::bare(c"system", 0, -1),
    SpawnApi::bare(c"passthru", 0, -1),
    SpawnApi::bare(c"proc_open", 0, -1),
    SpawnApi::bare(c"popen", 0, -1),
    SpawnApi::bare(c"pcntl_exec", 0, -1),
    SpawnApi::qualified(c"Symfony\\Component\\Process\\Process", 0, -1),
    SpawnApi::qualified(
        c"Symfony\\Component\\Process\\Process::fromShellCommandline",
        0,
        -1,
    ),
];

static PERL: &[SpawnApi] = &[
    SpawnApi::bare(c"system", 0, -1),
    SpawnApi::bare(c"exec", 0, -1),
];

static LUA: &[SpawnApi] = &[
    SpawnApi::bare(c"os.execute", 0, -1),
    SpawnApi::bare(c"io.popen", 0, -1),
];

static R_LANG: &[SpawnApi] = &[
    SpawnApi::bare(c"system", 0, -1),
    SpawnApi::bare(c"system2", 0, -1),
    SpawnApi::bare(c"shell", 0, -1),
    SpawnApi::qualified(c"processx::run", 0, -1),
    SpawnApi::qualified(c"sys::exec_wait", 0, -1),
    SpawnApi::qualified(c"sys::exec_internal", 0, -1),
];

static ELIXIR: &[SpawnApi] = &[
    SpawnApi::bare(c"System.cmd", 0, -1),
    SpawnApi::bare(c"System.shell", 0, -1),
    SpawnApi::bare(c"Port.open", 0, ANY_LITERAL),
];

static ERLANG: &[SpawnApi] = &[
    SpawnApi::qualified(c"os:cmd", 0, -1),
    SpawnApi::bare(c"open_port", 0, -1),
    SpawnApi::qualified(c"erlang:open_port", 0, -1),
];

static HASKELL: &[SpawnApi] = &[
    SpawnApi::imported(c"callProcess", c"System.Process", 0, -1),
    SpawnApi::imported(c"callCommand", c"System.Process", 0, -1),
    SpawnApi::imported(c"readProcess", c"System.Process", 0, -1),
    SpawnApi::imported(c"readProcessWithExitCode", c"System.Process", 0, -1),
    SpawnApi::imported(c"readCreateProcess", c"System.Process", 0, -1),
    SpawnApi::imported(
        c"readCreateProcessWithExitCode",
        c"System.Process",
        0,
        -1,
    ),
    SpawnApi::imported(c"createProcess", c"System.Process", 0, -1),
    SpawnApi::imported(c"spawnProcess", c"System.Process", 0, -1),
    SpawnApi::imported(c"spawnCommand", c"System.Process", 0, -1),
    SpawnApi::imported(c"system", c"System.Process", 0, -1),
    SpawnApi::imported(c"rawSystem", c"System.Process", 0, -1),
    SpawnApi::imported(c"runProcess", c"System.Process", 0, -1),
    SpawnApi::imported(c"runCommand", c"System.Process", 0, -1),
    SpawnApi::imported(c"runInteractiveProcess", c"System.Process", 0, -1),
    SpawnApi::imported(c"runInteractiveCommand", c"System.Process", 0, -1),
    SpawnApi::imported(c"runProcess", c"System.Process.Typed", 0, -1),
    SpawnApi::imported(c"readProcess", c"System.Process.Typed", 0, -1),
    SpawnApi::imported(c"startProcess", c"System.Process.Typed", 0, -1),
    SpawnApi::imported(c"system", c"System.Cmd", 0, -1),
    SpawnApi::imported(c"rawSystem", c"System.Cmd", 0, -1),
];

static DLANG: &[SpawnApi] = &[
    SpawnApi::imported(c"execute", c"std.process", 0, -1),
    SpawnApi::imported(c"executeShell", c"std.process", 0, -1),
    SpawnApi::imported(c"spawnProcess", c"std.process", 0, -1),
    SpawnApi::imported(c"spawnShell", c"std.process", 0, -1),
    SpawnApi::imported(c"pipeProcess", c"std.process", 0, -1),
    SpawnApi::imported(c"pipeShell", c"std.process", 0, -1),
];

/* Foundation's Process: the program is a property set after construction,
 * so a bare construction is a spawn site with a dynamic program. */
static SWIFT: &[SpawnApi] = &[
    SpawnApi::bare(c"Process.launchedProcess", 0, -1),
    SpawnApi::bare(c"Process.run", 0, -1),
    SpawnApi::imported(c"Process", c"Foundation", 0, -1),
];

static CRYSTAL: &[SpawnApi] = &[
    SpawnApi::bare(c"Process.run", 0, -1),
    SpawnApi::bare(c"Process.new", 0, -1),
    SpawnApi::bare(c"Process.exec", 0, -1),
    SpawnApi::bare(c"system", 0, -1),
];

static ZIG: &[SpawnApi] = &[
    SpawnApi::qualified(c"std.process.Child.init", 0, -1),
    SpawnApi::qualified(c"std.process.Child.run", 0, ANY_LITERAL),
    SpawnApi::qualified(c"std.ChildProcess.init", 0, -1),
    SpawnApi::qualified(c"std.ChildProcess.run", 0, ANY_LITERAL),
    SpawnApi::qualified(c"std.ChildProcess.exec", 0, ANY_LITERAL),
    SpawnApi::qualified(c"std.process.execv", 1, -1),
];

static OCAML: &[SpawnApi] = &[
    SpawnApi::bare(c"Sys.command", 0, -1),
    SpawnApi::bare(c"Unix.system", 0, -1),
    SpawnApi::bare(c"Unix.create_process", 0, -1),
    SpawnApi::bare(c"Unix.create_process_env", 0, -1),
    SpawnApi::bare(c"Unix.open_process", 0, -1),
    SpawnApi::bare(c"Unix.open_process_in", 0, -1),
    SpawnApi::bare(c"Unix.open_process_out", 0, -1),
    SpawnApi::bare(c"Unix.open_process_full", 0, -1),
    SpawnApi::bare(c"Unix.open_process_args", 0, -1),
    SpawnApi::bare(c"Unix.execv", 0, -1),
    SpawnApi::bare(c"Unix.execvp", 0, -1),
];

static CLOJURE: &[SpawnApi] = &[
    SpawnApi::qualified(c"clojure.java.shell/sh", 0, -1),
    SpawnApi::imported(c"sh", c"clojure.java.shell", 0, -1),
    SpawnApi::qualified(c"babashka.process/process", 0, -1),
    SpawnApi::qualified(c"babashka.process/shell", 0, -1),
];

static TCL: &[SpawnApi] = &[SpawnApi::bare(c"exec", 0, -1)];

static FORTRAN: &[SpawnApi] = &[
    SpawnApi::bare(c"execute_command_line", 0, -1),
    SpawnApi::bare(c"system", 0, -1),
];

static JULIA: &[SpawnApi] = &[SpawnApi::bare(c"run", 0, -1)];

static POWERSHELL: &[SpawnApi] = &[SpawnApi::bare(c"Start-Process", 0, -1)];

fn spawn_table(language: c_int) -> &'static [SpawnApi] {
    match language {
        lang::C | lang::CPP | lang::CUDA | lang::OBJC => C_FAMILY,
        lang::PYTHON => PYTHON,
        lang::JAVASCRIPT | lang::TYPESCRIPT | lang::TSX | lang::ARKTS => {
            JS_FAMILY
        }
        lang::GO => GO,
        lang::RUST => RUST,
        lang::JAVA | lang::KOTLIN | lang::SCALA | lang::GROOVY => JVM,
        lang::CSHARP | lang::FSHARP => DOTNET,
        lang::RUBY => RUBY,
        lang::PHP => PHP,
        lang::PERL => PERL,
        lang::LUA | lang::LUAU | lang::TEAL => LUA,
        lang::R => R_LANG,
        lang::ELIXIR => ELIXIR,
        lang::ERLANG => ERLANG,
        lang::HASKELL => HASKELL,
        lang::DLANG => DLANG,
        lang::SWIFT => SWIFT,
        lang::CRYSTAL => CRYSTAL,
        lang::ZIG => ZIG,
        lang::OCAML => OCAML,
        lang::CLOJURE => CLOJURE,
        lang::TCL => TCL,
        lang::FORTRAN => FORTRAN,
        lang::JULIA => JULIA,
        lang::POWERSHELL => POWERSHELL,
        _ => &[],
    }
}

/// Matches CBMImport in cbm.h, including the unused fields that set its stride.
#[repr(C)]
pub(crate) struct Import {
    local_name_synthesized: bool,
    local_name: *const c_char,
    module_path: *const c_char,
    member: *const c_char,
    is_default: bool,
    type_checking_only: bool,
    kind: c_int,
}

impl Import {
    fn path(&self) -> Option<&[u8]> {
        // SAFETY: C supplies an import with a live path, or NULL.
        unsafe { c_bytes(self.module_path) }
    }

    fn name(&self) -> Option<&[u8]> {
        // SAFETY: C supplies an import with a live local name, or NULL.
        unsafe { c_bytes(self.local_name) }
    }
}

/// The portion of CBMCall read by cbm_spawn_program. Only passed by pointer.
#[repr(C)]
pub(crate) struct Call {
    callee_name: *const c_char,
    enclosing_func_qn: *const c_char,
    first_string_arg: *const c_char,
    graphql_sig: *const c_char,
    second_arg_name: *const c_char,
    args: *const CallArg,
    arg_count: c_int,
}

#[repr(C)]
struct CallArg {
    expr: *const c_char,
    value: *const c_char,
    keyword: *const c_char,
    index: c_int,
    url_value: *const c_char,
}

#[cfg(feature = "native-engine-test-seams")]
unsafe extern "C" {
    fn cbm_resolve_stats_add(event: c_int, amount: u64);
}

fn lookup_probe() {
    #[cfg(feature = "native-engine-test-seams")]
    // SAFETY: 0 is CBM_RESOLVE_STAT_LOOKUP_PROBES in resolve_stats.h.
    unsafe {
        cbm_resolve_stats_add(0, 1);
    }
}

unsafe fn c_bytes<'a>(value: *const c_char) -> Option<&'a [u8]> {
    if value.is_null() {
        return None;
    }
    // SAFETY: the caller supplies a live NUL-terminated string.
    Some(unsafe { CStr::from_ptr(value) }.to_bytes())
}

struct ImportCache {
    imports: *const Import,
    count: usize,
    built: bool,
    first_row: *mut HashTable,
    modules: *mut HashTable,
}

impl Default for ImportCache {
    fn default() -> Self {
        Self {
            imports: ptr::null(),
            count: 0,
            built: false,
            first_row: ptr::null_mut(),
            modules: ptr::null_mut(),
        }
    }
}

impl Drop for ImportCache {
    fn drop(&mut self) {
        // SAFETY: the cache owns both tables, and cbm_ht_free accepts NULL.
        unsafe {
            cbm_ht_free(self.first_row);
            cbm_ht_free(self.modules);
        }
    }
}

thread_local! {
    static FILE: RefCell<ImportCache> = RefCell::new(ImportCache::default());
}

impl ImportCache {
    fn prepare(&mut self, imports: &[Import]) -> bool {
        if imports.is_empty()
            || self.imports != imports.as_ptr()
            || self.count != imports.len()
        {
            return false;
        }
        if self.built {
            return !self.first_row.is_null();
        }
        self.built = true;

        // SAFETY: inputs stay live through file_end. The tables borrow keys and rows.
        unsafe {
            let rows = cbm_ht_create((imports.len() as u32).wrapping_mul(2));
            let modules = cbm_ht_create(16);
            if !rows.is_null()
                && !modules.is_null()
                && imports.iter().all(|row| {
                    lookup_probe();
                    if row.local_name.is_null()
                        || row.module_path.is_null()
                        || !cbm_ht_get(rows, row.local_name).is_null()
                    {
                        return true;
                    }
                    let value = ptr::from_ref(row).cast_mut().cast();
                    cbm_ht_set(rows, row.local_name, value);
                    cbm_ht_get(rows, row.local_name) == value
                })
            {
                self.first_row = rows;
                self.modules = modules;
                return true;
            }
            cbm_ht_free(rows);
            cbm_ht_free(modules);
        }
        false
    }

    fn row_named<'a>(
        &mut self,
        name: &[u8],
        imports: &'a [Import],
    ) -> Option<&'a Import> {
        if name.len() < EXPANSION_SIZE && self.prepare(imports) {
            let mut key = [0; EXPANSION_SIZE];
            key[..name.len()].copy_from_slice(name);
            lookup_probe();
            ffi_output::bytes(&key[..=name.len()]);
            // SAFETY: key is NUL-terminated and any returned row belongs to imports.
            return unsafe {
                cbm_ht_get(self.first_row, key.as_ptr().cast())
                    .cast::<Import>()
                    .as_ref()
            };
        }
        imports.iter().find(|row| {
            lookup_probe();
            !row.module_path.is_null() && row.name() == Some(name)
        })
    }

    fn imports_module(
        &mut self,
        imports: &[Import],
        module: &'static CStr,
    ) -> bool {
        let search = || {
            imports.iter().any(|row| {
                lookup_probe();
                row.path()
                    .map(strip_node_scheme)
                    .and_then(|path| path.strip_prefix(module.to_bytes()))
                    .is_some_and(|tail| {
                        tail.is_empty() || b".:/".contains(&tail[0])
                    })
            })
        };
        if !self.prepare(imports) {
            return search();
        }
        let key = ffi_output::c_str(module);
        let yes = ptr::without_provenance_mut::<c_void>(1);
        let no = ptr::without_provenance_mut::<c_void>(2);
        // SAFETY: modules is live, the key is static, and values are opaque tokens.
        unsafe {
            let known = cbm_ht_get(self.modules, key);
            if !known.is_null() {
                return known == yes;
            }
            let found = search();
            cbm_ht_set(self.modules, key, if found { yes } else { no });
            found
        }
    }
}

fn strip_node_scheme(path: &[u8]) -> &[u8] {
    path.strip_prefix(b"node:").unwrap_or(path)
}

fn expansion<'a>(
    callee: &[u8],
    imports: &[Import],
    cache: &mut ImportCache,
    out: &'a mut [u8; EXPANSION_SIZE],
) -> &'a [u8] {
    // A separator at offset zero is ignored, even if it occurs again later.
    let head = [b"::".as_slice(), b".", b":", b"/", b"\\"]
        .iter()
        .filter_map(|separator| {
            callee
                .windows(separator.len())
                .position(|part| part == *separator)
        })
        .filter(|&at| at > 0)
        .min();
    let key = &callee[..head.unwrap_or(callee.len())];
    let Some(path) = cache
        .row_named(key, imports)
        .and_then(Import::path)
        .map(strip_node_scheme)
    else {
        return &[];
    };

    let (separator, suffix) = match head {
        Some(head) => (b"".as_slice(), &callee[head..]),
        None if path
            .strip_suffix(callee)
            .and_then(|prefix| prefix.last())
            .is_some_and(|byte| SEPARATORS.contains(byte)) =>
        {
            (b"".as_slice(), b"".as_slice())
        }
        None => (b".".as_slice(), callee),
    };
    let mut len = 0;
    for part in [path, separator, suffix] {
        let count = part.len().min(out.len() - 1 - len);
        out[len..len + count].copy_from_slice(&part[..count]);
        len += count;
    }
    &out[..len]
}

fn matching_api(
    language: c_int,
    callee: &[u8],
    imports: &[Import],
    cache: &mut ImportCache,
) -> Option<&'static SpawnApi> {
    let table = spawn_table(language);
    if callee.is_empty() || table.is_empty() {
        return None;
    }
    let mut expanded = [0; EXPANSION_SIZE];
    let expanded = expansion(callee, imports, cache, &mut expanded);
    table.iter().find(|row| {
        let spelling = row.spelling().to_bytes();
        match row.rule {
            Rule::Qualified => callee == spelling || expanded == spelling,
            Rule::Bare => callee == spelling,
            Rule::BareImported => {
                // SAFETY: imported rows always have a static module string.
                callee == spelling
                    && cache.imports_module(imports, unsafe {
                        CStr::from_ptr(row.module)
                    })
            }
            Rule::StringReceiver => {
                callee.strip_suffix(spelling).is_some_and(|receiver| {
                    receiver.len() >= 2
                        && b"\"'".contains(&receiver[0])
                        && receiver.first() == receiver.last()
                })
            }
        }
    })
}

#[unsafe(no_mangle)]
extern "C" fn cbm_spawn_file_begin(imports: *const Import, count: c_int) {
    FILE.with(|slot| {
        *slot.borrow_mut() = ImportCache {
            imports,
            count: count.max(0) as usize,
            built: false,
            first_row: ptr::null_mut(),
            modules: ptr::null_mut(),
        };
    });
}

#[unsafe(no_mangle)]
extern "C" fn cbm_spawn_file_end() {
    FILE.with(|slot| *slot.borrow_mut() = ImportCache::default());
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_spawn_match(
    language: c_int,
    callee: *const c_char,
    imports: *const Import,
    count: c_int,
) -> *const SpawnApi {
    // SAFETY: C supplies a live NUL-terminated callee or NULL.
    let Some(callee) = (unsafe { c_bytes(callee) }) else {
        return ptr::null();
    };
    let imports = if imports.is_null() || count <= 0 {
        &[]
    } else {
        // SAFETY: C supplies count live import rows.
        unsafe { slice::from_raw_parts(imports, count as usize) }
    };
    FILE.with(|slot| {
        let Some(row) =
            matching_api(language, callee, imports, &mut slot.borrow_mut())
        else {
            return ptr::null();
        };
        ffi_output::c_str(row.spelling());
        if !row.module.is_null() {
            // SAFETY: the module points to a static C string.
            ffi_output::c_str(unsafe { CStr::from_ptr(row.module) });
        }
        // SAFETY: the table row is static and initialized.
        unsafe { ffi_output::written(row, 1) };
        ptr::from_ref(row)
    })
}

fn first_literal(text: &[u8]) -> Option<&[u8]> {
    let open = text.iter().position(|byte| QUOTES.contains(byte))?;
    let quote = text[open];
    let start = open + 1;
    let mut end = start;
    while let Some(&byte) = text.get(end) {
        if byte == quote {
            return Some(&text[start..end.min(start + LITERAL_SIZE - 1)]);
        }
        end += if byte == b'\\' && end + 1 < text.len() {
            2
        } else {
            1
        };
    }
    None
}

fn word_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn skip_space(text: &[u8]) -> &[u8] {
    trim_start(text, b" \t\r\n")
}

fn trim_start<'a>(text: &'a [u8], whitespace: &[u8]) -> &'a [u8] {
    let start = text
        .iter()
        .position(|byte| !whitespace.contains(byte))
        .unwrap_or(text.len());
    &text[start..]
}

fn skip_label(text: &[u8]) -> &[u8] {
    let name = text.iter().take_while(|&&byte| word_char(byte)).count();
    if name > 0 {
        let rest = skip_space(&text[name..]);
        if let Some((&label, value)) = rest.split_first()
            && b":=".contains(&label)
            && value.first() != Some(&label)
        {
            return skip_space(value);
        }
    }
    text
}

fn first_element(expr: &[u8]) -> Option<&[u8]> {
    let mut open = 0;
    while let Some(&byte) = expr.get(open) {
        if word_char(byte) || b"!.&:<> ".contains(&byte) {
            open += 1;
        } else if expr[open..].starts_with(b"[]") {
            open += 2;
        } else {
            break;
        }
    }
    let bracket = *expr.get(open)?;
    if !b"[({".contains(&bracket) {
        return None;
    }
    let prefix = &expr[..open];
    let constructors: &[&[u8]] = &[
        b"listOf",
        b"arrayOf",
        b"mutableListOf",
        b"List.of",
        b"Arrays.asList",
        b"vec!",
        b"c",
        b"Cmd",
    ];
    if !(prefix.is_empty()
        || (prefix.len() <= 2 && prefix.iter().all(|byte| b"&.".contains(byte)))
        || (prefix.starts_with(b"new ") && prefix.ends_with(b"[]"))
        || constructors.contains(&prefix))
    {
        return None;
    }

    let element = skip_space(&expr[open + 1..]);
    let mut end = 0;
    let mut depth = 0;
    while let Some(&byte) = element.get(end) {
        if QUOTES.contains(&byte) {
            let Some(close) =
                element[end + 1..].iter().position(|&next| next == byte)
            else {
                break;
            };
            end += close + 1;
        } else if b"[({".contains(&byte) {
            depth += 1;
        } else if b"])}".contains(&byte) {
            if depth == 0 {
                break;
            }
            depth -= 1;
        } else if byte == b',' && depth == 0 {
            break;
        }
        end += 1;
    }
    (end > 0 && end < LITERAL_SIZE).then(|| &element[..end])
}

fn expr_literal(mut expr: &[u8]) -> Option<&[u8]> {
    for _ in 0..3 {
        expr = skip_label(skip_space(expr));
        let prefixed = expr
            .iter()
            .take(2)
            .take_while(|byte| b"rRbBuUfFL@$".contains(byte))
            .count();
        let leading = &expr[prefixed..];
        if leading.first().is_some_and(|byte| QUOTES.contains(byte))
            && let Some(literal) = first_literal(leading)
        {
            return Some(literal);
        }
        expr = first_element(expr)?;
    }
    None
}

fn arg_literal<'a>(
    args: &'a [CallArg],
    first: Option<&'a [u8]>,
    language: c_int,
    index: i8,
    anywhere: bool,
) -> Option<&'a [u8]> {
    let expression = args
        .iter()
        .filter(|arg| arg.index == c_int::from(index))
        // SAFETY: an argument has a live expression string or NULL.
        .find_map(|arg| unsafe { c_bytes(arg.expr) });
    let Some(expr) = expression else {
        return (args.is_empty() && index == 0)
            .then_some(first)
            .flatten()
            .map(truncate_literal);
    };
    let literal = if anywhere {
        first_literal(expr)
    } else {
        expr_literal(expr)
    };
    literal.or_else(|| {
        ((language == lang::TCL
            && !expr.iter().any(|byte| b"$[".contains(byte)))
            || first == Some(expr))
        .then(|| truncate_literal(expr))
    })
}

fn truncate_literal(text: &[u8]) -> &[u8] {
    &text[..text.len().min(LITERAL_SIZE - 1)]
}

fn prefix_word(word: &[u8]) -> bool {
    if word == b"env" || word.ends_with(b"/env") {
        return true;
    }
    let name = word.iter().take_while(|&&byte| word_char(byte)).count();
    name > 0 && word.get(name) == Some(&b'=')
}

fn program_word(mut literal: &[u8], capacity: usize) -> &[u8] {
    let word = loop {
        literal = trim_start(literal, b" \t");
        let end = literal
            .iter()
            .position(|byte| b" \t\r\n".contains(byte))
            .unwrap_or(literal.len());
        let word = &literal[..end];
        if !prefix_word(word) || end == literal.len() {
            break word;
        }
        literal = &literal[end..];
    };
    let start = word
        .iter()
        .rposition(|byte| b"/\\".contains(byte))
        .map_or(0, |at| at + 1);
    let name = &word[start..];
    if name.is_empty()
        || name.len() >= PROGRAM_MAX
        || name.len() >= capacity
        || name
            .iter()
            .any(|byte| b"$%{}\x60()<>|;&*?[]\"'".contains(byte))
    {
        DYNAMIC
    } else {
        name
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_spawn_program(
    api: &SpawnApi,
    language: c_int,
    call: &Call,
    out: *mut c_char,
    capacity: usize,
) {
    if capacity == 0 {
        return;
    }
    let literal = if matches!(api.rule, Rule::StringReceiver) {
        // SAFETY: the caller supplies the live callee string.
        unsafe { c_bytes(call.callee_name) }.and_then(first_literal)
    } else {
        let args = if call.arg_count > 0 {
            // SAFETY: CBMCall supplies arg_count live argument rows.
            unsafe { slice::from_raw_parts(call.args, call.arg_count as usize) }
        } else {
            &[]
        };
        // SAFETY: the caller supplies a live string or NULL for valid counts.
        let first = if call.arg_count >= 0 {
            unsafe { c_bytes(call.first_string_arg) }
        } else {
            None
        };
        arg_literal(args, first, language, api.arg, api.alt == ANY_LITERAL)
            .or_else(|| {
                (api.alt >= 0)
                    .then(|| arg_literal(args, first, language, api.alt, false))
                    .flatten()
            })
    };
    let name =
        literal.map_or(DYNAMIC, |literal| program_word(literal, capacity));
    let len = name.len().min(capacity - 1);
    let mut staged = [0; PROGRAM_MAX];
    staged[..len].copy_from_slice(&name[..len]);
    // SAFETY: The output may alias the input, but it cannot alias the local copy.
    unsafe {
        ptr::copy_nonoverlapping(staged.as_ptr(), out.cast(), len + 1);
        ffi_output::written(out, len + 1);
    }
}
