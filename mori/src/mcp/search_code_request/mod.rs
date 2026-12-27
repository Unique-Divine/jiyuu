//! The search_code tool: text matches in the project's files, grouped by the
//! graph node that contains them.

mod gather;
mod graph;
mod native;
mod operands;
mod response;
mod scan;

use std::collections::{HashMap, hash_map::Entry};
use std::ffi::{CStr, CString, c_char, c_void};

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

use crate::request::{self, Reply};
use gather::{Failure, Query, gather};
use native::Regex;
use response::Response;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Compact,
    Full,
    Files,
}

#[derive(Clone, Copy)]
struct PageRequest {
    offset: usize,
    limit: usize,
}

struct Request {
    pattern: Option<CString>,
    project: Option<CString>,
    file_pattern: Option<CString>,
    path_filter: Option<CString>,
    mode: Mode,
    results: PageRequest,
    raw: PageRequest,
    directories: PageRequest,
    raw_content_offset: Option<usize>,
    match_limit: usize,
    context: i32,
    source_max_lines: i32,
    byte_budget: usize,
    use_regex: bool,
    debug: bool,
    json: bool,
}

fn known_field(name: &str) -> bool {
    // Key comparisons may call C's memcmp on these Rust-owned bytes.
    crate::ffi_output::bytes(name.as_bytes());
    matches!(
        name,
        "pattern"
            | "project"
            | "project_name"
            | "project_id"
            | "projectName"
            | "file_pattern"
            | "path_filter"
            | "mode"
            | "limit"
            | "result_limit"
            | "max_output_tokens"
            | "result_offset"
            | "raw_offset"
            | "raw_limit"
            | "directory_offset"
            | "directory_limit"
            | "raw_content_offset"
            | "match_limit"
            | "context"
            | "source_max_lines"
            | "regex"
            | "debug"
            | "format"
    )
}

// Keep yyjson's first value for each known key, even if it has the wrong
// type. Lookups decode only the scalar type that they need.
#[derive(Default)]
struct Args<'a>(HashMap<String, &'a str>);

impl<'de> Deserialize<'de> for Args<'de> {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct Object;

        impl<'de> Visitor<'de> for Object {
            type Value = Args<'de>;

            fn expecting(
                &self,
                formatter: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                formatter.write_str("a search argument object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut fields = HashMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if known_field(&key)
                        && let Entry::Vacant(entry) = fields.entry(key)
                    {
                        entry.insert(map.next_value::<&'de RawValue>()?.get());
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(Args(fields))
            }
        }

        deserializer.deserialize_map(Object)
    }
}

impl Args<'_> {
    fn raw(&self, field: &str) -> Option<&str> {
        self.0.get(field).copied()
    }

    fn string(&self, field: &str) -> Option<CString> {
        let value = serde_json::from_str::<String>(self.raw(field)?).ok()?;
        // The native argument getter copies through the first NUL.
        let value =
            CString::new(value.split('\0').next().unwrap_or_default()).unwrap();
        // CStr equality may call MemorySanitizer's intercepted memcmp.
        crate::ffi_output::c_str(&value);
        Some(value)
    }

    fn int(&self, field: &str, default: i32) -> i32 {
        self.raw(field)
            .and_then(|raw| raw.parse().ok())
            .unwrap_or(default)
    }

    fn offset(&self, field: &str) -> usize {
        self.int(field, 0).max(0) as usize
    }

    fn flag(&self, field: &str) -> bool {
        self.raw(field) == Some("true")
    }

    fn has_integer(&self, field: &str) -> bool {
        self.raw(field).is_some_and(|raw| {
            raw.parse::<i64>().is_ok() || raw.parse::<u64>().is_ok()
        })
    }
}

