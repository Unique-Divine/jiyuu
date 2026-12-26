//! Worker flags are internal. Their order and the supervisor build are part of the contract.
use std::ffi::CStr;
pub(super) const BUILD: &CStr = c"--index-worker-build";
pub(super) const BUDGET: &CStr = c"--index-worker-memory-budget-bytes";
pub(super) const SINGLE: &CStr = c"--index-worker-single-thread";
pub(super) const MARKER: &CStr = c"--index-worker-marker";
pub(super) const QUARANTINE: &CStr = c"--index-worker-quarantine";
pub(super) const FENCE: &CStr = c"--index-worker-publish-fence";

pub(super) fn fingerprint(value: &CStr) -> bool {
    value.count_bytes() == 64
        && value
            .to_bytes()
            .iter()
            .all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
}

pub(super) struct Worker<'a> {
    pub build: &'a CStr,
    pub args: &'a CStr,
    pub response: &'a CStr,
    pub single: bool,
    pub marker: Option<&'a CStr>,
    pub quarantine: Option<&'a CStr>,
    pub budget: usize,
    pub fence: Option<&'a CStr>,
}

pub(super) fn parse<'a>(args: &[Option<&'a CStr>]) -> Option<Worker<'a>> {
    let mut args = args.iter().copied().peekable();
    let mut required = || args.next().flatten().filter(|s| !s.is_empty());
    required()?;
    if required()? != c"cli"
        || required()? != c"--index-worker"
        || required()? != BUILD
    {
        return None;
    }
    let build = required()?;
    if !fingerprint(build) || required()? != c"index_repository" {
        return None;
    }
    let json = required()?;
    if required()? != c"--response-out" {
        return None;
    }
    let response = required()?;
    let mut budget = 0;
    if args.next_if_eq(&Some(BUDGET)).is_some() {
        let value = args.next()??.to_str().ok()?;
        if !value.bytes().all(|n| n.is_ascii_digit()) {
            return None;
        }
        budget = value.parse().ok()?;
        if budget == 0 {
            return None;
        }
    }
    let single = args.next_if_eq(&Some(SINGLE)).is_some();
    let mut path = |key| {
        if args.next_if_eq(&Some(key)).is_some() {
            Some(Some(args.next()?.filter(|s| !s.is_empty())?))
        } else {
            Some(None)
        }
    };
    let marker = path(MARKER)?;
    let quarantine = path(QUARANTINE)?;
    let fence = path(FENCE)?;
    if args.next().is_some() {
        return None;
    }
    Some(Worker {
        build,
        args: json,
        response,
        single,
        marker,
        quarantine,
        budget,
        fence,
    })
}
