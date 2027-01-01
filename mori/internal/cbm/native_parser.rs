//! Parser entry points from the vendored Tree-sitter runtime.

use crate::ffi_output;
use crate::native_tree::{BorrowedNode, RawNode};
use std::cell::Cell;
use std::ffi::{c_char, c_int, c_void};
use std::ptr;

#[repr(C)]
pub(crate) struct RawParser {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawLanguage {
    _private: [u8; 0],
}

#[repr(C)]
pub(crate) struct RawTree {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct ParseOptions {
    payload: *mut c_void,
    progress_callback: Option<unsafe extern "C" fn(*mut ParseState) -> bool>,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct ParseBudget {
    cpu_deadline_ns: u64,
    wall_ceiling_ns: u64,
    tripped: bool,
}

#[repr(C)]
pub(crate) struct RawFileRequest {
    arena: *mut c_void,
    grammar: *const RawLanguage,
    source: *const c_char,
    path: *const c_char,
    language: c_int,
    len: c_int,
    timeout_micros: i64,
    graphql: bool,
    sql: bool,
    swift: bool,
    kotlin: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawFileParse {
    tree: *mut RawTree,
    started_ns: u64,
    finished_ns: u64,
    error: *const c_char,
}

#[repr(C)]
pub(crate) struct ParseState {
    payload: *mut c_void,
    current_byte_offset: u32,
    has_error: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    row: u32,
    column: u32,
}

#[repr(C)]
pub(crate) struct IncludedRange {
    start_point: Point,
    end_point: Point,
    start_byte: u32,
    end_byte: u32,
}

#[repr(C)]
struct SqlKeptRanges {
    items: *mut IncludedRange,
    count: u32,
}

#[repr(C)]
struct Input {
    payload: *mut c_void,
    read:
        unsafe extern "C" fn(*mut c_void, u32, Point, *mut u32) -> *const c_char,
    encoding: c_int,
    decode: Option<unsafe extern "C" fn(*const u8, u32, *mut i32) -> u32>,
}

#[repr(C)]
struct InputEdit {
    start_byte: u32,
    old_end_byte: u32,
    new_end_byte: u32,
    start_point: Point,
    old_end_point: Point,
    new_end_point: Point,
}

unsafe extern "C" {
    pub(crate) fn ts_parser_new() -> *mut RawParser;
    pub(crate) fn ts_parser_delete(parser: *mut RawParser);
    fn ts_parser_reset(parser: *mut RawParser);
    pub(crate) fn ts_parser_set_language(
        parser: *mut RawParser,
        language: *const RawLanguage,
    ) -> bool;
    fn ts_parser_set_included_ranges(
        parser: *mut RawParser,
        ranges: *const IncludedRange,
        count: u32,
    ) -> bool;
    pub(crate) fn ts_parser_parse_string(
        parser: *mut RawParser,
        old_tree: *const RawTree,
        source: *const c_char,
        len: u32,
    ) -> *mut RawTree;
    pub(crate) fn ts_tree_delete(tree: *mut RawTree);
    fn ts_tree_root_node(tree: *const RawTree) -> RawNode;
    fn ts_parser_parse_with_options(
        parser: *mut RawParser,
        old_tree: *const RawTree,
        input: Input,
        options: ParseOptions,
    ) -> *mut RawTree;
    fn ts_tree_edit(tree: *mut RawTree, edit: *const InputEdit);
    fn cbm_thread_cpu_time_ns() -> u64;
    fn cbm_configure_raw_parse_test_budget(
        path: *const c_char,
        duration_ns: u64,
    ) -> bool;
    fn cbm_raw_parse_finish_ns() -> u64;
    fn cbm_sql_values_exclusion_on(path: *const c_char) -> bool;
    fn cbm_prepare_graphql_parse_source(
        arena: *mut c_void,
        source: *const c_char,
        len: c_int,
    ) -> *const c_char;
    fn cbm_parse_wall_start_ns() -> u64;
    fn cbm_parse_cpu_time_ns() -> u64;
    fn cbm_parse_wall_time_ns() -> u64;
    fn cbm_sql_values_kept_ranges(
        source: *const c_char,
        len: u32,
        kept: *mut SqlKeptRanges,
    ) -> bool;
    fn cbm_sql_kept_ranges_free(kept: *mut SqlKeptRanges);
    fn cbm_swift_retry_source(
        arena: *mut c_void,
        original: *mut RawTree,
        source: *const c_char,
        len: c_int,
    ) -> *const c_char;
    fn cbm_swift_error_lines(
        tree: *mut RawTree,
        source: *const c_char,
        len: c_int,
    ) -> u64;
}

/// Retry a Swift tree with conditional directives masked and keep the better tree.
///
/// # Safety
///
/// The caller passes its owned tree (or null), an idle parser with the Swift
/// grammar, and a live arena and source. The caller owns the returned tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_swift_retry_conditional_parse(
    arena: *mut c_void,
    parser: *mut RawParser,
    original: *mut RawTree,
    source: *const c_char,
    len: c_int,
    options: ParseOptions,
) -> *mut RawTree {
    if original.is_null() {
        return original;
    }
    // SAFETY: The caller owns the tree and keeps the input and arena live.
    unsafe {
        let masked = cbm_swift_retry_source(arena, original, source, len);
        if masked == source {
            return original;
        }
        ts_parser_reset(parser);
        let retry = cbm_parse_source(parser, masked, len as u32, options);
        if !retry.is_null() {
            // A retry that spreads errors across more source lines is worse.
            if cbm_swift_error_lines(retry, masked, len)
                <= cbm_swift_error_lines(original, source, len)
            {
                ts_tree_delete(original);
                return retry;
            }
            ts_tree_delete(retry);
        }
        original
    }
}

/// Ignore literal-only SQL rows while preserving the host coordinates.
///
/// # Safety
///
/// The parser, source, and options must satisfy `cbm_parse_source`'s contract.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_parse_sql_source(
    parser: *mut RawParser,
    source: *const c_char,
    len: u32,
    options: ParseOptions,
) -> *mut RawTree {
    let mut kept = SqlKeptRanges {
        items: ptr::null_mut(),
        count: 0,
    };
    // SAFETY: The scanner fills the supplied C-layout storage. The runtime
    // copies the ranges and we own the scanner allocation until it is freed.
    unsafe {
        let ranged = cbm_sql_values_kept_ranges(source, len, &mut kept)
            && ts_parser_set_included_ranges(parser, kept.items, kept.count);
        let tree = cbm_parse_source(parser, source, len, options);
        if ranged {
            // Reset the reused parser even if cancellation yielded no tree.
            ts_parser_set_included_ranges(parser, ptr::null(), 0);
        }
        cbm_sql_kept_ranges_free(&mut kept);
        tree
    }
}

/// Parse an absolute range using a fresh parser and the original host bytes.
///
/// # Safety
///
/// The grammar, source and range must satisfy Tree-sitter's parse contract.
/// `owner` must be writable. On success the caller owns both tree and parser.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_parse_embedded_range(
    language: *const RawLanguage,
    source: *const c_char,
    len: u32,
    range: *const IncludedRange,
    owner: *mut *mut RawParser,
) -> *mut RawTree {
    // SAFETY: The caller supplies the native range and keeps the inputs live.
    unsafe {
        let bounds = &*range;
        if bounds.end_byte <= bounds.start_byte || bounds.end_byte > len {
            return ptr::null_mut();
        }
        let parser = ts_parser_new();
        if parser.is_null() {
            return ptr::null_mut();
        }
        if !ts_parser_set_language(parser, language)
            || !ts_parser_set_included_ranges(parser, range, 1)
        {
            ts_parser_delete(parser);
            return ptr::null_mut();
        }
        let tree = ts_parser_parse_string(parser, ptr::null(), source, len);
        if tree.is_null() {
            ts_parser_delete(parser);
        } else {
            ffi_output::write(owner, parser);
        }
        tree
    }
}

/// Initialize the thread-CPU budget and its wall-clock backstop.
///
/// # Safety
///
/// `budget` must be valid for writes for the duration of the call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_parse_budget_start(
    budget: *mut ParseBudget,
    duration_ns: u64,
    cpu_start: u64,
    wall_start: u64,
) {
    const WALL_CEILING_FACTOR: u64 = 12;
    // SAFETY: The caller supplies writable storage with the C layout.
    unsafe {
        ffi_output::write(
            &raw mut (*budget).cpu_deadline_ns,
            cpu_start.wrapping_add(duration_ns),
        );
        ffi_output::write(
            &raw mut (*budget).wall_ceiling_ns,
            wall_start
                .wrapping_add(duration_ns.wrapping_mul(WALL_CEILING_FACTOR)),
        );
        ffi_output::write(&raw mut (*budget).tripped, false);
    }
}

