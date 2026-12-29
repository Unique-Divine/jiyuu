//! Index runs started from the UI. Each has a slot that keeps its thread until
//! the slot is reused or the server is freed, so no run outlives the daemon
//! that owns the callback.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread::{Builder, JoinHandle};

use super::log;
use crate::ffi_output::c_str;
use crate::ui_handler::HttpError;
use crate::ui_logs::push_escaped;

const SLOTS: usize = 4;
/// The size C gives a thread by default.
const STACK: usize = 8 * 1024 * 1024;

const RUNNING: c_int = 1;
const DONE: c_int = 2;
const FAILED: c_int = 3;

unsafe extern "C" {
    fn cbm_project_name_with_override(
        root: *const c_char,
        name: *const c_char,
    ) -> *mut c_char;
}

pub(super) type IndexExecutor = unsafe extern "C" fn(
    context: *mut c_void,
    root: *const c_char,
    project: *const c_char,
) -> c_int;

/// The daemon's index callback.
#[derive(Clone, Copy)]
pub(super) struct Executor {
    pub(super) run: IndexExecutor,
    pub(super) context: *mut c_void,
}

// SAFETY: the daemon allows the callback on any thread, and keeps the context
// until the server that joins these threads is freed.
unsafe impl Send for Executor {}

struct Job {
    root: CString,
    status: Arc<AtomicI32>,
    error: &'static str,
    thread: Option<JoinHandle<()>>,
}

impl Job {
    fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Join the thread, if there is one. std panics when the system refuses.
    fn join(&mut self) -> bool {
        self.thread.take().is_none_or(|thread| {
            catch_unwind(AssertUnwindSafe(|| thread.join())).is_ok()
        })
    }
}

#[derive(Default)]
pub(super) struct Jobs([Option<Job>; SLOTS]);

impl Jobs {
    /// Index `root` in the first free slot, and return the slot's number.
    pub(super) fn start(
        &mut self,
        executor: Executor,
        root: CString,
        project: CString,
    ) -> Result<usize, HttpError> {
        let (number, slot) = self
            .0
            .iter_mut()
            .enumerate()
            .find(|(_, job)| job.as_ref().is_none_or(Job::finished))
            .ok_or(HttpError(429, "all index slots busy"))?;
        // A run that cannot be joined stays listed.
        if !slot.as_mut().is_none_or(Job::join) {
            return Err(HttpError(503, "index worker unavailable"));
        }
        let status = Arc::new(AtomicI32::new(RUNNING));
        let thread = Builder::new().stack_size(STACK).spawn({
            let (root, status) = (root.clone(), status.clone());
            move || index(executor, &root, &project, &status)
        });
        let started = thread.is_ok();
        if !started {
            status.store(FAILED, Ordering::SeqCst);
        }
        *slot = Some(Job {
            root,
            status,
            error: if started {
                "daemon index operation failed"
            } else {
                "thread creation failed"
            },
            thread: thread.ok(),
        });
        started
            .then_some(number)
            .ok_or(HttpError(500, "thread creation failed"))
    }

    /// The body of `/api/index-status`.
    pub(super) fn status_json(&self) -> Vec<u8> {
        let mut out = b"[".to_vec();
        for (number, job) in self.0.iter().enumerate() {
            let Some(job) = job else { continue };
            if out.len() > 1 {
                out.push(b',');
            }
            let (status, error) = match job.status.load(Ordering::SeqCst) {
                RUNNING => ("indexing", ""),
                DONE => ("done", ""),
                _ => ("error", job.error),
            };
            out.extend(
                format!(r#"{{"slot":{number},"status":"{status}","path":""#)
                    .bytes(),
            );
            push_escaped(&mut out, job.root.to_bytes());
            out.extend(format!(r#"","error":"{error}"}}"#).bytes());
        }
        out.push(b']');
        out
    }

    /// Join every finished run. False when one is still running, or could not
    /// be joined.
    pub(super) fn join(&mut self) -> bool {
        self.0
            .iter_mut()
            .flatten()
            .all(|job| job.finished() && job.join())
    }
}

fn index(executor: Executor, root: &CStr, project: &CStr, status: &AtomicI32) {
    // SAFETY: both names are C strings. The result is NULL or a malloc string
    // that is copied and freed here.
    let name = unsafe {
        let name = cbm_project_name_with_override(c_str(root), c_str(project));
        let copy = (!name.is_null()).then(|| CStr::from_ptr(name).to_owned());
        libc::free(name.cast());
        copy.unwrap_or_default()
    };
    let fields = [(c"project", name.as_c_str()), (c"path", root)];
    log::info(c"ui.index.start", &fields);
    // SAFETY: the daemon keeps the callback's context until this thread is
    // joined, and both names outlive the call.
    let ok =
        unsafe { (executor.run)(executor.context, c_str(root), c_str(project)) }
            == 0;
    status.store(if ok { DONE } else { FAILED }, Ordering::SeqCst);
    let [project, path] = fields;
    if ok {
        log::info(c"ui.index.done", &[project, path, (c"rc", c"ok")]);
    } else {
        log::error(c"ui.index.done", &[project, path, (c"rc", c"err")]);
    }
}

/// glibc refuses to join a detached thread with an error. Other systems leave
/// that undefined.
#[cfg(all(test, target_os = "linux", target_env = "gnu"))]
mod tests {
    use std::os::unix::thread::JoinHandleExt;
    use std::ptr;
    use std::sync::atomic::AtomicBool;
    use std::thread::yield_now;

    use super::*;

    static RELEASED: AtomicBool = AtomicBool::new(false);

    /// Keeps its thread alive after std reports the thread finished.
    struct Linger;

    impl Drop for Linger {
        fn drop(&mut self) {
            while !RELEASED.load(Ordering::SeqCst) {
                yield_now();
            }
        }
    }

    thread_local!(static LINGER: Linger = const { Linger });

    unsafe extern "C" fn run(
        _: *mut c_void,
        _: *const c_char,
        _: *const c_char,
    ) -> c_int {
        LINGER.with(|_| ());
        0
    }

    #[test]
    fn a_run_that_cannot_be_joined_stays_listed() {
        let context = ptr::null_mut();
        let mut jobs = Jobs::default();
        let start = |jobs: &mut Jobs, root: &CStr| {
            jobs.start(Executor { run, context }, root.into(), c"name".into())
        };
        assert_eq!(start(&mut jobs, c"/first"), Ok(0));
        let job = jobs.0[0].as_ref().unwrap();
        while !job.finished() {
            yield_now();
        }
        let thread = job.thread.as_ref().unwrap().as_pthread_t();
        // SAFETY: the thread lives until RELEASED, and nothing joined it.
        assert_eq!(unsafe { libc::pthread_detach(thread) }, 0);
        assert_eq!(
            start(&mut jobs, c"/second"),
            Err(HttpError(503, "index worker unavailable"))
        );
        RELEASED.store(true, Ordering::SeqCst);
        assert_eq!(
            String::from_utf8(jobs.status_json()).unwrap(),
            r#"[{"slot":0,"status":"done","path":"/first","error":""}]"#
        );
        assert_eq!(start(&mut jobs, c"/third"), Ok(0));
        while !jobs.join() {
            yield_now();
        }
    }
}
