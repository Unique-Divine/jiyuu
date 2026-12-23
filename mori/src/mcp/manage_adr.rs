//! Tool manage_adr: read and write a project's architecture decision record.
//!
//! The record lives in its own database beside the graph, which the UI uses
//! too, so a reindex does not disturb it. Older versions kept it in the file
//! `.codebase-memory/adr.md` of the checkout.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

use serde::Serialize;

use crate::ffi_output::{c_str, rows};
use crate::project_response::text;
use crate::request::project::read_file;
use crate::request::{
    Arguments, Reply, Request, Store, native, optional, serve, string, to_json,
};

const OK: c_int = 0;
const ERROR: c_int = -1;
/// Sections that one record holds (PROPS_MAX in store.h).
const MAX_SECTIONS: usize = 16;
const MAX_SECTION_HEADING: usize = 1023;
const SECTION_ERROR_CAPACITY: usize = 256;

const EMPTY_HINT: &str = "No ADR yet. Create one with manage_adr(mode='update', content='## PURPOSE\\n...\\n\\n## STACK\\n...\\n\\n## ARCHITECTURE\\n...\\n\\n## PATTERNS\\n...\\n\\n## TRADEOFFS\\n...\\n\\n## PHILOSOPHY\\n...'). For guided creation: explore the codebase with get_architecture, then draft and store. Sections: PURPOSE, STACK, ARCHITECTURE, PATTERNS, TRADEOFFS, PHILOSOPHY.";

enum Mode {
    Outline,
    Get,
    Sections,
    Update(CString),
    SetSections(Vec<(CString, CString)>),
}

impl Mode {
    fn decode(arguments: &Arguments<'_>) -> Result<Self, Reply> {
        let mode = arguments.string("mode");
        let content = arguments.string("content");
        let mode = match mode.as_deref().unwrap_or(c"outline").to_bytes() {
            b"outline" => Self::Outline,
            b"get" => Self::Get,
            b"sections" => Self::Sections,
            b"update" | b"store" => Self::Update(content.ok_or_else(|| {
                Reply::error(c"content is required for update")
            })?),
            b"set_sections" => Self::SetSections(Vec::new()),
            _ => {
                return Err(Reply::error(
                    c"invalid mode: use outline, get, sections, set_sections, or update",
                ));
            }
        };
        // This was once an advertised argument that nothing read, so an old
        // client would replace the whole record where it meant one section.
        if arguments.get("sections").is_some() {
            return Err(Reply::error(
                c"{\"status\":\"invalid_arguments\",\"error\":\"The sections argument is not an update primitive and has been removed. No ADR write was performed.\"}",
            ));
        }
        match mode {
            Self::SetSections(_) => section_updates(arguments)
                .map(Self::SetSections)
                .map_err(|(status, error)| {
                    Reply::error(&json(&Failure {
                        status,
                        error: text(&error),
                    }))
                }),
            mode => Ok(mode),
        }
    }

    /// A write takes the project lease and a writable store.
    fn writes(&self) -> bool {
        matches!(self, Self::Update(_) | Self::SetSections(_))
    }
}

#[derive(Serialize)]
struct Failure {
    status: &'static str,
    error: String,
}

fn json(body: &impl Serialize) -> CString {
    to_json(body).expect("the reply has only strings and numbers")
}

type Updates = Vec<(CString, CString)>;

fn section_updates(
    arguments: &Arguments<'_>,
) -> Result<Updates, (&'static str, CString)> {
    let refuse =
        |status, error: &CStr| Err::<Updates, _>((status, error.to_owned()));
    let Some(updates) = arguments.get("section_updates") else {
        return refuse(
            "missing_section_updates",
            c"mode='set_sections' requires 'section_updates', an object mapping section name to its new body. No ADR write was performed.",
        );
    };
    let updates: Arguments<'_> =
        serde_json::from_str(updates.get()).unwrap_or_default();
    let mut sections = Updates::new();
    for (name, body) in updates.members() {
        let name = native(name);
        if name.is_empty() {
            return refuse(
                "invalid_section_updates",
                c"'section_updates' keys must be non-empty section names. No ADR write was performed.",
            );
        }
        let Some(body) = string(body) else {
            return refuse(
                "invalid_section_updates",
                c"'section_updates' values must be strings (the new body for that section). No ADR write was performed.",
            );
        };
        let body = native(&body);
        if body.is_empty() {
            return refuse(
                "empty_section_content",
                c"'section_updates' values must be non-empty; use mode='update' to remove a section. No ADR write was performed.",
            );
        }
        if sections.len() == MAX_SECTIONS {
            return refuse(
                "too_many_sections",
                c"'section_updates' carries more entries than an ADR can hold. No ADR write was performed.",
            );
        }
        sections.push((name, body));
    }
    if sections.is_empty() {
        return refuse(
            "invalid_section_updates",
            c"'section_updates' must be a non-empty object mapping section name to its new body. No ADR write was performed.",
        );
    }

    // A name that does not survive a "## NAME" line would be appended again by
    // every retry of the same write.
    let names: Vec<_> = sections.iter().map(|(name, _)| c_str(name)).collect();
    rows(&names);
    let mut error = [0; SECTION_ERROR_CAPACITY];
    // SAFETY: C reads the live names and terminates the error in its array.
    let error = unsafe {
        let status = cbm_adr_validate_section_keys(
            names.as_ptr(),
            names.len() as c_int,
            error.as_mut_ptr(),
            error.len() as c_int,
        );
        (status != OK).then(|| CStr::from_ptr(error.as_ptr()).to_owned())
    };
    match error {
        Some(error) => Err(("invalid_section_name", error)),
        None => Ok(sections),
    }
}