/// Check both clocks and keep the timeout cause sticky for null-tree diagnostics.
///
/// # Safety
///
/// `state` and its `ParseBudget` payload must remain live during the callback.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_parse_timeout_callback(
    state: *mut ParseState,
) -> bool {
    // SAFETY: Tree-sitter provides the state holding our budget and runs this
    // callback synchronously on the parsing thread.
    unsafe {
        let budget = &mut *(*state).payload.cast::<ParseBudget>();
        let wall = cbm_parse_wall_time_ns();
        let cpu = cbm_parse_cpu_time_ns();
        let over = cpu > budget.cpu_deadline_ns || wall > budget.wall_ceiling_ns;
        if over {
            ffi_output::write(&raw mut budget.tripped, true);
        }
        over
    }
}

thread_local! {
    // The caller explicitly destroys the parser before resetting its allocator.
    static THREAD_PARSER: Cell<Option<(*mut RawParser, c_int)>> = const { Cell::new(None) };
}

/// Reuse this thread's parser and switch languages only when needed.
///
/// # Safety
///
/// `language` must be the live grammar for `language_id`. The caller must
/// finish using the returned parser before changing or destroying the slot.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_get_thread_parser(
    language: *const RawLanguage,
    language_id: c_int,
) -> *mut RawParser {
    THREAD_PARSER.with(|slot| {
        let parser = if let Some((parser, current)) = slot.get() {
            if current == language_id {
                return parser;
            }
            parser
        } else {
            // SAFETY: The returned parser belongs to the current thread.
            unsafe { ts_parser_new() }
        };
        if !parser.is_null() {
            // SAFETY: The slot owns the idle parser and the caller supplies its grammar.
            unsafe { ts_parser_set_language(parser, language) };
            slot.set(Some((parser, language_id)));
        }
        parser
    })
}

