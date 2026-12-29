//! JSON the daemon application reads and writes.
//!
//! Request threads have a 256 KiB stack, so a document is scanned one level
//! at a time and never becomes a tree.

use std::fmt;

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

/// One value, as the document spelled it.
#[derive(Clone, Copy)]
pub(super) struct Value<'a>(&'a str);

struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        struct InOrder;
        impl<'de> Visitor<'de> for InOrder {
            type Value = Members<'de>;

            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Members<'de>, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(InOrder)
    }
}

/// Levels of nesting `same` compares by value. Deeper values are the same
/// only when they are spelled the same.
const MAX_COMPARED_DEPTH: usize = 32;

impl<'a> Value<'a> {
    /// The whole document must be one strict JSON value.
    pub(super) fn read(document: &'a [u8]) -> Option<Self> {
        let text = std::str::from_utf8(document).ok()?;
        serde_json::from_str::<&RawValue>(text)
            .ok()
            .map(|value| Self(value.get()))
    }

    /// Members in document order, duplicates included.
    pub(super) fn members(self) -> Option<Vec<(String, Value<'a>)>> {
        let members: Members = serde_json::from_str(self.0).ok()?;
        Some(
            members
                .0
                .into_iter()
                .map(|(name, value)| (name, Value(value.get())))
                .collect(),
        )
    }

    pub(super) fn items(self) -> Option<Vec<Value<'a>>> {
        let items: Vec<&RawValue> = serde_json::from_str(self.0).ok()?;
        Some(items.into_iter().map(|item| Value(item.get())).collect())
    }

    /// The first member with this name. `None` for anything but an object.
    pub(super) fn get(self, name: &str) -> Option<Value<'a>> {
        find(&self.members()?, name)
    }

    pub(super) fn string(self) -> Option<String> {
        serde_json::from_str(self.0).ok()
    }

    pub(super) fn boolean(self) -> Option<bool> {
        match self.0 {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    }

    pub(super) fn is_array(self) -> bool {
        self.0.starts_with('[')
    }

    /// Equal by value: member order and spelling do not matter, element order
    /// and the difference between an integer and a real do.
    fn same(self, other: Self, depth: usize) -> bool {
        if self.0 == other.0 {
            return true;
        }
        let kind = |value: Self| value.0.as_bytes().first().copied();
        match (kind(self), kind(other)) {
            _ if depth == 0 => false,
            (Some(b'{'), Some(b'{')) => {
                self.members().zip(other.members()).is_some_and(
                    |(left, right)| same_members(&left, &right, depth - 1),
                )
            }
            (Some(b'['), Some(b'[')) => self
                .items()
                .zip(other.items())
                .is_some_and(|(left, right)| {
                    left.len() == right.len()
                        && left
                            .into_iter()
                            .zip(right)
                            .all(|(left, right)| left.same(right, depth - 1))
                }),
            (Some(b'"'), Some(b'"')) => self
                .string()
                .zip(other.string())
                .is_some_and(|(left, right)| left == right),
            (Some(b'-' | b'0'..=b'9'), Some(b'-' | b'0'..=b'9')) => {
                number(self.0) == number(other.0)
            }
            _ => false,
        }
    }
}

#[derive(PartialEq, Eq)]
enum Number {
    Integer(i128),
    /// The bits, as the C comparison used them.
    Real(u64),
}

fn number(text: &str) -> Option<Number> {
    if !text.contains(['.', 'e', 'E'])
        && let Ok(value) = text.parse::<i128>()
        && (i128::from(i64::MIN)..=i128::from(u64::MAX)).contains(&value)
    {
        return Some(Number::Integer(value));
    }
    text.parse()
        .ok()
        .map(|real: f64| Number::Real(real.to_bits()))
}

fn find<'a>(members: &[(String, Value<'a>)], name: &str) -> Option<Value<'a>> {
    members
        .iter()
        .find_map(|(key, value)| (key == name).then_some(*value))
}

