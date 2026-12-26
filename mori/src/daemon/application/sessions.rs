//! The runtime's callbacks: one session for each connection, and at most one
//! request at a time in each.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

use super::client::{CANCELLED, HANDLER_ERROR, OK, REJECTED, UNAVAILABLE};
use super::json::{Object, jsonrpc_succeeded};
use super::native::*;
use super::server::{App, SessionHandle, SessionRef};
use super::state::{Context, NO_TOKEN, Session, SessionId};
use super::{index, mutations, watches, wire};

const JSONRPC_INTERNAL_ERROR: i32 = -32603;

/// # Safety
/// `app` is null or live, and `session` is null or an open session.
unsafe fn resolve<'a>(
    app: *mut c_void,
    session: *mut SessionHandle,
) -> Option<(&'a App, &'a SessionHandle)> {
    // SAFETY: the caller vouches for both.
    let (live, handle) =
        unsafe { (app.cast::<App>().as_ref()?, session.as_ref()?) };
    ptr::eq(handle.app, live).then_some((live, handle))
}

pub(super) unsafe extern "C" fn open(
    context: *mut c_void,
    client: u64,
    process: u64,
) -> *mut SessionHandle {
    // SAFETY: the runtime returns the application it was given.
    let Some(app) = (unsafe { context.cast::<App>().as_ref() }) else {
        return ptr::null_mut();
    };
    if client == 0 || process == 0 {
        return ptr::null_mut();
    }
    // SAFETY: the new server is only used here until the session is listed.
    // Its callbacks get the handle, which outlives the server.
    unsafe {
        let mcp = cbm_mcp_server_new(ptr::null());
        if mcp.is_null()
            || !cbm_mcp_server_release_pristine_memory_store(mcp.as_ref())
        {
            cbm_mcp_server_free(mcp);
            return ptr::null_mut();
        }
        let id = app.lock().next_id();
        let session = Box::into_raw(Box::new(SessionHandle {
            app,
            id,
            mcp,
            one_shot: AtomicBool::new(false),
        }));
        let context = session.cast();
        cbm_mcp_server_set_config(mcp.as_mut(), app.config.cast());
        cbm_mcp_server_set_watch_status_provider(
            mcp.as_mut(),
            Some(watches::status),
            context,
        );
        cbm_mcp_server_set_index_executor(
            mcp.as_mut(),
            Some(index::execute),
            context,
        );
        cbm_mcp_server_set_index_status_provider(
            mcp.as_mut(),
            Some(index::status),
            context,
        );
        cbm_mcp_server_set_index_named_owner(
            mcp.as_mut(),
            Some(index::named_owner),
            context,
        );
        cbm_mcp_server_set_project_mutation_guard(
            mcp.as_mut(),
            Some(mutations::session_begin),
            Some(mutations::session_end),
            context,
        );
        cbm_mcp_server_set_project_mutation_try_guard(
            mcp.as_mut(),
            Some(mutations::session_try_begin),
        );
        let mut state = app.lock();
        if app.stopping() {
            drop(state);
            free(session);
            return ptr::null_mut();
        }
        state
            .sessions
            .insert(0, Session::new(id, SessionRef::new(session)));
        session
    }
}

/// # Safety
/// `session` came from `open`, and nothing uses it any more.
unsafe fn free(session: *mut SessionHandle) {
    // SAFETY: the caller gives up the only owner.
    unsafe {
        let handle = Box::from_raw(session);
        cbm_mcp_server_free(handle.mcp);
    }
}

/// What a request answers: malloc'd bytes, or nothing.
struct Reply {
    bytes: *mut u8,
    length: u32,
}

impl Reply {
    const NONE: Self = Self {
        bytes: ptr::null_mut(),
        length: 0,
    };

    fn text(text: CText) -> Result<Self, c_int> {
        let length = u32::try_from(text.as_c_str().count_bytes())
            .map_err(|_| HANDLER_ERROR)?;
        Ok(Self {
            bytes: text.into_raw().cast(),
            length,
        })
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        // SAFETY: self owns the block, or it is null.
        unsafe { libc::free(self.bytes.cast()) };
    }
}

