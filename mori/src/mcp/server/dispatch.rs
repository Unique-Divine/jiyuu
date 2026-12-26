use super::*;
use crate::compact::owned;
use crate::mcp_methods::{Dispatch, handle_request};
use crate::protocol::{codec, native::*};
use std::time::Instant;

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mem_phase_mark(phase: Text);
    fn cbm_mem_collect();
    fn cbm_graph_mem_evict_expired();
    fn cbm_store_read_batch_end(store: Handle);
    fn cbm_mem_census_log(tag: Text);
    fn cbm_diag_record_query(elapsed: i64, failed: bool);
    fn cbm_log_mcp_request(
        method: Text,
        tool: Text,
        failed: bool,
        duration: i64,
        handler: i64,
        serialization: i64,
        cancelled: bool,
        timeout: bool,
    );
}
fn batch(name: &[u8]) -> bool {
    matches!(
        name,
        b"query_graph"
            | b"trace_path"
            | b"trace_call_path"
            | b"search_graph"
            | b"get_architecture"
            | b"get_graph_schema"
            | b"get_code_snippet"
            | b"get_file_outline"
            | b"compare_graphs"
            | b"check_index_coverage"
    )
}

unsafe fn dispatch(server: Option<&Server>, tool: Text, args: Text) -> Output {
    // SAFETY: The server and arguments are borrowed for a single synchronous handler.
    unsafe {
        let Some(name) = optional(tool) else {
            return cbm_mcp_text_result(c_str(c"missing tool name"), true);
        };
        if let Some(s) = server
            && !mcp_tool_allowed(s.profile.get(), tool)
        {
            let profile = CStr::from_ptr(mcp_tool_profile_name(s.profile.get()));
            let msg = crate::projects::paths::bounded(
                &[
                    b"tool '",
                    name.to_bytes(),
                    b"' is not available in the ",
                    profile.to_bytes(),
                    b" tool profile",
                ],
                256,
            );
            return cbm_mcp_text_result(c_str(&msg), true);
        }
        let server = server
            .map_or(null_mut(), |s| std::ptr::from_ref(s).cast_mut().cast());
        match name.to_bytes() {
            b"check_index_coverage" => {
                crate::index_coverage::cbm_rust_mcp_check_index_coverage(
                    server, args,
                )
            }
            b"compare_graphs" => {
                crate::compare_graphs::cbm_rust_mcp_compare_graphs(server, args)
            }
            b"delete_project" => {
                crate::delete_project::cbm_rust_mcp_delete_project(server, args)
            }
            b"detect_changes" => {
                crate::detect_changes::handler::cbm_rust_mcp_detect_changes(
                    server, args,
                )
            }
            b"get_architecture" => {
                crate::architecture::cbm_rust_mcp_get_architecture(server, args)
            }
            b"get_code_snippet" => {
                crate::snippet_window::request::cbm_rust_mcp_get_code_snippet(
                    server, args,
                )
            }
            b"get_file_outline" => {
                crate::file_outline::request::cbm_rust_mcp_get_file_outline(
                    server, args,
                )
            }
            b"get_graph_schema" => {
                crate::graph_queries::cbm_rust_mcp_get_graph_schema(server, args)
            }
            b"index_repository" => {
                crate::index_repository::cbm_rust_mcp_index_repository(
                    server, args,
                )
            }
            b"index_status" => {
                crate::project_response::index_status::cbm_rust_mcp_index_status(
                    server, args,
                )
            }
            b"ingest_traces" => {
                crate::ingest_trace::cbm_rust_mcp_ingest_traces(server, args)
            }
            b"list_projects" => {
                cbm_log(
                    0,
                    c_str(c"list_projects.dispatch"),
                    c_str(c"implementation"),
                    c_str(c"rust"),
                    null::<c_char>(),
                );
                crate::project_listing::native::cbm_rust_mcp_list_projects(
                    server, args,
                )
            }
            b"manage_adr" => {
                crate::manage_adr::cbm_rust_mcp_manage_adr(server, args)
            }
            b"query_graph" => {
                crate::graph_queries::cbm_rust_mcp_query_graph(server, args)
            }
            b"search_code" => {
                crate::search_code_request::cbm_rust_mcp_search_code(
                    server, args,
                )
            }
            b"search_graph" => {
                crate::graph_queries::cbm_rust_mcp_search_graph(server, args)
            }
            b"trace_path" | b"trace_call_path" => {
                crate::trace_tools::cbm_rust_mcp_trace_path(server, args)
            }
            _ => {
                let msg = crate::projects::paths::bounded(
                    &[b"unknown tool: ", name.to_bytes()],
                    256,
                );
                cbm_mcp_text_result(c_str(&msg), true)
            }
        }
    }
}
fn release(server: Option<&Server>) {
    if let Some(s) = server
        && !s.store.get().is_null()
    {
        // SAFETY: Only file-backed handles owned by this session are released.
        unsafe {
            if !cbm_store_db_path(s.store.get()).is_null() {
                s.close();
                cbm_mem_collect();
            }
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_handle_tool(
    server: Option<&Server>,
    tool: Text,
    args: Text,
) -> Output {
    // SAFETY: The handler borrows all inputs until the read batch ends. Logging uses static labels.
    unsafe {
        cbm_mem_phase_mark(c_str(c"request.scope_begin"));
        if server.is_some_and(|s| !s.scope.begin()) {
            release(server);
            cbm_mem_phase_mark(c_str(c"idle"));
            return cbm_mcp_text_result(
                c_str(c"request cancellation scope unavailable"),
                true,
            );
        }
        cbm_mem_phase_mark(c_str(c"request.dispatch_tool"));
        if let Some(s) = server {
            s.batch
                .set(optional(tool).is_some_and(|n| batch(n.to_bytes())));
        }
        let reply = dispatch(server, tool, args);
        if let Some(s) = server {
            s.batch.set(false);
            cbm_store_read_batch_end(s.store.get());
        }
        cbm_mem_phase_mark(c_str(c"request.scope_end"));
        if let Some(s) = server {
            s.scope.end();
        }
        cbm_mem_phase_mark(c_str(c"request.release_store"));
        release(server);
        cbm_graph_mem_evict_expired();
        cbm_mem_phase_mark(c_str(c"idle"));
        cbm_mem_census_log(c_str(c"mcp.request"));
        reply
    }
}

struct Call<'a> {
    server: &'a Server,
    line: &'a CStr,
    request: codec::Request,
    method: CString,
    params: Option<CString>,
    started: Instant,
    handler: i64,
    tool: Owned,
    result: Owned,
    error: Owned,
    failed: bool,
    timeout: bool,
    cancelled: bool,
}
fn elapsed(start: Instant, end: Instant) -> i64 {
    end.duration_since(start).as_micros() as i64
}
impl Call<'_> {
    fn tool(&mut self) {
        let mut args = Owned(null_mut());
        let s = self.server;
        // SAFETY: Decoding initializes two disjoint malloc-owned output slots. Dispatch only borrows them.
        unsafe {
            mcp_decode_tool_call(
                ptr(self.params.as_deref()),
                &mut self.tool.0,
                &mut args.0,
            );
            let active = || s.active.lock().unwrap_or_else(|e| e.into_inner());
            *active() = (
                self.request.id,
                self.request
                    .string
                    .as_deref()
                    .and_then(|s| CString::new(s).ok()),
            );
            let start = Instant::now();
            self.result =
                Owned(cbm_mcp_handle_tool(Some(s), self.tool.0, args.0));
            *active() = (-1, None);
            let end = Instant::now();
            let raw = optional(self.result.0).unwrap_or(c"").to_bytes();
            let contains = |s: &[u8]| raw.windows(s.len()).any(|w| w == s);
            self.failed = contains(br#""isError":true"#);
            self.timeout = contains(br#""code":"request_timeout""#);
            self.cancelled = s.scope.cancelled();
            self.handler = elapsed(self.started, end);
            cbm_diag_record_query(elapsed(start, end), self.failed);
        }
    }
}
impl Dispatch for Call<'_> {
    type Reply = Output;
    fn parse(&mut self) -> Option<(CString, Option<i64>)> {
        self.request = codec::request(self.line.to_bytes())?;
        self.method = CString::new(self.request.method.as_bytes()).ok()?;
        self.params = self
            .request
            .params
            .take()
            .and_then(|p| CString::new(p).ok());
        Some((
            self.method.clone(),
            self.request.has_id.then_some(self.request.id),
        ))
    }
    fn error(&mut self, id: i64, code: i32, message: &CStr) -> Output {
        // SAFETY: Message storage lives through serialization.
        unsafe { cbm_jsonrpc_format_error(id, code, c_str(message)) }
    }
    fn begin(&mut self) -> bool {
        self.server.scope.begin()
    }
    fn timer(&mut self) {
        self.started = Instant::now();
    }
    fn method(&mut self, method: &CStr) {
        let params = ptr(self.params.as_deref());
        let s = self.server;
        // SAFETY: Parameters are borrowed by the codec. Each allocated reply has one owner.
        unsafe {
            self.result = Owned(match method.to_bytes() {
                b"initialize" => {
                    let reply = cbm_mcp_initialize_response_for_profile(
                        params,
                        s.profile.get(),
                    );
                    s.detect();
                    reply
                }
                b"ping" => owned(b"{}"),
                b"resources/list" => owned(br#"{"resources":[]}"#),
                b"resources/templates/list" => {
                    owned(br#"{"resourceTemplates":[]}"#)
                }
                b"prompts/list" => cbm_mcp_prompts_list(),
                b"prompts/get" => cbm_mcp_prompt_get(params, &mut self.error.0),
                b"tools/list" => {
                    cbm_mcp_tools_list_page(s.profile.get(), params)
                }
                b"tools/call" => {
                    self.tool();
                    return;
                }
                _ => return,
            });
        }
    }
    fn cancel(&mut self) {
        let s = self.server;
        let active = s.active.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: The active string is stable under its lock.
        unsafe {
            if cbm_mcp_cancel_request_matches(
                ptr(self.params.as_deref()),
                active.0,
                ptr(active.1.as_deref()),
            ) && s.scope.cancel()
            {
                cbm_log(
                    1,
                    c_str(c"mcp.cancelled"),
                    c_str(c"match"),
                    c_str(c"true"),
                    null::<c_char>(),
                );
            }
        }
    }
    fn trace(&mut self) {
        // SAFETY: Method storage and static labels live through the log call.
        unsafe {
            cbm_log(
                0,
                c_str(c"mcp.dispatch"),
                c_str(c"backend"),
                c_str(c"rust"),
                c_str(c"method"),
                c_str(&self.method),
                c_str(c"has_id"),
                c_str(if self.request.has_id {
                    c"true"
                } else {
                    c"false"
                }),
                null::<c_char>(),
            );
        }
    }
    fn finish(&mut self, error: Option<&CStr>, unexpected: bool) -> Output {
        let start = Instant::now();
        // SAFETY: Result fields are held by this request through serialization and diagnostics.
        unsafe {
            let response = codec::response(
                self.request.id,
                self.request.string.as_deref().map(str::as_bytes),
                error.or_else(|| optional(self.error.0)).map(CStr::to_bytes),
                optional(self.result.0).map(CStr::to_bytes),
            )
            .map_or(null_mut(), |data| owned(&data));
            let end = Instant::now();
            let failed = self.failed
                || !self.error.0.is_null()
                || unexpected
                || (error.is_none() && response.is_null());
            let handler = if self.tool.0.is_null() {
                elapsed(self.started, start)
            } else {
                self.handler
            };
            cbm_log_mcp_request(
                c_str(&self.method),
                self.tool.0,
                failed,
                elapsed(self.started, end),
                handler,
                elapsed(start, end),
                self.cancelled,
                self.timeout,
            );
            response
        }
    }
    fn end(&mut self) {
        self.server.scope.end();
    }
    fn free(&mut self) {}
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_server_handle(
    server: &Server,
    line: Text,
) -> Output {
    // SAFETY: The input frame lives through the synchronous request.
    let line = unsafe { optional(line) }.unwrap_or(c"");
    let mut call = Call {
        server,
        line,
        request: codec::Request::default(),
        method: CString::default(),
        params: None,
        started: Instant::now(),
        handler: 0,
        tool: Owned(null_mut()),
        result: Owned(null_mut()),
        error: Owned(null_mut()),
        failed: false,
        timeout: false,
        cancelled: false,
    };
    handle_request(&mut call).unwrap_or(null_mut())
}