/// Parse a raw file using the thread-local parser and report its clocks and failure cause.
///
/// # Safety
/// The request and its arena, grammar, and bytes must stay live through the call.
/// The grammar must match the language. The caller owns the returned tree and
/// provides initialized or writable storage for the result.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_parse_raw_file(
    request: *const RawFileRequest,
    out: *mut RawFileParse,
) {
    // SAFETY: The request lives through parsing and the caller owns this thread's parser.
    let request = unsafe { &*request };
    let parser =
        unsafe { cbm_get_thread_parser(request.grammar, request.language) };
    if parser.is_null() {
        // SAFETY: The caller supplies writable result storage.
        unsafe {
            ffi_output::write(
                out,
                RawFileParse {
                    tree: ptr::null_mut(),
                    started_ns: 0,
                    finished_ns: 0,
                    error: c"parser alloc failed".as_ptr(),
                },
            );
        }
        return;
    }
    // SAFETY: This thread owns the parser. The budget, input and arena remain live.
    unsafe {
        ts_parser_reset(parser);
        let started_ns = cbm_parse_wall_start_ns();
        let mut options = ParseOptions::default();
        let mut budget = ParseBudget::default();
        if request.timeout_micros > 0 {
            let duration_ns =
                (request.timeout_micros as u64).wrapping_mul(1_000);
            cbm_parse_budget_start(
                &raw mut budget,
                duration_ns,
                cbm_thread_cpu_time_ns(),
                started_ns,
            );
            if cbm_configure_raw_parse_test_budget(request.path, duration_ns) {
                budget.wall_ceiling_ns = 0;
            }
            options.payload = (&raw mut budget).cast();
            options.progress_callback = Some(cbm_parse_timeout_callback);
        }
        let source = if request.graphql {
            cbm_prepare_graphql_parse_source(
                request.arena,
                request.source,
                request.len,
            )
        } else {
            request.source
        };
        let mut tree =
            if request.sql && cbm_sql_values_exclusion_on(request.path) {
                cbm_parse_sql_source(parser, source, request.len as u32, options)
            } else {
                cbm_parse_source(parser, source, request.len as u32, options)
            };
        if request.swift {
            tree = cbm_swift_retry_conditional_parse(
                request.arena,
                parser,
                tree,
                request.source,
                request.len,
                options,
            );
        }
        if request.kotlin {
            tree = repair_kotlin_classes(
                parser,
                tree,
                source,
                request.len as u32,
                options,
            );
        }
        let finished_ns = cbm_raw_parse_finish_ns();
        let error = if !tree.is_null() {
            ptr::null()
        } else if budget.tripped {
            c"parse timeout".as_ptr()
        } else {
            c"parse failed".as_ptr()
        };
        ffi_output::write(
            out,
            RawFileParse {
                tree,
                started_ns,
                finished_ns,
                error,
            },
        );
    }
}