pub(super) unsafe extern "C" fn request(
    context: *mut c_void,
    session: *mut SessionHandle,
    token: u64,
    request: *const u8,
    length: u32,
    response_out: *mut *mut u8,
    length_out: *mut u32,
) -> c_int {
    // SAFETY: the runtime lends its application, an open session, `length`
    // request bytes, and outputs that are null or writable. It closes the
    // session only after this returns.
    unsafe {
        if let Some(out) = response_out.as_mut() {
            *out = ptr::null_mut();
        }
        if let Some(out) = length_out.as_mut() {
            *out = 0;
        }
        let Some((app, handle)) = resolve(context, session) else {
            return REJECTED;
        };
        if token == NO_TOKEN
            || request.is_null()
            || length == 0
            || response_out.is_null()
            || length_out.is_null()
        {
            return REJECTED;
        }
        let request = std::slice::from_raw_parts(request, length as usize);
        match app.request(handle, token, request) {
            Ok(mut reply) => {
                *response_out =
                    std::mem::replace(&mut reply.bytes, ptr::null_mut());
                *length_out = reply.length;
                OK
            }
            Err(status) => status,
        }
    }
}

impl App {
    fn request(
        &self,
        handle: &SessionHandle,
        token: u64,
        request: &[u8],
    ) -> Result<Reply, c_int> {
        let cancelled_before = self.begin_request(handle, token)?;
        let result = if cancelled_before {
            Err(CANCELLED)
        } else {
            self.dispatch(handle, request)
        };
        // A cancellation counts when it comes before this point. A later one
        // is stale and cannot reach the session's next request.
        let mut state = self.lock();
        // SAFETY: this request opened the scope of its live server.
        unsafe { cbm_mcp_server_request_scope_end(handle.mcp.as_ref()) };
        let Some(session) = state.session(handle.id) else {
            return Err(CANCELLED);
        };
        let cancelled = session.cancelled || session.cancel_token == token;
        session.request_active = false;
        session.active_token = NO_TOKEN;
        if session.cancel_token == token {
            session.cancel_token = NO_TOKEN;
        }
        let initialize =
            std::mem::take(&mut session.pending_background_initialize)
                || session.background_eligible;
        drop(state);
        if cancelled {
            return Err(CANCELLED);
        }
        let reply = result?;
        if initialize {
            self.background_initialize(handle);
        }
        Ok(reply)
    }

    /// Claim the session for one request. Returns whether the request was
    /// cancelled before it got here.
    fn begin_request(
        &self,
        handle: &SessionHandle,
        token: u64,
    ) -> Result<bool, c_int> {
        let mut state = self.lock();
        if self.stopping() {
            return Err(UNAVAILABLE);
        }
        let session = state
            .session(handle.id)
            .filter(|session| !session.cancelled)
            .ok_or(REJECTED)?;
        if session.request_active {
            return Err(HANDLER_ERROR);
        }
        if session.cancel_token != token {
            session.cancel_token = NO_TOKEN;
        }
        // SAFETY: the open session's server is live and idle.
        if !unsafe { cbm_mcp_server_request_scope_begin(handle.mcp.as_ref()) } {
            return Err(HANDLER_ERROR);
        }
        session.request_active = true;
        session.active_token = token;
        Ok(session.cancel_token == token)
    }

    /// Changing how a request is read may need a higher
    /// `CBM_DAEMON_PROTOCOL_VERSION` (service.h).
    fn dispatch(
        &self,
        handle: &SessionHandle,
        request: &[u8],
    ) -> Result<Reply, c_int> {
        let context = self
            .lock()
            .session(handle.id)
            .and_then(|session| session.context.clone());
        let kind = request.first().copied().unwrap_or_default();
        match (kind, context) {
            (wire::UI_READINESS_PROOF, _) => self.prove_readiness(request),
            (wire::SET_CONTEXT, None) => self.set_context(handle, request),
            (wire::MCP, Some(_)) => self.mcp(handle, request),
            (wire::TOOL, Some(_)) => self.tool(handle, request),
            (wire::HOOK_AUGMENT, Some(context)) => {
                hook_augment(handle, request, &context)
            }
            (wire::SET_UI_CONFIG, Some(context))
                if context.profile == wire::PROFILE_ALL =>
            {
                self.set_ui_config(request)
            }
            _ => Err(REJECTED),
        }
    }