/// `cbm_adr_t`.
#[repr(C)]
struct NativeAdr {
    project: *const c_char,
    content: *const c_char,
    created_at: *const c_char,
    updated_at: *const c_char,
}

impl NativeAdr {
    /// Take the content of a record that `read` fills.
    fn take(read: impl FnOnce(*mut Self) -> c_int) -> Result<CString, c_int> {
        let mut adr = Self {
            project: ptr::null(),
            content: ptr::null(),
            created_at: ptr::null(),
            updated_at: ptr::null(),
        };
        let status = read(crate::ffi_output::lend_mut(&mut adr));
        if status != OK {
            return Err(status);
        }
        // SAFETY: A successful read fills the record, released here.
        unsafe {
            let content = optional(adr.content).unwrap_or(c"").to_owned();
            cbm_store_adr_free(&mut adr);
            Ok(content)
        }
    }
}

fn stored(store: &Store<'_>, project: &CStr) -> Option<CString> {
    // SAFETY: The store is live, and C fills the record it is lent.
    NativeAdr::take(|adr| unsafe {
        cbm_store_adr_get(store.as_ptr(), c_str(project), adr)
    })
    .ok()
}

fn replace(store: &Store<'_>, project: &CStr, content: &CStr) -> bool {
    // SAFETY: The store is live, and C copies the terminated content.
    unsafe {
        cbm_store_adr_store(store.as_ptr(), c_str(project), c_str(content)) == OK
    }
}

/// The record in the checkout, where older versions kept it.
fn legacy_file(store: &Store<'_>, project: &CStr) -> Option<CString> {
    // SAFETY: C returns an owned root path, released here, or NULL.
    let mut path = unsafe {
        let root =
            cbm_mcp_project_root_from_store(store.as_ptr(), c_str(project));
        let path = optional(root).map(|root| root.to_bytes().to_vec());
        libc::free(root.cast());
        path?
    };
    path.extend(b"/.codebase-memory/adr.md");
    let path = CString::new(path).expect("a C string has no NUL");
    let mut content = Vec::new();
    if !read_file(&path, c"r", |chunk| content.extend_from_slice(chunk)) {
        return None;
    }
    content.truncate(
        content
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(content.len()),
    );
    (!content.is_empty())
        .then(|| CString::new(content).expect("truncated at NUL"))
}

/// Move a legacy record into the store, unless that has to wait.
///
/// The server's cached store is closed when this returns `Some`.
fn migrate<'a>(
    request: &Request<'a>,
    project: &CStr,
    mut store: Store<'a>,
    legacy: &CStr,
) -> Option<CString> {
    let _lease = request.try_lease(project)?;
    if request.cancelled() {
        return None;
    }
    // An index may have published before the lease was granted, so trust only
    // what is there now. An in-memory store has no publication.
    if store.has_file() {
        drop(store);
        request.forget_cached_store();
        store = request.recover(project, true).ok()?;
    }
    // Declared after the lease, so it closes first.
    let writer = request.writer(store)?;
    stored(&writer, project).or_else(|| {
        replace(&writer, project, legacy)
            .then(|| stored(&writer, project))
            .flatten()
    })
}

#[derive(Serialize)]
struct Updated {
    status: &'static str,
    semantics: &'static str,
}

#[derive(Serialize)]
struct SectionsUpdated {
    status: &'static str,
    semantics: &'static str,
    sections_written: usize,
    content_length: usize,
}