/// Parse expanded C-family bytes with a fresh tree on the existing thread parser.
///
/// # Safety
///
/// `grammar` must be the live grammar for `language_id`, and `expanded`
/// must stay readable for `len` bytes until the parse returns.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_parse_preprocessed_source(
    grammar: *const RawLanguage,
    language_id: c_int,
    expanded: *const c_char,
    len: u32,
) -> *mut RawTree {
    // SAFETY: The inputs are live and this thread owns the acquired parser.
    unsafe {
        let parser = cbm_get_thread_parser(grammar, language_id);
        if parser.is_null() {
            return ptr::null_mut();
        }
        ts_parser_reset(parser);
        ts_parser_parse_string(parser, ptr::null(), expanded, len)
    }
}

/// Parse a source-coordinate-preserving view on this thread's parser.
/// Use the raw parse's EOF rule and give the view a fresh budget when requested.
///
/// # Safety
/// The grammar must match `language_id`, and `view` must be readable for `len`
/// bytes until parsing returns. The caller owns the returned tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_parse_source_view(
    grammar: *const RawLanguage,
    language_id: c_int,
    view: *const c_char,
    len: u32,
    timeout_micros: i64,
) -> *mut RawTree {
    // SAFETY: The caller supplies a live grammar and this thread owns the parser.
    let parser = unsafe { cbm_get_thread_parser(grammar, language_id) };
    if parser.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: This thread is the sole user of the parser.
    unsafe { ts_parser_reset(parser) };
    let mut budget = ParseBudget::default();
    let mut options = ParseOptions::default();
    if timeout_micros > 0 {
        const NS_PER_MICROSECOND: u64 = 1_000;
        let duration_ns =
            (timeout_micros as u64).wrapping_mul(NS_PER_MICROSECOND);
        // SAFETY: The budget is stack-owned and stays live until parsing returns.
        unsafe {
            let cpu_start = cbm_thread_cpu_time_ns();
            cbm_parse_budget_start(
                &raw mut budget,
                duration_ns,
                cpu_start,
                cbm_parse_wall_start_ns(),
            );
        }
        options.payload = (&raw mut budget).cast();
        options.progress_callback = Some(cbm_parse_timeout_callback);
    }
    // SAFETY: The parser, view bytes and any budget all outlive the call.
    unsafe { cbm_parse_source(parser, view, len, options) }
}

/// Release parser-owned subtrees before releasing the thread's slab chunks.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_reset_thread_parser() {
    THREAD_PARSER.with(|slot| {
        if let Some((parser, _)) = slot.get() {
            // SAFETY: The slot holds a live parser on the calling thread.
            unsafe { ts_parser_reset(parser) };
        }
    });
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn cbm_release_thread_parser() {
    THREAD_PARSER.with(|slot| {
        if let Some((parser, _)) = slot.take() {
            // SAFETY: The slot owns the parser and is cleared before deletion.
            unsafe { ts_parser_delete(parser) };
        }
    });
}

struct SourceInput {
    source: *const c_char,
    len: u32,
    virtual_newline: bool,
}

unsafe extern "C" fn read_source(
    payload: *mut c_void,
    byte: u32,
    _: Point,
    bytes_read: *mut u32,
) -> *const c_char {
    // SAFETY: Tree-sitter invokes the callback while SourceInput and the source are live.
    let input = unsafe { &*payload.cast::<SourceInput>() };
    let (data, count) = if byte < input.len {
        (unsafe { input.source.add(byte as usize) }, input.len - byte)
    } else if input.virtual_newline && byte == input.len {
        (c"\n".as_ptr(), 1)
    } else {
        (c"".as_ptr(), 0)
    };
    // SAFETY: Tree-sitter supplies writable storage for the byte count.
    unsafe { ffi_output::write(bytes_read, count) };
    data
}