    fn set_context(
        &self,
        handle: &SessionHandle,
        request: &[u8],
    ) -> Result<Reply, c_int> {
        let wanted = wire::decode_context(request).ok_or(REJECTED)?;
        let allowed = wanted
            .allowed
            .as_deref()
            .map(|path| canonical_path(path).ok_or(REJECTED))
            .transpose()?;
        // SAFETY: the strings are live, and the server copies the paths.
        let set = unsafe {
            cbm_hook_augment_invocation_supported(
                lend_optional(wanted.event.as_deref()),
                lend_optional(wanted.dialect.as_deref()),
            ) && canonical_directory(&wanted.root).is_some_and(|root| {
                cbm_mcp_server_set_session_context(
                    handle.mcp.as_ref(),
                    lend(&root),
                    lend_optional(allowed.as_deref()),
                )
            })
        };
        if !set {
            return Err(REJECTED);
        }
        // SAFETY: the server is live, and the profile was checked.
        unsafe {
            cbm_mcp_server_set_tool_profile(
                handle.mcp.as_ref(),
                wanted.profile.into(),
            );
        }
        if let Some(session) = self.lock().session(handle.id) {
            session.context = Some(Context {
                profile: wanted.profile,
                event: wanted.event,
                dialect: wanted.dialect,
            });
        }
        Ok(Reply::NONE)
    }

    fn mcp(
        &self,
        handle: &SessionHandle,
        request: &[u8],
    ) -> Result<Reply, c_int> {
        let message = wire::decode_text(request).ok_or(REJECTED)?;
        let parsed = ParsedRequest::parse(&message);
        // SAFETY: the server is live, and returns an owned response or null.
        let response = unsafe {
            CText::new(cbm_mcp_server_handle(&*handle.mcp, lend(&message)))
        };
        drop(message);
        let initialized = parsed.as_ref().is_some_and(|parsed| {
            parsed.0.has_id
                // SAFETY: the parsed request owns its method.
                && unsafe { borrow(parsed.0.method) } == Some(c"initialize")
        }) && response.as_ref().is_some_and(|response| {
            jsonrpc_succeeded(response.as_c_str().to_bytes())
        });
        if initialized && let Some(session) = self.lock().session(handle.id) {
            session.pending_background_initialize = true;
        }
        let reply = match response {
            Some(response) => {
                let request = parsed.as_ref().map(|parsed| &parsed.0);
                Reply::text(framable(response, request).ok_or(HANDLER_ERROR)?)?
            }
            None => Reply::NONE,
        };
        self.refresh_watch(&mut self.lock(), handle.id);
        Ok(reply)
    }

    fn tool(
        &self,
        handle: &SessionHandle,
        request: &[u8],
    ) -> Result<Reply, c_int> {
        let (tool, args) = wire::decode_tool(request).ok_or(REJECTED)?;
        handle.one_shot.store(true, Ordering::Relaxed);
        // SAFETY: the server is live, and returns an owned response or null.
        let response = unsafe {
            CText::new(cbm_mcp_handle_tool(
                handle.mcp.as_ref(),
                lend(&tool),
                lend(&args),
            ))
        };
        handle.one_shot.store(false, Ordering::Relaxed);
        let reply = Reply::text(response.ok_or(HANDLER_ERROR)?)?;
        self.refresh_watch(&mut self.lock(), handle.id);
        Ok(reply)
    }