#[derive(Serialize)]
struct WriteError {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn write_error(error: Option<String>) -> Reply {
    Reply::error(&json(&WriteError {
        status: "write_error",
        error,
    }))
}

fn set_sections(
    store: &Store<'_>,
    project: &CStr,
    updates: &[(CString, CString)],
) -> Reply {
    // The store only updates a record that exists. A legacy file is the
    // record: starting empty would discard what the user still has on disk.
    let mut seeded = false;
    let present = stored(store, project).is_some() || {
        let legacy = legacy_file(store, project);
        seeded = legacy.is_none();
        replace(store, project, legacy.as_deref().unwrap_or(c""))
    };
    let names: Vec<_> = updates.iter().map(|(name, _)| c_str(name)).collect();
    let bodies: Vec<_> = updates.iter().map(|(_, body)| c_str(body)).collect();
    rows(&names);
    rows(&bodies);
    let updated = if present {
        // SAFETY: The store is live, C reads both arrays and fills the record.
        NativeAdr::take(|adr| unsafe {
            cbm_store_adr_update_sections(
                store.as_ptr(),
                c_str(project),
                names.as_ptr(),
                bodies.as_ptr(),
                updates.len() as c_int,
                adr,
            )
        })
    } else {
        Err(ERROR)
    };
    if let Ok(content) = updated {
        return Reply::text(&json(&SectionsUpdated {
            status: "sections_updated",
            semantics: "named_sections_replaced_rest_preserved",
            sections_written: updates.len(),
            content_length: content.count_bytes(),
        }));
    }
    // A refused write must not leave a blank record behind.
    if present && seeded {
        // SAFETY: The store is live.
        unsafe { cbm_store_adr_delete(store.as_ptr(), c_str(project)) };
    }
    // SAFETY: The store owns the message, which is copied here.
    let error = unsafe { optional(cbm_store_error(store.as_ptr())) };
    write_error(error.filter(|error| !error.is_empty()).map(text))
}

/// `cbm_adr_heading_t`.
#[repr(C)]
struct NativeHeading {
    name: *const c_char,
    name_len: c_int,
    heading_start: usize,
    body_start: usize,
    body_end: usize,
}

unsafe extern "C" fn add_section(
    context: *mut c_void,
    heading: *const NativeHeading,
) {
    // SAFETY: The scan lends one live heading and the list it was given.
    unsafe {
        let name = std::slice::from_raw_parts(
            (*heading).name.cast::<u8>(),
            (*heading).name_len as usize,
        );
        let mut line = [b"## ", name].concat();
        line.truncate(MAX_SECTION_HEADING);
        (*context.cast::<Vec<String>>()).push(byte_text(line));
    }
}

fn byte_text(bytes: Vec<u8>) -> String {
    text(&CString::new(bytes).expect("a C string has no NUL"))
}

#[derive(Serialize)]
struct SectionList {
    #[serde(skip_serializing_if = "Option::is_none")]
    sections_status: Option<&'static str>,
    sections: Vec<String>,
}

/// The headings that `set_sections` can write, from the same scan.
fn section_list(content: Option<&CStr>) -> SectionList {
    let mut sections: Vec<String> = Vec::new();
    // SAFETY: The scan reads the content and calls back with the list.
    let complete = content.is_none_or(|content| unsafe {
        cbm_adr_scan_headings(
            c_str(content),
            add_section,
            (&raw mut sections).cast(),
        ) == OK
    });
    SectionList {
        sections_status: (!complete).then_some("unterminated_code_fence"),
        sections,
    }
}

fn lines(content: &CStr) -> impl Iterator<Item = &[u8]> {
    let content = content.to_bytes();
    content
        .strip_suffix(b"\n")
        .unwrap_or(content)
        .split(|&byte| byte == b'\n')
        .take(if content.is_empty() { 0 } else { usize::MAX })
}

#[derive(Serialize)]
struct Heading {
    index: usize,
    heading: String,
    level: usize,
    start_line: usize,
    end_line: usize,
}

#[derive(Serialize)]
struct Outline {
    mode: &'static str,
    headings: Vec<Heading>,
    total_lines: usize,
    sections_total: usize,
    sections_returned: usize,
    sections_has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_section_offset: Option<usize>,
    full_content_available: bool,
}

/// The level of a Markdown heading line.
fn heading_level(line: &[u8]) -> Option<usize> {
    let level = line.iter().take_while(|&&byte| byte == b'#').count();
    ((1..=6).contains(&level) && line.get(level) == Some(&b' ')).then_some(level)
}

fn outline(content: Option<&CStr>, offset: usize, limit: usize) -> Outline {
    let text = content.unwrap_or(c"");
    let total_lines = lines(text).count();
    let found: Vec<_> = lines(text)
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .enumerate()
        .filter_map(|(index, line)| {
            heading_level(line).map(|level| (index + 1, level, line))
        })
        .collect();
    let headings: Vec<_> = found
        .iter()
        .enumerate()
        .skip(offset)
        .take(limit)
        .map(|(index, &(start_line, level, line))| Heading {
            index,
            heading: byte_text(line.to_vec()),
            level,
            start_line,
            end_line: found
                .get(index + 1)
                .map_or(total_lines, |&(next, ..)| next - 1),
        })
        .collect();
    let end = offset.min(found.len()) + headings.len();
    Outline {
        mode: "outline",
        total_lines,
        sections_total: found.len(),
        sections_returned: headings.len(),
        sections_has_more: end < found.len(),
        next_section_offset: (end < found.len()).then_some(end),
        full_content_available: content.is_some(),
        headings,
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum Document {
    Found {
        content: String,
        total_lines: usize,
        content_complete: bool,
    },
    Missing {
        content: &'static str,
        status: &'static str,
        adr_hint: &'static str,
    },
}

fn manage(request: &Request<'_>) -> Result<Reply, Reply> {
    let arguments = Arguments::parse(request.arguments).unwrap_or_default();
    let mode = Mode::decode(&arguments)?;

    let project = &*request.required_project()?;

    if mode.writes() {
        // Declared before the stores, so that they close before it ends.
        let _lease = request.active_lease(project)?;
        let store = request.recovered_store(project, true)?;
        let store = request
            .writer(store)
            .ok_or_else(|| Reply::error(c"failed to open writable ADR store"))?;
        return Ok(match &mode {
            Mode::SetSections(updates) => set_sections(&store, project, updates),
            Mode::Update(content) if replace(&store, project, content) => {
                Reply::text(&json(&Updated {
                    status: "updated",
                    semantics: "whole_document_replaced",
                }))
            }
            _ => write_error(None),
        });
    }

    let store = request.recovered_store(project, false)?;
    let content = stored(&store, project).or_else(|| {
        let legacy = legacy_file(&store, project)?;
        // A read does not wait for the lease: it answers from the file.
        migrate(request, project, store, &legacy).or(Some(legacy))
    });
    let content = content.as_deref();
    Ok(match mode {
        Mode::Sections => Reply::text(&json(&section_list(content))),
        Mode::Outline => request.formatted(&outline(
            content,
            arguments.int("section_offset", 0).max(0) as usize,
            arguments.int("section_limit", 50).clamp(1, 500) as usize,
        )),
        _ => request.formatted(&match content {
            Some(content) => Document::Found {
                content: text(content),
                total_lines: lines(content).count(),
                content_complete: true,
            },
            None => Document::Missing {
                content: "",
                status: "no_adr",
                adr_hint: EMPTY_HINT,
            },
        }),
    })
}

/// # Safety
/// The dispatcher passes its live server and a terminated argument string.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_mcp_manage_adr(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The dispatcher keeps both alive for this call.
    unsafe {
        serve(server, arguments, c"manage_adr failed", |request| {
            manage(request).unwrap_or_else(|reply| reply)
        })
    }
}

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn cbm_mcp_project_root_from_store(
        store: *mut c_void,
        project: *const c_char,
    ) -> *mut c_char;
    fn cbm_adr_scan_headings(
        content: *const c_char,
        emit: unsafe extern "C" fn(*mut c_void, *const NativeHeading),
        context: *mut c_void,
    ) -> c_int;
    fn cbm_adr_validate_section_keys(
        names: *const *const c_char,
        count: c_int,
        error: *mut c_char,
        capacity: c_int,
    ) -> c_int;
    fn cbm_store_adr_get(
        store: *mut c_void,
        project: *const c_char,
        out: *mut NativeAdr,
    ) -> c_int;
    fn cbm_store_adr_store(
        store: *mut c_void,
        project: *const c_char,
        content: *const c_char,
    ) -> c_int;
    fn cbm_store_adr_delete(store: *mut c_void, project: *const c_char)
    -> c_int;
    fn cbm_store_adr_update_sections(
        store: *mut c_void,
        project: *const c_char,
        names: *const *const c_char,
        bodies: *const *const c_char,
        count: c_int,
        out: *mut NativeAdr,
    ) -> c_int;
    fn cbm_store_adr_free(adr: *mut NativeAdr);
    fn cbm_store_error(store: *mut c_void) -> *const c_char;
}