fn source_end(source: &[u8]) -> Point {
    let mut end = Point::default();
    let mut line_start = 0;
    while line_start < source.len() {
        let line = &source[line_start..];
        // SAFETY: memchr reads at most the length of the remaining source.
        let newline = unsafe {
            libc::memchr(line.as_ptr().cast(), i32::from(b'\n'), line.len())
        };
        if newline.is_null() {
            break;
        }
        // SAFETY: memchr returned a pointer in the same slice.
        line_start += unsafe { newline.cast::<u8>().offset_from(line.as_ptr()) }
            as usize
            + 1;
        end.row += 1;
    }
    end.column = (source.len() - line_start) as u32;
    end
}

/// Parse a whole file while keeping every tree range inside the original buffer.
///
/// # Safety
///
/// The parser, options, and source must meet Tree-sitter's parse contract.
/// The source must be readable for `len` bytes and may be null only when empty.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_parse_source(
    parser: *mut RawParser,
    source: *const c_char,
    len: u32,
    options: ParseOptions,
) -> *mut RawTree {
    let bytes = if len == 0 {
        &[]
    } else {
        // SAFETY: The caller supplies len readable bytes for this parse.
        unsafe { std::slice::from_raw_parts(source.cast::<u8>(), len as usize) }
    };
    let mut input = SourceInput {
        source,
        len,
        virtual_newline: bytes.last().is_some_and(|last| *last != b'\n'),
    };
    let ts_input = Input {
        payload: ptr::from_mut(&mut input).cast(),
        read: read_source,
        encoding: 0, // TSInputEncodingUTF8
        decode: None,
    };
    // SAFETY: The parser, source and options remain live during the synchronous call.
    let tree = unsafe {
        ts_parser_parse_with_options(parser, ptr::null(), ts_input, options)
    };
    if !tree.is_null() && input.virtual_newline {
        // Give line-terminated grammars a newline, then remove its byte and point from the tree.
        let end = source_end(bytes);
        let edit = InputEdit {
            start_byte: len,
            old_end_byte: len.wrapping_add(1),
            new_end_byte: len,
            start_point: end,
            old_end_point: Point {
                row: end.row + 1,
                column: 0,
            },
            new_end_point: end,
        };
        // SAFETY: The returned tree is live and edit initializes all fields of TSInputEdit.
        unsafe {
            ffi_output::written(&edit, 1);
            ts_tree_edit(tree, &edit);
        }
    }
    tree
}