    fn set_ui_config(&self, request: &[u8]) -> Result<Reply, c_int> {
        let change = wire::decode_ui_config(request).ok_or(REJECTED)?;
        let _state = self.lock();
        if self.stopping() {
            return Err(UNAVAILABLE);
        }
        let mut settings = UiSettings::default();
        // SAFETY: C fills the live settings, then reads them.
        let saved = unsafe {
            cbm_ui_config_load(&mut settings);
            settings.enabled = change.enabled.unwrap_or(settings.enabled);
            settings.port = change.port.map_or(settings.port, c_int::from);
            cbm_ui_config_save(&settings)
        };
        if saved {
            Ok(Reply::NONE)
        } else {
            Err(HANDLER_ERROR)
        }
    }

    /// Prove that this daemon holds the UI's secret, without sending it.
    fn prove_readiness(&self, request: &[u8]) -> Result<Reply, c_int> {
        let secret = self.readiness_secret.as_ref().ok_or(REJECTED)?;
        let challenge = wire::decode_readiness(request).ok_or(REJECTED)?;
        // SAFETY: the proof is one digest long, and its new owner frees it.
        unsafe {
            let proof = libc::malloc(wire::DIGEST_LEN).cast::<u8>();
            if proof.is_null() {
                return Err(HANDLER_ERROR);
            }
            crate::ffi_output::bytes(secret);
            cbm_hmac_sha256(
                secret.as_ptr().cast(),
                secret.len(),
                challenge.as_ptr().cast(),
                challenge.len(),
                proof,
            );
            Ok(Reply {
                bytes: proof,
                length: wire::DIGEST_LEN as u32,
            })
        }
    }

    /// End a session's work and take back all it subscribes to. Returns the
    /// automatic index job that has to be contained first.
    fn detach(
        &self,
        state: &mut super::server::State,
        id: SessionId,
    ) -> Option<super::state::JobId> {
        state.abandon_active_job(id);
        let join = state.release_auto_index(id);
        state.drop_watch_wish(id, None);
        self.release_watches(state, id, true);
        join
    }
}

fn hook_augment(
    handle: &SessionHandle,
    request: &[u8],
    context: &Context,
) -> Result<Reply, c_int> {
    let input = wire::decode_text(request).ok_or(REJECTED)?;
    // SAFETY: the server is live, and returns an owned response or null.
    let response = unsafe {
        CText::new(cbm_hook_augment_process_for(
            handle.mcp.cast(),
            lend(&input),
            lend_optional(context.event.as_deref()),
            lend_optional(context.dialect.as_deref()),
        ))
    };
    response.map_or(Ok(Reply::NONE), Reply::text)
}

struct ParsedRequest(RpcRequest);

impl ParsedRequest {
    fn parse(message: &CStr) -> Option<Self> {
        let mut request = MaybeUninit::<RpcRequest>::zeroed();
        // SAFETY: all-zero is a valid empty request. C fills it, and owns
        // nothing in it when it reports a failure.
        unsafe {
            (cbm_jsonrpc_parse(lend(message), request.as_mut_ptr()) == 0)
                .then(|| Self(request.assume_init()))
        }
    }
}

impl Drop for ParsedRequest {
    fn drop(&mut self) {
        // SAFETY: self owns the parsed strings.
        unsafe { cbm_jsonrpc_request_free(&mut self.0) };
    }
}

/// Replace a response that does not fit one frame with a JSON-RPC error,
/// while the request's id is at hand. The frontend takes an oversized frame
/// for a dead connection and exits, which ends every tool of an MCP host that
/// does not start it again.
fn framable(response: CText, request: Option<&RpcRequest>) -> Option<CText> {
    let length = response.as_c_str().count_bytes();
    if length <= wire::PAYLOAD_MAX {
        return Some(response);
    }
    drop(response);
    let mut error = Object::new();
    error.integer("code", JSONRPC_INTERNAL_ERROR.into());
    error.string(
        "message",
        &format!(
            "response too large: {length} bytes exceeds the {} byte transport \
             limit; narrow the projection, add LIMIT, or paginate",
            wire::PAYLOAD_MAX
        ),
    );
    let error = c_string(error.end());
    let response = RpcResponse {
        id: request.filter(|request| request.has_id).map_or(0, |r| r.id),
        string: request.map_or(ptr::null(), |request| request.string),
        result: ptr::null(),
        error: lend(&error),
        code: JSONRPC_INTERNAL_ERROR,
    };
    // SAFETY: C reads the live response and returns an owned string or null.
    unsafe { CText::new(cbm_jsonrpc_format_response(&response)) }
}

