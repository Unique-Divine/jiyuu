use super::*;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_resolve_cache_dir_into(out: *mut c_char, size: usize) -> bool;
    fn cbm_mkdir_p_ex(path: Text, mode: i32, policy: u32) -> bool;
    fn cbm_unlink(path: Text) -> i32;
    #[cfg_attr(unix, link_name = "mkstemp")]
    fn cbm_mkstemp(path: *mut c_char) -> i32;
}

fn file(path: &CStr) -> Option<&std::path::Path> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(std::ffi::OsStr::from_bytes(path.to_bytes()).as_ref())
    }
    #[cfg(not(unix))]
    {
        Some(path.to_str().ok()?.as_ref())
    }
}

pub(super) fn claim(path: &CStr, error: &mut i32) -> FenceClaim {
    let Some(path) = file(path) else {
        return FenceClaim::Failed;
    };
    match File::create_new(path) {
        Ok(_) => FenceClaim::Created,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            FenceClaim::Exists
        }
        Err(e) => {
            *error = e.raw_os_error().unwrap_or_default();
            FenceClaim::Failed
        }
    }
}

fn unlink(path: &CStr) {
    if !path.is_empty() {
        // SAFETY: The artifact owns the terminated path.
        unsafe {
            cbm_unlink(c_str(path));
        }
    }
}

fn unique(kind: &CStr) -> Option<CString> {
    static LOCK: Mutex<()> = Mutex::new(());
    let mut cache = [0; 4096];
    let mut path = Vec::new();
    // SAFETY: The resolver writes a terminated string on success.
    if unsafe { cbm_resolve_cache_dir_into(cache.as_mut_ptr(), cache.len()) } {
        // SAFETY: The successful resolver terminated the cache path.
        path.extend_from_slice(
            unsafe { CStr::from_ptr(cache.as_ptr()) }.to_bytes(),
        );
        path.extend_from_slice(b"/logs");
        let dir = CString::new(path.clone()).ok()?;
        // SAFETY: The directory name lives through the call. Policy 1 follows owned directories.
        if path.len() >= 4096
            || !unsafe { cbm_mkdir_p_ex(c_str(&dir), 0o700, 1) }
        {
            return None;
        }
        path.push(b'/');
    }
    path.extend_from_slice(b".worker-");
    path.extend_from_slice(kind.to_bytes());
    path.extend_from_slice(b"-XXXXXX\0");
    if path.len() > 4096 {
        return None;
    }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: The mutable template has six trailing Xs followed by NUL.
    let fd = unsafe { cbm_mkstemp(path.as_mut_ptr().cast()) };
    if fd < 0 {
        return None;
    }
    // SAFETY: This function owns the newly created descriptor.
    unsafe {
        libc::close(fd);
    }
    CString::from_vec_with_nul(path).ok()
}

#[derive(Default)]
pub(super) struct Artifacts {
    pub(super) response: CString,
    pub(super) log: CString,
    reserve: CString,
    fence: CString,
}

fn copy(out: &mut [c_char], bytes: &[u8]) {
    for (dst, src) in out.iter_mut().zip(bytes) {
        *dst = *src as c_char;
    }
}

fn event(line: &[u8]) -> Option<&[u8]> {
    let (key, end) = if line.starts_with(b"level=") {
        (b" msg=".as_slice(), b' ')
    } else if line.starts_with(b"{\"level\":") {
        (b"\"event\":\"".as_slice(), b'"')
    } else {
        return None;
    };
    let start = line.windows(key.len()).position(|w| w == key)? + key.len();
    let name = line[start..]
        .split(|b| [0, end, b'\n', b'\r'].contains(b))
        .next()?;
    (!name.is_empty() && name.len() < 128).then_some(name)
}

impl Artifacts {
    pub(super) fn create(fenced: bool) -> Option<Self> {
        let mut files = Self::default();
        let failed = if let Some(response) = unique(c"response") {
            files.response = response;
            if let Some(log) = unique(c"log") {
                files.log = log;
                if !fenced {
                    return Some(files);
                }
                if let Some(reserve) = unique(c"publish") {
                    files.reserve = reserve;
                    if files.reserve.to_bytes().len() + 6 < 4096 {
                        files.fence = CString::new(
                            [files.reserve.to_bytes(), b".claim"].concat(),
                        )
                        .ok()?;
                        return Some(files);
                    }
                }
                c"publish_fence"
            } else {
                c"log"
            }
        } else {
            c"response"
        };
        let error = number(
            std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or_default(),
        );
        log!(
            3,
            c"index.supervisor.artifact_create_failed",
            c"artifact",
            failed,
            c"errno",
            &error
        );
        files.cleanup();
        None
    }
    pub(super) fn fence(&self) -> Option<&CStr> {
        (!self.fence.is_empty()).then_some(&self.fence)
    }
    pub(super) fn remove_fence(&self) {
        unlink(&self.fence);
        unlink(&self.reserve);
    }
    pub(super) fn cleanup(&self) {
        unlink(&self.response);
        unlink(&self.log);
        self.remove_fence();
    }