/// Each lookup continues after the previous match, so objects that repeat a
/// key in the same order pair their values up.
fn same_members(
    left: &[(String, Value<'_>)],
    right: &[(String, Value<'_>)],
    depth: usize,
) -> bool {
    let count = right.len();
    let mut next = 0;
    left.len() == count
        && left.iter().all(|(name, value)| {
            let found = (0..count)
                .map(|step| (next + step) % count)
                .find(|&at| right[at].0 == *name);
            found.is_some_and(|at| {
                next = at + 1;
                value.same(right[at].1, depth)
            })
        })
}

/// Text as a C reader of the value sees it.
fn c_prefix(text: &str) -> &str {
    text.split('\0').next().unwrap_or_default()
}

/// The effective members of an index request: without the values the index
/// handler reads as its defaults, and without `_cbm_background`, which picks
/// the worker count and never what is indexed.
fn effective_args(args: &[u8]) -> Option<Vec<(String, Value<'_>)>> {
    let mut members = Value::read(args)?.members()?;
    let default_mode = find(&members, "mode")
        .is_some_and(|mode| mode.string().is_none_or(|text| text == "full"));
    let default_persistence = find(&members, "persistence")
        .is_some_and(|value| value.boolean() != Some(true));
    let default_name = find(&members, "name")
        .is_some_and(|name| name.string().is_none_or(|text| text.is_empty()));
    members.retain(|(name, _)| match name.as_str() {
        "mode" => !default_mode,
        "persistence" => !default_persistence,
        "name" => !default_name,
        "_cbm_background" => false,
        _ => true,
    });
    Some(members)
}

/// Whether two requests index the same thing the same way.
///
/// `fold_path` maps the spellings of one directory to one text. An explicit
/// request and an automatic job can spell their root with other separators.
pub(super) fn same_index_request(
    left: &[u8],
    right: &[u8],
    fold_path: impl Fn(&str) -> Vec<u8>,
) -> bool {
    let (Some(mut left), Some(mut right)) =
        (effective_args(left), effective_args(right))
    else {
        return false;
    };
    let take_path = |members: &mut Vec<(String, Value<'_>)>| {
        let path = find(members, "repo_path")?.string()?;
        members.retain(|(name, _)| name != "repo_path");
        Some(fold_path(c_prefix(&path)))
    };
    take_path(&mut left) == take_path(&mut right)
        && same_members(&left, &right, MAX_COMPARED_DEPTH)
}

/// A string member of an index request, up to an embedded NUL.
pub(super) fn string_arg(args: &[u8], name: &str) -> Option<String> {
    let text = Value::read(args)?.get(name)?.string()?;
    Some(c_prefix(&text).to_owned())
}

/// What a watch keeps from the request that indexed its project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct WatchOptions {
    pub(super) mode: Option<String>,
    pub(super) persistence: bool,
    pub(super) doc_candidates: Option<bool>,
}

impl WatchOptions {
    pub(super) fn read(args: &[u8]) -> Option<Self> {
        let members = Value::read(args)?.members()?;
        Some(Self {
            mode: find(&members, "mode")
                .and_then(Value::string)
                .map(|mode| c_prefix(&mode).to_owned()),
            persistence: find(&members, "persistence")
                .and_then(Value::boolean)
                .unwrap_or(false),
            doc_candidates: find(&members, "doc_candidates")
                .and_then(Value::boolean),
        })
    }
}

/// Arguments of an index job the daemon starts on its own.
#[derive(Clone, Default)]
pub(super) struct JobArgs {
    pub(super) repo_path: String,
    /// The setting, when the user set one. The worker reads no config.
    pub(super) doc_candidates: Option<bool>,
    pub(super) policy: Vec<(String, String)>,
    pub(super) name: Option<String>,
    /// The options of the watch that asks for the job.
    pub(super) watch: Option<WatchOptions>,
}

impl JobArgs {
    pub(super) fn write(&self) -> String {
        let mut out = Object::new();
        out.string("repo_path", &self.repo_path);
        let watched = self.watch.as_ref().and_then(|watch| watch.doc_candidates);
        if let (Some(enabled), None) = (self.doc_candidates, watched) {
            out.boolean("doc_candidates", enabled);
        }
        let mut policy = Object::new();
        for (key, value) in &self.policy {
            policy.string(key, value);
        }
        out.raw("_cbm_index_policy", &policy.end());
        out.boolean("_cbm_background", true);
        if let Some(name) = &self.name {
            out.string("name", name);
        }
        if let Some(watch) = &self.watch {
            if let Some(mode) = &watch.mode {
                out.string("mode", mode);
            }
            out.boolean("persistence", watch.persistence);
        }
        if let Some(enabled) = watched {
            out.boolean("doc_candidates", enabled);
        }
        out.end()
    }
}

/// Writes one compact object, spelled as yyjson spells it.
pub(super) struct Object(String);

impl Object {
    pub(super) fn new() -> Self {
        Self("{".to_owned())
    }

    fn raw(&mut self, name: &str, value: &str) {
        if self.0.len() > 1 {
            self.0.push(',');
        }
        push_string(&mut self.0, name);
        self.0.push(':');
        self.0.push_str(value);
    }

    pub(super) fn string(&mut self, name: &str, value: &str) {
        let mut quoted = String::with_capacity(value.len() + 2);
        push_string(&mut quoted, value);
        self.raw(name, &quoted);
    }

    pub(super) fn boolean(&mut self, name: &str, value: bool) {
        self.raw(name, if value { "true" } else { "false" });
    }

    pub(super) fn integer(&mut self, name: &str, value: i64) {
        self.raw(name, &value.to_string());
    }

    pub(super) fn end(mut self) -> String {
        self.0.push('}');
        self.0
    }
}

fn push_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r"\\"),
            '\x08' => out.push_str(r"\b"),
            '\t' => out.push_str(r"\t"),
            '\n' => out.push_str(r"\n"),
            '\x0c' => out.push_str(r"\f"),
            '\r' => out.push_str(r"\r"),
            '\0'..='\x1f' => {
                out.push_str(&format!("\\u{:04X}", u32::from(ch)));
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
}

/// A clean worker exit only means the response arrived. The pipeline reports
/// its own failures as a tool result with `isError: true`. Older successful
/// responses leave `isError` out.
pub(super) fn index_succeeded(response: &[u8]) -> bool {
    let Some(members) = Value::read(response).and_then(Value::members) else {
        return false;
    };
    find(&members, "content").is_some_and(Value::is_array)
        && find(&members, "isError")
            .is_none_or(|error| error.boolean() == Some(false))
}

pub(super) fn jsonrpc_succeeded(response: &[u8]) -> bool {
    Value::read(response)
        .and_then(Value::members)
        .is_some_and(|members| {
            find(&members, "result").is_some()
                && find(&members, "error").is_none()
        })
}

/// How the run updated the index, as `full:new_file` or `repair`.
pub(super) fn index_route(response: &[u8]) -> Option<String> {
    let content = Value::read(response)?.get("content")?.items()?;
    let text = content.first()?.get("text")?.string()?;
    let members = Value::read(text.as_bytes())?.members()?;
    let route = find(&members, "route")?.string()?;
    Some(
        match find(&members, "route_reason").and_then(Value::string) {
            Some(reason) => format!("{route}:{reason}"),
            None => route,
        },
    )
}

const SUMMARY_MAX: usize = 511;

/// The first text of a tool result, short enough for a status reply.
pub(super) fn result_summary(response: &[u8]) -> Option<String> {
    let content = Value::read(response)?.get("content")?.items()?;
    let mut text = content.first()?.get("text")?.string()?;
    text.truncate(c_prefix(&text).len());
    let mut end = text.len().min(SUMMARY_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_route_joins_the_reason() {
        let route = |text: &str| {
            let text = serde_json::to_string(text).unwrap();
            let reply = format!(r#"{{"content":[{{"text":{text}}}]}}"#);
            index_route(reply.as_bytes())
        };
        assert_eq!(
            route(r#"{"route":"full","route_reason":"new_file"}"#).as_deref(),
            Some("full:new_file")
        );
        assert_eq!(route(r#"{"route":"repair"}"#).as_deref(), Some("repair"));
        assert_eq!(route(r#"{"status":"error"}"#), None);
        assert_eq!(route("not JSON"), None);
    }

    fn same(left: &str, right: &str) -> bool {
        let fold = |path: &str| path.replace('\\', "/").into_bytes();
        let forward =
            same_index_request(left.as_bytes(), right.as_bytes(), fold);
        assert_eq!(
            forward,
            same_index_request(right.as_bytes(), left.as_bytes(), fold)
        );
        forward
    }

    #[test]
    fn requests_compare_by_effect() {
        let base = r#"{"repo_path":"/r"}"#;
        for equal in [
            r#"{"repo_path":"/r","mode":"full"}"#,
            r#"{"repo_path":"/r","mode":7}"#,
            r#"{"repo_path":"/r","persistence":0}"#,
            r#"{"name":"","_cbm_background":true,"repo_path":"\\r"}"#,
        ] {
            assert!(same(base, equal), "{equal}");
        }
        for other in [
            r#"{"repo_path":"/s"}"#,
            r#"{"repo_path":"/r","mode":"fast"}"#,
            r#"{"repo_path":"/r","persistence":true}"#,
            r#"{"repo_path":"/r","name":"n"}"#,
            r#"{"repo_path":"/r","doc_candidates":false}"#,
            "[]",
            "{",
            "",
        ] {
            assert!(!same(base, other), "{other}");
        }
    }

    #[test]
    fn values_compare_past_their_spelling() {
        assert!(same(
            r#"{"a":{"x":1,"y":"A"}}"#,
            r#"{"a":{"y":"\u0041","x":1}}"#
        ));
        assert!(!same(r#"{"a":[1,2]}"#, r#"{"a":[2,1]}"#));
        assert!(!same(r#"{"a":1}"#, r#"{"a":1.0}"#));
        assert!(same(r#"{"a":1.5}"#, r#"{"a":15e-1}"#));
        assert!(same(r#"{"a":1,"a":2}"#, r#"{"a":1, "a":2}"#));
        assert!(!same(r#"{"a":1,"a":2}"#, r#"{"a":2,"a":1}"#));
    }

    #[test]
    fn deep_documents_do_not_use_the_stack() {
        let deep = |space: &str| {
            let depth = 200_000;
            format!(
                r#"{{"a":{}{space}{}}}"#,
                "[".repeat(depth),
                "]".repeat(depth)
            )
        };
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                assert!(same(&deep(""), &deep("")));
                assert!(!same(&deep(""), &deep(" ")));
                assert!(!index_succeeded(deep("").as_bytes()));
                assert_eq!(result_summary(deep("").as_bytes()), None);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn job_args_keep_their_member_order() {
        let mut args = JobArgs {
            repo_path: "/q\"\u{1f}é".into(),
            doc_candidates: Some(true),
            policy: vec![("k".into(), "5".into())],
            name: Some("n".into()),
            watch: None,
        };
        assert_eq!(
            args.write(),
            concat!(
                r#"{"repo_path":"/q\"\u001Fé","doc_candidates":true,"#,
                r#""_cbm_index_policy":{"k":"5"},"_cbm_background":true,"#,
                r#""name":"n"}"#
            )
        );
        args.repo_path = "/r".into();
        args.name = None;
        args.watch = Some(WatchOptions {
            mode: Some("fast".into()),
            persistence: true,
            doc_candidates: Some(false),
        });
        assert_eq!(
            args.write(),
            concat!(
                r#"{"repo_path":"/r","_cbm_index_policy":{"k":"5"},"#,
                r#""_cbm_background":true,"mode":"fast","persistence":true,"#,
                r#""doc_candidates":false}"#
            )
        );
    }

    #[test]
    fn watch_options_ignore_other_types() {
        assert_eq!(
            WatchOptions::read(
                br#"{"mode":"fast","persistence":true,"doc_candidates":false}"#
            ),
            Some(WatchOptions {
                mode: Some("fast".into()),
                persistence: true,
                doc_candidates: Some(false),
            })
        );
        assert_eq!(
            WatchOptions::read(
                br#"{"mode":1,"persistence":"x","doc_candidates":null}"#
            ),
            Some(WatchOptions::default())
        );
        assert_eq!(WatchOptions::read(b"[]"), None);
    }

    #[test]
    fn responses_are_classified() {
        for (response, succeeded) in [
            (r#"{"content":[]}"#, true),
            (r#"{"content":[],"isError":false}"#, true),
            (r#"{"content":[],"isError":true}"#, false),
            (r#"{"content":[],"isError":null}"#, false),
            (r#"{"content":{}}"#, false),
            ("[]", false),
            ("", false),
        ] {
            assert_eq!(index_succeeded(response.as_bytes()), succeeded);
        }
        assert!(jsonrpc_succeeded(br#"{"id":1,"result":null}"#));
        assert!(!jsonrpc_succeeded(br#"{"result":{},"error":{}}"#));
        assert!(!jsonrpc_succeeded(b"nope"));
    }

    #[test]
    fn summary_never_splits_a_character() {
        let text = format!("{}é tail", "x".repeat(510));
        let response = format!(r#"{{"content":[{{"text":"{text}"}}]}}"#);
        assert_eq!(result_summary(response.as_bytes()), Some("x".repeat(510)));
        assert_eq!(result_summary(br#"{"content":[]}"#), None);
        assert_eq!(result_summary(br#"{"content":[{"text":1}]}"#), None);
    }
}