/// The replacement of an oversized reply, for tests. A real one needs an
/// index of about 20,000 nodes.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_framable_response_for_test(
    response: *mut c_char,
    request: *const RpcRequest,
) -> *mut c_char {
    // SAFETY: the test gives up an owned response and lends the request.
    unsafe {
        into_raw(
            CText::new(response)
                .and_then(|response| framable(response, request.as_ref())),
        )
    }
}

pub(super) unsafe extern "C" fn request_cancel(
    context: *mut c_void,
    session: *mut SessionHandle,
    token: u64,
) {
    // SAFETY: the runtime lends its application and an open session.
    let Some((app, handle)) = (unsafe { resolve(context, session) }) else {
        return;
    };
    if token == NO_TOKEN {
        return;
    }
    let mut state = app.lock();
    let Some(session) = state.session(handle.id) else {
        return;
    };
    if session.cancelled
        || (session.request_active && session.active_token != token)
    {
        return;
    }
    session.cancel_token = token;
    if !session.request_active {
        return;
    }
    if let Some(job) = session.active_job {
        state.drop_watch_wish(handle.id, Some(job));
        state.abandon_active_job(handle.id);
    }
    // With the mutex held, this cannot reach a later request that already
    // uses the session again.
    // SAFETY: the open session's server is live.
    unsafe { cbm_mcp_server_cancel_active(handle.mcp.as_ref()) };
}

/// The runtime can keep a session until its request returns. This, and not
/// the later close, is where the session gives up its watches and jobs.
pub(super) unsafe extern "C" fn cancel(
    context: *mut c_void,
    session: *mut SessionHandle,
) {
    // SAFETY: the runtime lends its application and an open session.
    let Some((app, handle)) = (unsafe { resolve(context, session) }) else {
        return;
    };
    let mut state = app.lock();
    let mut newly_cancelled = false;
    if let Some(session) = state.session(handle.id) {
        newly_cancelled = !std::mem::replace(&mut session.cancelled, true);
        if session.request_active {
            session.cancel_token = session.active_token;
        }
    }
    let join = app.detach(&mut state, handle.id);
    if newly_cancelled
        && !state.permanent
        && !state.other_live_session(handle.id)
    {
        // The last session of a temporary daemon. Admit nothing more, and
        // cancel the jobs that no session owns.
        app.stop();
        state.cancel_jobs();
    }
    drop(state);
    // SAFETY: the open session's server is live.
    unsafe { cbm_mcp_server_cancel_active(handle.mcp.as_ref()) };
    app.cancel_join(join);
    app.reap_jobs();
}

pub(super) unsafe extern "C" fn close(
    context: *mut c_void,
    session: *mut SessionHandle,
) {
    // SAFETY: the runtime gives up its open session. No callback of it runs
    // or will run.
    unsafe {
        let Some((app, handle)) = resolve(context, session) else {
            return;
        };
        let mut state = app.lock();
        let join = app.detach(&mut state, handle.id);
        state.sessions.retain(|listed| listed.id != handle.id);
        drop(state);
        app.cancel_join(join);
        app.reap_jobs();
        free(session);
    }
}

/// Whether a live session holds a store open, for tests.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_daemon_application_session_retains_store_for_test(
    session: *const SessionHandle,
) -> bool {
    // SAFETY: the test serializes this with the session's callbacks.
    unsafe {
        session.as_ref().is_some_and(|handle| {
            !cbm_mcp_server_store(handle.mcp.as_ref()).is_null()
        })
    }
}