impl Request {
    fn parse(json: &[u8]) -> Self {
        let args: Args<'_> = serde_json::from_slice(json).unwrap_or_default();
        let mode = match args.string("mode").as_deref() {
            Some(value) if value == c"full" => Mode::Full,
            Some(value) if value == c"files" => Mode::Files,
            _ => Mode::Compact,
        };
        let result_limit =
            args.int("result_limit", positive_or_default(args.int("limit", 10)));
        let tokens = args
            .int(
                "max_output_tokens",
                if mode == Mode::Full { 12000 } else { 3200 },
            )
            .clamp(128, 1_000_000);
        Self {
            pattern: args.string("pattern"),
            project: ["project", "project_name", "project_id", "projectName"]
                .into_iter()
                .find_map(|key| args.string(key)),
            file_pattern: args.string("file_pattern"),
            path_filter: args
                .string("path_filter")
                .filter(|filter| !filter.is_empty()),
            mode,
            results: PageRequest {
                offset: args.offset("result_offset"),
                limit: positive_or_default(result_limit).min(500) as usize,
            },
            raw: PageRequest {
                offset: args.offset("raw_offset"),
                limit: args.int("raw_limit", 5).clamp(0, 100) as usize,
            },
            directories: PageRequest {
                offset: args.offset("directory_offset"),
                limit: args.int("directory_limit", 20).clamp(0, 64) as usize,
            },
            raw_content_offset: args
                .has_integer("raw_content_offset")
                .then(|| args.offset("raw_content_offset")),
            match_limit: args.int("match_limit", 8).clamp(1, 500) as usize,
            context: args.int("context", 0).clamp(0, 200),
            source_max_lines: args.int("source_max_lines", 20).clamp(1, 200),
            byte_budget: tokens as usize * 4,
            use_regex: args.flag("regex"),
            debug: args.flag("debug"),
            json: args.string("format").as_deref() == Some(c"json"),
        }
    }
}

fn positive_or_default(limit: i32) -> i32 {
    if limit < 1 { 10 } else { limit }
}

fn valid_search_path(path: &CStr) -> bool {
    path.to_bytes().iter().all(|&byte| {
        !b"'\";|$`<>\n\r".contains(&byte) && (cfg!(windows) || byte != b'\\')
    })
}

fn ordered_words(pattern: &CStr) -> Option<CString> {
    let bytes = pattern.to_bytes();
    if !bytes.contains(&b' ') {
        return None;
    }
    let mut regex = Vec::new();
    let mut in_space = false;
    for &byte in bytes {
        if matches!(byte, b' ' | b'\t') {
            if !in_space {
                regex.extend_from_slice(b".*");
                in_space = true;
            }
        } else {
            if b"\\^$.|?*+()[]{}".contains(&byte) {
                regex.push(b'\\');
            }
            regex.push(byte);
            in_space = false;
        }
    }
    Some(CString::new(regex).expect("a C string cannot contain an interior NUL"))
}

const TIMEOUT_REPLY: &CStr = c"{\"content\":[{\"type\":\"text\",\"text\":\"search_code scan exceeded its execution deadline\"}],\"structuredContent\":{\"code\":\"request_timeout\",\"message\":\"search_code scan exceeded its execution deadline\"},\"isError\":true}";

fn search(call: &request::Request<'_>) -> Reply {
    let server = call.server();
    let error = |text: &CStr| Reply::error(text);
    let project_error = |message: &CStr| {
        let text = native::project_list_error(server, message);
        Reply::error(text.as_deref().unwrap_or_default())
    };
    let req = Request::parse(call.arguments.to_bytes());
    let Some(pattern) = req.pattern.as_deref() else {
        return error(c"pattern is required");
    };
    let Some(project) = req.project.as_deref().and_then(native::project) else {
        return project_error(c"project is required");
    };
    let search_started = native::now_ms();
    let Some(root) = native::project_root(server, &project) else {
        return project_error(c"project not found or not indexed");
    };
    let file_pattern = req.file_pattern.as_deref();
    if !valid_search_path(&root)
        || file_pattern.is_some_and(|path| !valid_search_path(path))
    {
        return error(c"path or file_pattern contains invalid characters");
    }
    let path_filter = match req.path_filter.as_deref().map(Regex::new).transpose() {
        Ok(filter) => filter,
        Err(Regex::TOO_BIG) => return error(c"path_filter: regex pattern too large to compile: reduce nested {m,n} repetition or alternation"),
        Err(_) => return error(c"invalid path_filter regex: check for unbalanced (), [], or {}"),
    };
    if req.use_regex {
        match Regex::new(pattern) {
            Ok(_) => {}
            Err(Regex::TOO_BIG) => return error(c"regex pattern too large to compile: reduce nested {m,n} repetition or alternation (regex=true)"),
            Err(_) => return error(c"invalid regex pattern (regex=true): check for unbalanced (), [], or {}"),
        }
    }
    let words = if req.use_regex {
        None
    } else {
        ordered_words(pattern)
    };
    let use_regex = req.use_regex || words.is_some();
    let gathered = gather(
        server,
        &Query {
            pattern: words.as_deref().unwrap_or(pattern),
            use_regex,
            project: &project,
            root: &root,
            file_pattern,
            path_filter: path_filter.as_ref(),
            raw: req.raw,
            raw_content_offset: req.raw_content_offset,
        },
    );
    let data = match gathered {
        Ok(data) => data,
        Err(Failure::Deadline) => return Reply::ready(TIMEOUT_REPLY),
        Err(Failure::Message(text)) => return error(&text),
    };

    let ranking_started = req.debug.then(native::now_ms);
    let mut response = Response::new(&req, &data, &root);
    response.rank();
    let ranked_at = native::now_ms();
    response.elapsed_ms = ranked_at.saturating_sub(search_started);
    if let Some(started) = ranking_started {
        response.enrich_ms += ranked_at.saturating_sub(started);
    }
    response.warn_literal_pipe =
        !use_regex && pattern.to_bytes().contains(&b'|');
    response.hint_path_filter = data.grep_count == 0
        && file_pattern.is_some_and(|path| path.to_bytes().contains(&b'/'));
    match response.with_budget() {
        Some(payload) => Reply::text(&payload),
        None => error(c"out of memory"),
    }
}

