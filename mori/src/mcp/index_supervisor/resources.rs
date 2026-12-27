use super::*;

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_now_ms() -> u64;
    fn cbm_subprocess_tree_rss_bytes(process: Handle, out: *mut u64) -> i32;
    fn cbm_subprocess_termination_pending(process: Handle) -> bool;
    fn cbm_subprocess_supervision_active(process: Handle) -> bool;
    fn cbm_index_resource_name(resource: i32) -> Text;
}

#[cfg(any(test, feature = "native-engine-test-seams"))]
pub(super) mod hooks {
    use super::*;
    type Clock = Option<unsafe extern "C" fn(Handle) -> u64>;
    type Probe = Option<unsafe extern "C" fn(Handle, *mut u64, Handle) -> i32>;
    pub(super) static HOOKS: Mutex<(Clock, Probe, usize)> =
        Mutex::new((None, None, 0));
    #[unsafe(no_mangle)]
    pub(in crate::index_supervision::worker) extern "C" fn cbm_index_supervisor_set_resource_hooks_for_testing(
        clock: Clock,
        probe: Probe,
        context: Handle,
    ) {
        *HOOKS.lock().unwrap_or_else(|e| e.into_inner()) =
            (clock, probe, context as usize);
    }
    #[unsafe(no_mangle)]
    extern "C" fn cbm_index_supervisor_reset_resource_hooks_for_testing() {
        cbm_index_supervisor_set_resource_hooks_for_testing(
            None,
            None,
            null_mut(),
        );
    }
}
pub(super) fn now() -> u64 {
    #[cfg(any(test, feature = "native-engine-test-seams"))]
    if let (Some(clock), _, context) =
        *hooks::HOOKS.lock().unwrap_or_else(|e| e.into_inner())
    {
        // SAFETY: Test callbacks and context live until reset.
        return unsafe { clock(context as Handle) };
    }
    // SAFETY: The platform clock takes no arguments.
    unsafe { cbm_now_ms() }
}
fn rss(process: Handle, bytes: &mut u64) -> i32 {
    #[cfg(any(test, feature = "native-engine-test-seams"))]
    if let (_, Some(probe), context) =
        *hooks::HOOKS.lock().unwrap_or_else(|e| e.into_inner())
    {
        // SAFETY: The worker and output slot live through the test callback.
        return unsafe { probe(process, bytes, context as Handle) };
    }
    // SAFETY: The worker owns the handle while polling.
    unsafe { cbm_subprocess_tree_rss_bytes(process, bytes) }
}

pub(super) struct Limits {
    policy: Policy,
    origin: u64,
    last: Option<u64>,
    failures: u32,
    logged: bool,
}
impl Limits {
    pub(super) fn new(policy: Policy, origin: u64) -> Self {
        let origin = if origin == 0 && policy.0[3].enabled {
            now()
        } else {
            origin
        };
        Self {
            policy,
            origin,
            last: None,
            failures: 0,
            logged: false,
        }
    }
    fn terminate(
        &mut self,
        w: &Worker,
        r: &mut WorkerResult,
        resource: i32,
        observed: u64,
        probe_failed: bool,
    ) {
        let limit = self.policy.0[resource as usize - 1].value;
        let mut error = 0;
        match w
            .supervision
            .limit(w.files.fence().map(|p| || claim(p, &mut error)), || {
                w.stop()
            }) {
            LimitAction::Accepted => {
                r.violation = Violation {
                    resource,
                    observed,
                    limit,
                };
                r.resource_probe_failed = probe_failed;
            }
            LimitAction::AfterPublication => {
                // SAFETY: Each resource has a static name.
                let name =
                    unsafe { CStr::from_ptr(cbm_index_resource_name(resource)) };
                let observed = number(observed);
                let limit = number(limit);
                log!(
                    2,
                    c"index.supervisor.resource_limit_after_publication",
                    c"resource",
                    name,
                    c"observed",
                    if probe_failed {
                        c"unmeasured"
                    } else {
                        &observed
                    },
                    c"limit",
                    &limit,
                    c"action",
                    c"not_enforced",
                    c"log",
                    &w.files.log
                );
            }
            LimitAction::FenceError if !self.logged => {
                self.logged = true;
                let errno = number(error);
                log!(
                    3,
                    c"index.supervisor.publication_claim_failed",
                    c"errno",
                    &errno,
                    c"action",
                    c"retry_next_poll",
                    c"log",
                    &w.files.log
                );
            }
            _ => {}
        }
    }
    pub(super) fn unmeasured(&mut self, w: &Worker, r: &mut WorkerResult) {
        self.terminate(w, r, 3, 0, true)
    }
    pub(super) fn check(&mut self, w: &Worker, r: &mut WorkerResult) -> bool {
        let [_, _, memory, duration] = self.policy.0;
        if !w.supervision.checks_limits()
            || (!memory.enabled && !duration.enabled)
        {
            return false;
        }
        // SAFETY: Polling owns a live process handle.
        if unsafe {
            cbm_subprocess_termination_pending(w.process)
                || !cbm_subprocess_supervision_active(w.process)
        } {
            return false;
        }
        let time = now();
        let mut failed = false;
        if memory.enabled
            && self
                .last
                .is_none_or(|last| time < last || time - last >= 250)
        {
            self.last = Some(time);
            let mut bytes = 0;
            match rss(w.process, &mut bytes) {
                1 if bytes > memory.value => {
                    self.failures = 0;
                    self.terminate(w, r, 3, bytes, false);
                    return false;
                }
                -1 => {
                    self.failures = self.failures.saturating_add(1);
                    failed = self.failures >= 3;
                }
                _ => self.failures = 0,
            }
        }
        let elapsed = time.saturating_sub(self.origin);
        if duration.enabled && elapsed > duration.value {
            self.terminate(w, r, 4, elapsed, false);
        }
        failed
    }
}