    pub(super) fn relay(
        &self,
        offset: &mut c_long,
        callback: unsafe extern "C" fn(Text, Handle),
        context: Handle,
    ) -> bool {
        let Some(path) = file(&self.log) else {
            return true;
        };
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        let Ok(mut log) = opts.open(path) else {
            return true;
        };
        if !log.metadata().is_ok_and(|m| m.is_file())
            || log.seek(SeekFrom::Start(*offset as u64)).is_err()
        {
            return true;
        }
        let mut reader = BufReader::new(log);
        let mut line = Vec::with_capacity(1024);
        for _ in 0..64 {
            line.clear();
            let Ok(n) = reader.by_ref().take(1023).read_until(b'\n', &mut line)
            else {
                return true;
            };
            if line.last() == Some(&b'\n') {
                line.pop();
            } else if n < 1023 {
                return true;
            }
            *offset += n as c_long;
            if !line.is_empty() {
                line.push(0);
                // SAFETY: A terminated line and the registered context live throughout the callback.
                unsafe {
                    callback(line.as_ptr().cast(), context);
                }
            }
        }
        reader.fill_buf().map_or(true, |buf| buf.is_empty())
    }

    pub(super) fn response(&self, result: &mut WorkerResult) -> i32 {
        let Some(mut input) =
            file(&self.response).and_then(|p| File::open(p).ok())
        else {
            return 1;
        };
        let Ok(size) = input.metadata().map(|m| m.len()) else {
            return 1;
        };
        if size > 10 * 1024 * 1024 - 16 {
            return 2;
        }
        if size == 0 {
            return 1;
        }
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(size as usize).is_err() {
            return 1;
        }
        bytes.resize(size as usize, 0);
        if input.read_exact(&mut bytes).is_err() {
            return 1;
        }
        result.response = crate::compact::owned(&bytes);
        i32::from(result.response.is_null())
    }

    pub(super) fn last_phase(&self, result: &mut WorkerResult) {
        copy(&mut result.worker_log, self.log.to_bytes());
        let mut phase = b"unknown".to_vec();
        if let Some(mut log) = file(&self.log).and_then(|p| File::open(p).ok()) {
            let size = log.metadata().map_or(0, |m| m.len());
            if log
                .seek(SeekFrom::Start(size.saturating_sub(65536)))
                .is_ok()
            {
                let mut reader = BufReader::new(log);
                let mut line = Vec::new();
                while let Ok(1..) =
                    reader.by_ref().take(1023).read_until(b'\n', &mut line)
                {
                    if let Some(name) = event(&line) {
                        phase = name.to_vec();
                    }
                    line.clear();
                }
            }
        }
        copy(&mut result.last_phase, &phase);
    }
    pub(super) fn finish(
        &self,
        d: Disposition,
        r: &WorkerResult,
        p: &ProcessResult,
    ) {
        unlink(&self.response);
        // SAFETY: Every process outcome maps to a static name.
        let outcome = unsafe { CStr::from_ptr(cbm_proc_outcome_str(r.outcome)) };
        let exit = number(r.exit_code);
        let signal = number(r.term_signal);
        log!(
            1,
            c"index.supervisor.reap",
            c"outcome",
            outcome,
            c"exit_code",
            &exit,
            c"signal",
            &signal
        );
        if !matches!(d, Disposition::Clean | Disposition::ResponseMissing)
            && p.job_memory_limit_bytes > 0
        {
            let limit = number(p.job_memory_limit_bytes);
            let peak = number(p.peak_job_memory_bytes);
            log!(
                2,
                c"index.supervisor.worker_memory",
                c"job_limit_bytes",
                &limit,
                c"peak_job_memory_bytes",
                if p.job_memory_available {
                    &peak
                } else {
                    c"unavailable"
                }
            );
        }
        match d {
            Disposition::ResponseRejected => log!(
                3,
                c"index.supervisor.response_rejected",
                c"reason",
                c"payload_too_large",
                c"log",
                &self.log
            ),
            Disposition::ContainmentFailed => log!(
                3,
                c"index.supervisor.containment_failed",
                c"outcome",
                outcome,
                c"log",
                &self.log
            ),
            Disposition::ResourceProbeFailed => log!(
                3,
                c"index.supervisor.resource_probe_failed",
                c"resource",
                c"rss_bytes",
                c"log",
                &self.log
            ),
            Disposition::ResourceLimit => log!(
                2,
                c"index.supervisor.resource_limit",
                c"resource",
                if r.violation.resource == 3 {
                    c"rss_bytes"
                } else {
                    c"duration_ms"
                },
                c"log",
                &self.log
            ),
            Disposition::Cancelled => log!(
                2,
                c"index.supervisor.worker_cancelled",
                c"outcome",
                outcome,
                c"log",
                &self.log
            ),
            Disposition::ResponseMissing => {
                // SAFETY: The phase was copied into a zero-filled array with space for NUL.
                let phase = unsafe { CStr::from_ptr(r.last_phase.as_ptr()) };
                log!(
                    3,
                    c"index.supervisor.no_response",
                    c"exit_code",
                    &exit,
                    c"last_phase",
                    phase,
                    c"log",
                    &self.log
                );
            }
            Disposition::Clean => {
                // SAFETY: Profiling is configured before worker launch.
                if unsafe { cbm_profile_active } {
                    log!(1, c"index.supervisor.profile_log", c"log", &self.log);
                } else {
                    unlink(&self.log);
                }
            }
            Disposition::WorkerFailed => log!(
                2,
                c"index.supervisor.worker_failed",
                c"outcome",
                outcome,
                c"exit_code",
                &exit,
                c"log",
                &self.log
            ),
        }
    }
}