/// The search_code tool.
///
/// # Safety
/// `server` is live, and `arguments` is NULL or a terminated string, for the
/// whole call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_rust_mcp_search_code(
    server: *mut c_void,
    arguments: *const c_char,
) -> *mut c_char {
    // SAFETY: The caller upholds the same contract.
    unsafe {
        request::serve(
            server,
            arguments,
            c"search failed while assembling the response",
            search,
        )
    }
}

#[cfg(feature = "native-engine-test-seams")]
mod test_seams;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_preserves_aliases_first_keys_and_integer_bounds() {
        let request = Request::parse(br#"{
            "pattern":"first\u0000ignored","pattern":"second","project":42,"projectName":"alias",
            "mode":"full","format":"json","limit":-5,"result_offset":-3,"raw_limit":999,
            "raw_content_offset":4294967297,"directory_limit":-3,"context":300,"match_limit":0,
            "source_max_lines":500,"regex":1,"debug":true
        }"#);
        assert_eq!(request.pattern.as_deref(), Some(c"first"));
        assert_eq!(request.project.as_deref(), Some(c"alias"));
        assert_eq!(request.mode, Mode::Full);
        assert_eq!(request.results.limit, 10);
        assert_eq!(request.results.offset, 0);
        assert_eq!(request.raw.limit, 100);
        assert_eq!(request.raw_content_offset, Some(0));
        assert_eq!(request.directories.limit, 0);
        assert_eq!(request.context, 200);
        assert_eq!(request.match_limit, 1);
        assert_eq!(request.source_max_lines, 200);
        assert_eq!(request.byte_budget, 48_000);
        assert!(request.debug && request.json && !request.use_regex);
        assert_eq!(
            Request::parse(br#"{"raw_content_offset":1.0}"#).raw_content_offset,
            None
        );
    }

    #[test]
    fn skips_deep_ignored_fields_and_later_duplicates() {
        let nested = format!("{}0{}", "[".repeat(200), "]".repeat(200));
        let json = format!(
            r#"{{"unknown":{nested},"pattern":"first","pattern":{nested},"project":"repo","debug": true}}"#
        );
        let request = Request::parse(json.as_bytes());
        assert_eq!(request.pattern.as_deref(), Some(c"first"));
        assert_eq!(request.project.as_deref(), Some(c"repo"));
        assert!(request.debug);
    }

    #[test]
    fn uses_field_defaults_when_first_values_have_wrong_types() {
        let nested = format!("{}0{}", "[".repeat(200), "]".repeat(200));
        let json = format!(
            r#"{{
                "pattern":"first","project":{nested},"project":"ignored","project_id":"alias",
                "mode":{nested},"mode":"full","format":{nested},"format":"json",
                "limit":{nested},"limit":30,"regex":{nested},"regex":true
            }}"#
        );
        let request = Request::parse(json.as_bytes());
        assert_eq!(request.pattern.as_deref(), Some(c"first"));
        assert_eq!(request.project.as_deref(), Some(c"alias"));
        assert_eq!(request.mode, Mode::Compact);
        assert_eq!(request.results.limit, 10);
        assert!(!request.json);
        assert!(!request.use_regex);
    }

    #[test]
    fn ordered_words_preserve_the_literal_regex_metacharacters() {
        assert_eq!(
            ordered_words(c"first.|  \tsecond[1]").as_deref(),
            Some(c"first\\.\\|.*second\\[1\\]")
        );
        assert!(ordered_words(c"first\tsecond").is_none());
        assert!(valid_search_path(c"R&D/source.rs"));
        assert!(!valid_search_path(c"unsafe'path"));
    }
}

#[cfg(test)]
pub(crate) mod fixtures;