/// The words of an expression and its lambdas in source order, without comments.
/// A chain of infix calls has one level per call, so this keeps its own stack.
fn kotlin_words(expression: BorrowedNode<'_>) -> Vec<BorrowedNode<'_>> {
    let mut words = Vec::new();
    let mut pending = vec![expression];
    while let Some(node) = pending.pop() {
        match node.kind().to_bytes() {
            b"line_comment" | b"multiline_comment" => {}
            b"lambda_literal" => words.push(node),
            _ if node.child_count() == 0 => words.push(node),
            _ => {
                let first = pending.len();
                pending.extend(node.children());
                pending[first..].reverse();
            }
        }
    }
    words
}

/// Whether the last statement of a body ends on the line of the `}`, as in `{ fun speak() {} }`.
fn ends_with_statement(body: BorrowedNode<'_>, source: &[u8]) -> bool {
    body.text(source)
        .and_then(|text| text.strip_prefix(b"{")?.strip_suffix(b"}"))
        .is_some_and(|inside| {
            let statements = inside.trim_ascii_end();
            !statements.is_empty()
                && !inside[statements.len()..].contains(&b'\n')
        })
}

/// What to insert so that the grammar reads `internal abstract class Pet { }` as a class, in
/// source order. It takes such a class for an infix call, mostly if another declaration
/// follows. `()` after the name and `;` after the end rule that out. The `;` is an error after
/// another one, and after a body that [`ends_with_statement`]. No real name is `class`,
/// `interface` or `object`, since Kotlin reserves these words.
fn kotlin_class_repairs(
    root: BorrowedNode<'_>,
    source: &[u8],
) -> Vec<(usize, &'static str)> {
    let mut repairs = Vec::new();
    for expression in root
        .children()
        .filter(|child| child.kind() == c"infix_expression")
    {
        let words = kotlin_words(expression);
        for (index, word) in words.iter().enumerate() {
            let constructor = match word.text(source) {
                // In `String::class` the word is a keyword of the tree, not a name.
                Some(b"class" | b"interface")
                    if word.kind() == c"simple_identifier" =>
                {
                    "()"
                }
                Some(b"object") => "",
                _ => continue,
            };
            let Some(name) = words
                .get(index + 1)
                .filter(|name| name.kind() == c"simple_identifier")
            else {
                continue;
            };
            let body = words
                .get(index + 2)
                .filter(|body| body.kind() == c"lambda_literal");
            if !constructor.is_empty() {
                repairs.push((name.range().end, constructor));
            }
            let end = body.unwrap_or(name).range().end;
            let open =
                body.is_some_and(|body| ends_with_statement(*body, source));
            if !open && !source[end..].trim_ascii_start().starts_with(b";") {
                repairs.push((end, ";"));
            }
        }
    }
    repairs
}

/// Parse again with the repairs of [`kotlin_class_repairs`], then remove them from the tree,
/// so every range still fits the source. The `()` stays as a constructor without text.
///
/// # Safety
///
/// The caller passes its owned tree (or null), an idle parser with the Kotlin
/// grammar, and `len` readable bytes. The caller owns the returned tree.
unsafe fn repair_kotlin_classes(
    parser: *mut RawParser,
    original: *mut RawTree,
    source: *const c_char,
    len: u32,
    options: ParseOptions,
) -> *mut RawTree {
    if original.is_null() || len == 0 {
        return original;
    }
    // SAFETY: The caller supplies the live tree and the bytes it was parsed from.
    let (bytes, repairs) = unsafe {
        let bytes =
            std::slice::from_raw_parts(source.cast::<u8>(), len as usize);
        let root = ts_tree_root_node(original);
        let repairs =
            kotlin_class_repairs(BorrowedNode::from_root(&root), bytes);
        (bytes, repairs)
    };
    if repairs.is_empty() {
        return original;
    }
    let mut repaired = Vec::with_capacity(bytes.len() + 2 * repairs.len());
    let mut copied = 0;
    for &(at, text) in &repairs {
        repaired.extend_from_slice(&bytes[copied..at]);
        repaired.extend_from_slice(text.as_bytes());
        copied = at;
    }
    repaired.extend_from_slice(&bytes[copied..]);
    // SAFETY: The parser is idle, and the buffer lives through the parse.
    unsafe {
        ts_parser_reset(parser);
        let tree = cbm_parse_source(
            parser,
            repaired.as_ptr().cast(),
            repaired.len() as u32,
            options,
        );
        if tree.is_null() {
            return original;
        }
        // The edits before this one are gone already, so each starts at its place in the source.
        for (at, text) in repairs {
            let start_point = source_end(&bytes[..at]);
            let edit = InputEdit {
                start_byte: at as u32,
                old_end_byte: (at + text.len()) as u32,
                new_end_byte: at as u32,
                start_point,
                old_end_point: Point {
                    column: start_point.column + text.len() as u32,
                    ..start_point
                },
                new_end_point: start_point,
            };
            ffi_output::written(&edit, 1);
            ts_tree_edit(tree, &edit);
        }
        ts_tree_delete(original);
        tree
    }
}

/// Parse a Kotlin file for a resolver, with the same repair as the extraction.
///
/// # Safety
///
/// The parser has the Kotlin grammar, and `source` is readable for `len` bytes.
/// The caller owns the returned tree.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_parse_kotlin_source(
    parser: *mut RawParser,
    source: *const c_char,
    len: u32,
) -> *mut RawTree {
    // SAFETY: The caller's contract covers both calls.
    unsafe {
        let options = ParseOptions::default();
        let tree = cbm_parse_source(parser, source, len, options);
        repair_kotlin_classes(parser, tree, source, len, options)
    }
}
