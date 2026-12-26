//! The server borrows request strings and takes malloc-owned responses.
//! Registry metadata is static and never released by the caller.
use super::*;
use crate::compact::owned;
use crate::ffi_output::{c_str, written};
use crate::request::optional;
use std::ffi::{c_char, c_int};
use std::ptr::{null, null_mut};

type Text = *const c_char;
type Output = *mut c_char;

unsafe extern "C" {
    fn cbm_log(level: i32, event: Text, ...);
    fn cbm_cli_get_version() -> Text;
}

fn output(data: Option<Vec<u8>>) -> Output {
    data.as_deref().map_or(null_mut(), owned)
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct Request {
    pub(crate) version: Text,
    pub(crate) method: Text,
    pub(crate) id: i64,
    pub(crate) string: Text,
    pub(crate) has_id: bool,
    pub(crate) params: Text,
}
#[repr(C)]
pub(crate) struct Response {
    pub(crate) id: i64,
    pub(crate) string: Text,
    pub(crate) result: Text,
    pub(crate) error: Text,
    pub(crate) code: c_int,
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_jsonrpc_parse(
    line: Text,
    out: *mut Request,
) -> i32 {
    // SAFETY: The caller lends a terminated line and an output record.
    unsafe {
        let req = optional(line).and_then(|s| codec::request(s.to_bytes()));
        let status = if req.is_some() { 0 } else { -1 };
        out.write(req.map_or_else(
            || Request {
                id: -1,
                ..Request::default()
            },
            |req| {
                Request {
                    version: owned(req.version.as_bytes()),
                    method: owned(req.method.as_bytes()),
                    id: req.id,
                    string: req
                        .string
                        .as_deref()
                        .map_or(null_mut(), |s| owned(s.as_bytes())),
                    has_id: req.has_id,
                    params: output(req.params),
                }
            },
        ));
        written(out, 1);
        status
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_jsonrpc_request_free(req: *mut Request) {
    // SAFETY: Parsing allocated each string separately with malloc.
    unsafe {
        if let Some(req) = req.as_mut() {
            for p in [req.version, req.method, req.string, req.params] {
                libc::free(p.cast_mut().cast());
            }
            *req = Request::default();
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_jsonrpc_format_response(
    resp: &Response,
) -> Output {
    // SAFETY: Response fields are null or borrowed terminated strings.
    unsafe {
        output(codec::response(
            resp.id,
            optional(resp.string).map(CStr::to_bytes),
            optional(resp.error).map(CStr::to_bytes),
            optional(resp.result).map(CStr::to_bytes),
        ))
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_jsonrpc_format_error(
    id: i64,
    code: c_int,
    message: Text,
) -> Output {
    // SAFETY: The message is borrowed until this call returns.
    let message = unsafe { optional(message) }.unwrap_or(c"");
    output(codec::response(
        id,
        None,
        Some(&codec::error(code, message.to_bytes())),
        None,
    ))
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_text_result(
    payload: Text,
    failed: bool,
) -> Output {
    // SAFETY: The payload is null or a terminated byte string.
    let payload = unsafe { optional(payload) }.unwrap_or(c"");
    output(codec::result(payload.to_bytes(), failed))
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_tool_result_add_notice(
    result: Output,
    notice: Text,
) -> Output {
    // SAFETY: The caller transfers the result and lends the notice.
    let (Some(raw), Some(note)) =
        (unsafe { (optional(result), optional(notice)) })
    else {
        return result;
    };
    if note.is_empty() {
        return result;
    }
    let new = output(codec::notice(raw.to_bytes(), note.to_bytes()));
    if new.is_null() {
        return result;
    }
    // SAFETY: The replacement succeeded and the original is no longer borrowed.
    unsafe {
        libc::free(result.cast());
    }
    new
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_cancel_request_matches(
    params: Text,
    id: i64,
    string: Text,
) -> bool {
    // SAFETY: Both strings are borrowed for the synchronous comparison.
    let (params, string) = unsafe { (optional(params), optional(string)) };
    codec::with_json(params.unwrap_or(c"").to_bytes(), |root| {
        let request = root.as_ref().and_then(|r| r.get("requestId"));
        match string {
            Some(s) => request
                .and_then(text)
                .is_some_and(|v| v.as_bytes() == s.to_bytes()),
            None => {
                request
                    .and_then(Value::integer)
                    .map(|n| i64::from(n as i32))
                    == Some(id)
            }
        }
    })
    .unwrap_or(false)
}

#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_tool_count() -> i32 {
    TOOLS.len() as i32
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_tool_name(index: i32) -> Text {
    TOOLS
        .get(index as usize)
        .map_or(null(), |tool| c_str(tool.name))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_tool_input_schema(name: Text) -> Text {
    // SAFETY: The name is borrowed only for lookup.
    unsafe { optional(name) }
        .and_then(lookup)
        .map_or(null(), |tool| c_str(tool.schema))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_tool_description(name: Text) -> Text {
    // SAFETY: The name is borrowed only for lookup.
    unsafe { optional(name) }
        .and_then(lookup)
        .map_or(null(), |tool| c_str(tool.description))
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_tools_help_list() -> Output {
    owned(help().as_bytes())
}
#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_tools_list() -> Output {
    output(page(0, None))
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_tools_list_page(
    profile: i32,
    params: Text,
) -> Output {
    // SAFETY: Parameters live through serialization.
    let raw = unsafe { optional(params) }.unwrap_or(c"");
    output(
        codec::with_json(raw.to_bytes(), |v| page(profile, v.as_ref()))
            .flatten(),
    )
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_initialize_response_for_profile(
    params: Text,
    profile: i32,
) -> Output {
    // SAFETY: The CLI version has static storage. Parameters are borrowed for this call.
    let (raw, version) = unsafe {
        (
            optional(params).unwrap_or(c""),
            optional(cbm_cli_get_version()).unwrap_or(c""),
        )
    };
    output(
        codec::with_json(raw.to_bytes(), |v| {
            initialize(profile, v.as_ref(), &version.to_string_lossy())
        })
        .flatten(),
    )
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_initialize_response(params: Text) -> Output {
    // SAFETY: The same parameter contract applies to every profile.
    unsafe { cbm_mcp_initialize_response_for_profile(params, 0) }
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_mcp_prompts_list() -> Output {
    owned(prompts::LIST.as_bytes())
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_prompt_get(
    params: Text,
    error: *mut Output,
) -> Output {
    // SAFETY: The server lends the parameters and a writable error slot.
    unsafe {
        let raw = optional(params).unwrap_or(c"");
        let reply =
            codec::with_json(raw.to_bytes(), |v| prompts::get(v.as_ref()));
        let (result, err) = match reply {
            Some(Ok(bytes)) => (owned(&bytes), null_mut()),
            Some(Err(s)) => {
                (null_mut(), owned(&codec::error(-32602, s.as_bytes())))
            }
            None => {
                (null_mut(), owned(&codec::error(-32603, b"Internal error")))
            }
        };
        error.write(err);
        written(error, 1);
        result
    }
}

#[unsafe(no_mangle)]
extern "C" fn cbm_mcp_tool_profile_allows_http(profile: i32) -> bool {
    profile == 0
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mcp_tool_allowed(
    profile: i32,
    name: Text,
) -> bool {
    // SAFETY: The name is borrowed during lookup.
    unsafe { optional(name) }.is_some_and(|n| {
        profile == 0 || lookup(n).is_some_and(|t| t.allowed(profile))
    })
}
#[unsafe(no_mangle)]
pub(crate) extern "C" fn mcp_tool_profile_name(profile: i32) -> Text {
    c_str(if profile == 2 { c"scout" } else { c"analysis" })
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_parse_tool_profile_args(
    argc: i32,
    argv: *const Text,
    out: *mut i32,
) -> i32 {
    if argc < 0 || argv.is_null() || out.is_null() {
        return -1;
    }
    // SAFETY: The CLI lends argc pointers and a writable profile.
    unsafe {
        let mut args = std::slice::from_raw_parts(argv, argc as usize)
            .iter()
            .skip(1);
        *out = 0;
        written(out, 1);
        while let Some(arg) = args.next() {
            let Some(arg) = optional(*arg) else {
                return -1;
            };
            let name = if arg == c"--tool-profile" {
                let Some(value) = args.next().and_then(|p| optional(*p)) else {
                    return -1;
                };
                value.to_bytes()
            } else if let Some(value) =
                arg.to_bytes().strip_prefix(b"--tool-profile=")
            {
                value
            } else {
                continue;
            };
            *out = match name {
                b"analysis" => 1,
                b"scout" => 2,
                _ => return -1,
            };
        }
    }
    0
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_get_tool_name(params: Text) -> Output {
    // SAFETY: The caller lends the JSON for this read.
    let raw = unsafe { optional(params) }.unwrap_or(c"");
    output(
        codec::with_json(raw.to_bytes(), |doc| {
            Some(text(doc?.get("name")?)?.as_bytes().to_vec())
        })
        .flatten(),
    )
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_get_arguments(params: Text) -> Output {
    // SAFETY: The caller lends the JSON for this read.
    let raw = unsafe { optional(params) }.unwrap_or(c"");
    output(
        codec::with_json(raw.to_bytes(), |doc| {
            Some(
                doc?.get("arguments")
                    .map_or_else(|| b"{}".to_vec(), codec::bytes),
            )
        })
        .flatten(),
    )
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mcp_decode_tool_call(
    params: Text,
    name: *mut Output,
    args: *mut Output,
) {
    // SAFETY: The server supplies two disjoint output pointers and validated parameters.
    unsafe {
        let raw = optional(params).unwrap_or(c"");
        cbm_log(
            0,
            c_str(c"mcp.tools_call.decode"),
            c_str(c"backend"),
            c_str(c"rust"),
            null::<c_char>(),
        );
        if let Some(call) = raw
            .to_str()
            .ok()
            .and_then(|s| decoder::decode_tool_call(s).ok())
        {
            *name = call.name.as_deref().map_or(null_mut(), |s| {
                owned(s.split('\0').next().unwrap_or_default().as_bytes())
            });
            *args = owned(call.arguments.map_or("{}", |v| v.get()).as_bytes());
        } else {
            *name = cbm_mcp_get_tool_name(params);
            *args = cbm_mcp_get_arguments(params);
        }
        written(name, 1);
        written(args, 1);
    }
}

unsafe fn argument<T>(
    params: Text,
    key: Text,
    read: impl FnOnce(&crate::request::Arguments<'_>, &str) -> Option<T>,
) -> Option<T> {
    // SAFETY: The caller lends a terminated argument object and key.
    let (raw, key) =
        unsafe { (optional(params)?, optional(key)?.to_str().ok()?) };
    read(&crate::request::Arguments::parse(raw).ok()?, key)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_mcp_get_string_arg(
    params: Text,
    key: Text,
) -> Output {
    // SAFETY: The caller lends the parameter object and key.
    unsafe { argument(params, key, |args, key| args.string(key)) }
        .map_or(null_mut(), |s| owned(s.as_bytes()))
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_get_int_arg(
    params: Text,
    key: Text,
    default: i32,
) -> i32 {
    // SAFETY: The caller lends the parameter object and key.
    unsafe { argument(params, key, |args, key| Some(args.int(key, default))) }
        .unwrap_or(default)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_get_bool_arg(params: Text, key: Text) -> bool {
    // SAFETY: The caller lends the parameter object and key.
    unsafe { argument(params, key, |args, key| Some(args.flag(key))) }
        .unwrap_or(false)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_wants_json(params: Text) -> bool {
    // SAFETY: The format key is static and parameters are borrowed.
    unsafe {
        argument(params, c"format".as_ptr(), |args, key| {
            Some(args.string(key).as_deref() == Some(c"json"))
        })
    }
    .unwrap_or(false)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_mcp_result_from_json(
    params: Text,
    body: Text,
) -> Output {
    // SAFETY: The caller keeps both strings live through rendering.
    let (json, wants_json) =
        unsafe { (optional(body), cbm_mcp_wants_json(params)) };
    let Some(body) = json else {
        return output(codec::result(b"out of memory", true));
    };
    if wants_json {
        return output(codec::result(body.to_bytes(), false));
    }
    match crate::compact::tree(body.to_bytes()) {
        Some(tree) => output(codec::result(tree.as_bytes(), false)),
        None => output(codec::result(b"failed to render compact output", true)),
    }
}
