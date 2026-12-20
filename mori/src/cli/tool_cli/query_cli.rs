//! Schema-driven flag arguments and tool help.

use std::ffi::c_long;

use serde_json::Value;

fn decimal(value: &str) -> Option<c_long> {
    // The C CLI uses strtol in base 10. It accepts leading C whitespace
    // and saturates on overflow, but a trailing byte makes the value a string.
    let number = value
        .trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == '\x0b');
    let digits = number.strip_prefix(['+', '-']).unwrap_or(number);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(number.parse().unwrap_or_else(|_| {
        if number.starts_with('-') {
            c_long::MIN
        } else {
            c_long::MAX
        }
    }))
}

use serde::Deserialize;
use serde::de::{MapAccess, Visitor};
use serde_json::value::RawValue;
use std::fmt;

#[derive(Default)]
struct Properties(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Properties {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Ordered;
        impl<'de> Visitor<'de> for Ordered {
            type Value = Properties;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("properties object")
            }
            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Properties, M::Error> {
                let mut props = Vec::new();
                while let Some(pair) = map.next_entry()? {
                    props.push(pair);
                }
                Ok(Properties(props))
            }
        }
        d.deserialize_map(Ordered)
    }
}

#[derive(Deserialize)]
struct Schema<'a> {
    #[serde(borrow)]
    properties: Option<&'a RawValue>,
    required: Option<Value>,
}
impl Schema<'_> {
    fn properties(&self) -> Option<Properties> {
        serde_json::from_str(self.properties?.get()).ok()
    }
}

fn edit_distance(a: &[u8], b: &[u8]) -> usize {
    if a.len() >= 128 || b.len() >= 128 {
        return 128;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut row = prev.clone();
    for (i, x) in a.iter().copied().enumerate() {
        row[0] = i + 1;
        for (j, y) in b.iter().copied().enumerate() {
            row[j + 1] = (prev[j + 1] + 1)
                .min(row[j] + 1)
                .min(prev[j] + usize::from(x != y));
        }
        std::mem::swap(&mut row, &mut prev);
    }
    prev[b.len()]
}

fn truncate(text: &str, max: usize) -> &str {
    {
        let mut end = max.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    }
}

fn floating(value: &str) -> Option<f64> {
    use std::ffi::{CString, c_char};
    unsafe extern "C" {
        fn strtod(s: *const c_char, end: *mut *mut c_char) -> f64;
    }
    let value = CString::new(value).ok()?;
    let mut end = std::ptr::null_mut();
    // SAFETY: value is a NUL-terminated string and end is writable.
    let number = unsafe { strtod(value.as_ptr(), &mut end) };
    if end.cast_const() == value.as_ptr().wrapping_add(value.as_bytes().len())
        && !value.as_bytes().is_empty()
    {
        Some(number)
    } else {
        None
    }
}

// C error buffers truncate bytes even when the argument is not valid UTF-8.
fn message(parts: &[&[u8]], max: usize) -> Vec<u8> {
    parts
        .iter()
        .flat_map(|part| part.iter().copied())
        .take(max)
        .collect()
}

fn json_string(value: &[u8]) -> Result<Value, Vec<u8>> {
    std::str::from_utf8(value)
        .map(Value::from)
        .map_err(|_| Vec::new())
}

pub(super) fn build_args_bytes<'a>(
    tool: &[u8],
    schema: Option<&str>,
    flags: impl Iterator<Item = &'a [u8]>,
) -> Result<Vec<u8>, Vec<u8>> {
    let schema = schema.and_then(|s| serde_json::from_str::<Schema>(s).ok());
    let props = schema.as_ref().and_then(Schema::properties);
    let mut flags = flags.peekable();
    let mut fields: Vec<(String, Value)> = Vec::new();
    while let Some(flag) = flags.next() {
        if flag == b"--" {
            break;
        }
        let Some(flag) = flag.strip_prefix(b"--") else {
            return Err(message(
                &[b"unexpected argument '", flag, b"' (expected --flag value)"],
                511,
            ));
        };
        let (key, value) = if let Some(eq) = flag.iter().position(|b| *b == b'=')
        {
            (&flag[..eq], Some(&flag[eq + 1..]))
        } else if flags.peek().is_some_and(|next| !next.starts_with(b"--")) {
            (flag, flags.next())
        } else {
            (flag, None)
        };
        let key: Vec<u8> = key
            .iter()
            .take(255)
            .map(|b| if *b == b'-' { b'_' } else { *b })
            .collect();
        let kind = props
            .as_ref()
            .and_then(|p| p.0.iter().find(|(name, _)| name.as_bytes() == key))
            .and_then(|(_, p)| p.get("type"))
            .and_then(Value::as_str);
        if let (Some(props), None) = (&props, kind) {
            let close = props
                .0
                .iter()
                .map(|(name, _)| (name, edit_distance(&key, name.as_bytes())))
                .min_by_key(|(_, d)| *d)
                .filter(|(_, d)| *d <= (key.len() / 2).max(2));
            let suggestion = close.map_or_else(Vec::new, |(s, _)| {
                message(
                    &[
                        b" (did you mean --",
                        s.replace('_', "-").as_bytes(),
                        b"?)",
                    ],
                    255,
                )
            });
            let kebab: Vec<_> = key
                .iter()
                .map(|b| if *b == b'_' { b'-' } else { *b })
                .collect();
            return Err(message(
                &[
                    b"unknown flag --",
                    &kebab,
                    b" for this tool",
                    &suggestion,
                    " — run 'cli ".as_bytes(),
                    tool,
                    b" --help' for the supported flags",
                ],
                511,
            ));
        }
        let key = String::from_utf8(key).map_err(|_| Vec::new())?;
        let text = value.unwrap_or_default();
        if kind == Some("array") {
            let Some(value) = value else {
                return Err(message(
                    &[b"flag --", key.as_bytes(), b" requires a value"],
                    511,
                ));
            };
            let elements = if value.starts_with(b"[") {
                match serde_json::from_slice::<Value>(value) {
                    Ok(Value::Array(mut elements)) => {
                        for item in &mut elements {
                            if let Value::String(s) = item {
                                s.truncate(s.find('\0').unwrap_or(s.len()));
                            }
                        }
                        elements
                    }
                    _ => vec![json_string(value)?],
                }
            } else {
                vec![json_string(value)?]
            };
            if let Some((_, Value::Array(existing))) =
                fields.iter_mut().find(|(name, _)| *name == key)
            {
                existing.extend(elements);
            } else {
                fields.push((key, Value::Array(elements)));
            }
            continue;
        }
        let typed_value = match kind {
            Some("boolean") => Value::from(matches!(
                value,
                None | Some(b"true" | b"1" | b"yes")
            )),
            Some("integer") => {
                match std::str::from_utf8(text).ok().and_then(decimal) {
                    Some(number) => Value::from(number),
                    None => json_string(text)?,
                }
            }
            Some("number") => {
                match std::str::from_utf8(text).ok().and_then(floating) {
                    Some(number) => Value::Number(
                        serde_json::Number::from_f64(number)
                            .ok_or_else(Vec::new)?,
                    ),
                    None => json_string(text)?,
                }
            }
            _ => json_string(text)?,
        };
        fields.push((key, typed_value));
    }
    let mut args = vec![b'{'];
    for (key, value) in fields {
        if args.len() > 1 {
            args.push(b',');
        }
        serde_json::to_writer(&mut args, &key).map_err(|_| Vec::new())?;
        args.push(b':');
        serde_json::to_writer(&mut args, &value).map_err(|_| Vec::new())?;
    }
    args.push(b'}');
    Ok(args)
}

#[cfg(test)]
pub(super) fn build_args<'a>(
    tool: &str,
    schema: Option<&str>,
    flags: impl Iterator<Item = &'a str>,
) -> Result<Vec<u8>, String> {
    build_args_bytes(tool.as_bytes(), schema, flags.map(str::as_bytes))
        .map_err(|error| String::from_utf8_lossy(&error).into_owned())
}

pub(super) fn stdin_allowed(schema: &str, kind: i32) -> bool {
    if kind == 0 {
        return false;
    }
    let Ok(schema) = serde_json::from_str::<Value>(schema) else {
        return true;
    };
    let accepts = schema
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|p| !p.is_empty());
    let requires = schema
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|p| !p.is_empty());
    accepts && (requires || kind == 1)
}

pub(super) fn tool_help(tool: &str, schema: &str) -> String {
    use std::fmt::Write;
    let mut output = format!(
        "Usage:\n  mori cli {tool} --flag value [--flag2 value2 ...]\n  mori cli {tool} --args-file <path-to-json>\n  echo '<json>' | mori cli {tool}\n  mori cli {tool} '<raw-json-args>'\n\nFlags:\n"
    );
    let Ok(schema) = serde_json::from_str::<Schema>(schema) else {
        return output;
    };
    let Some(props) = schema.properties() else {
        return output;
    };
    let display = |v: &Value| {
        v.as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| v.to_string())
    };
    for (name, p) in props.0 {
        let flag = truncate(&name, 255).replace('_', "-");
        let kind = p.get("type").and_then(Value::as_str).unwrap_or("string");
        let kind = p
            .get("enum")
            .and_then(Value::as_array)
            .filter(|choices| !choices.is_empty())
            .map_or_else(
                || kind.to_owned(),
                |choices| {
                    choices.iter().map(display).collect::<Vec<_>>().join("|")
                },
            );
        let _ = write!(output, "  --{flag} <{kind}>");
        if schema
            .required
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|required| {
                required.iter().any(|v| v.as_str() == Some(&name))
            })
        {
            output.push_str(" [required]");
        }
        if let Some(default) = p.get("default") {
            let _ = write!(output, " [default: {}]", display(default));
        }
        if let Some(desc) = p
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let _ = write!(output, "  {desc}");
        }
        output.push('\n');
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = r#"{
      "properties": {
        "query": {"type": "string"},
        "project": {"type": "string"},
        "max_rows": {"type": "integer"},
        "offset": {"type": "integer"},
        "include_details": {"type": "boolean"},
        "future_field": {"type": "array"}
      }
    }"#;

    fn parse(flags: &[&str]) -> Option<String> {
        build_args("query_graph", Some(SCHEMA), flags.iter().copied())
            .ok()
            .map(|json| String::from_utf8(json).unwrap())
    }

    #[test]
    fn preserves_aliases_values_and_duplicate_keys() {
        assert_eq!(
            parse(&[
                "--project=desk",
                "--query",
                "MATCH (n) WHERE n.name = \"Mori\" RETURN n",
                "--max-rows=+7",
                "--max_rows",
                "-4",
                "--offset",
                "--",
                "--ignored",
            ]),
            Some(
                r#"{"project":"desk","query":"MATCH (n) WHERE n.name = \"Mori\" RETURN n","max_rows":7,"max_rows":-4,"offset":""}"#
                    .into()
            ),
        );
        assert_eq!(
            parse(&["--query=--value", "--project"]),
            Some(r#"{"query":"--value","project":""}"#.into()),
        );
    }

    #[test]
    fn matches_c_integer_coercion() {
        assert_eq!(decimal(" \x0b\t+42"), Some(42));
        assert_eq!(decimal("999999999999999999999999"), Some(c_long::MAX));
        assert_eq!(decimal("-999999999999999999999999"), Some(c_long::MIN));
        assert_eq!(decimal("1 "), None);
        assert_eq!(decimal("0x2"), None);
        assert_eq!(decimal("999999999999999999999999x"), None);
        assert_eq!(parse(&["--offset=1 "]), Some(r#"{"offset":"1 "}"#.into()),);
    }

    #[test]
    fn matches_c_boolean_coercion() {
        assert_eq!(
            parse(&["--include-details"]),
            Some(r#"{"include_details":true}"#.into()),
        );
        for (value, expected) in [
            ("true", true),
            ("1", true),
            ("yes", true),
            ("", false),
            ("false", false),
            ("0", false),
            ("TRUE", false),
            ("arbitrary", false),
        ] {
            let flag = format!("--include_details={value}");
            let expected = format!(r#"{{"include_details":{expected}}}"#);
            assert_eq!(parse(&[&flag]), Some(expected), "{flag}");
        }
    }

    #[test]
    fn reports_diagnostics_and_handles_array_values() {
        assert_eq!(parse(&["--max-row=1"]), None);
        assert_eq!(parse(&["--project=desk", "unexpected"]), None);
        assert_eq!(parse(&["--future-field"]), None);
        assert_eq!(
            parse(&["--future-field=["]),
            Some(r#"{"future_field":["["]}"#.into())
        );
        assert_eq!(
            parse(&["--future-field=[1]"]),
            Some(r#"{"future_field":[1]}"#.into())
        );
    }

    #[test]
    fn combines_repeated_array_flags_in_input_order() {
        assert_eq!(
            parse(&[
                "--future-field=[]",
                "--project=desk",
                "--future_field",
                "first",
                r#"--future-field=["second","third"]"#,
                "--future-field=",
                "--project=other",
            ]),
            Some(
                r#"{"future_field":["first","second","third",""],"project":"desk","project":"other"}"#
                    .into()
            ),
        );
    }
}

#[cfg(test)]
mod tool_tests {
    use super::*;
    #[test]
    fn cli_zero_argument_tool_never_reads_stdin_issue1359() {
        for schema in [
            r#"{"type":"object","properties":{}}"#,
            r#"{"type":"object"}"#,
        ] {
            assert!(!stdin_allowed(schema, 2));
            assert!(!stdin_allowed(schema, 1));
        }
        let required = r#"{"type":"object","properties":{"p":{"type":"string"}},"required":["p"]}"#;
        assert!(stdin_allowed(required, 2));
        assert!(stdin_allowed(required, 1));
        assert!(!stdin_allowed(required, 0));
    }
    #[test]
    fn cli_optional_argument_tool_never_reads_stream_stdin() {
        let optional =
            r#"{"type":"object","properties":{"p":{"type":"string"}}}"#;
        assert!(!stdin_allowed(optional, 2));
        assert!(stdin_allowed(optional, 1));
        assert!(!stdin_allowed(optional, 0));
        let empty_required = r#"{"type":"object","properties":{"p":{"type":"string"}},"required":[]}"#;
        assert!(!stdin_allowed(empty_required, 2));
    }
    #[test]
    fn cli_print_tool_help_issue680() {
        let schema = r#"{"properties":{"format":{"type":"string","enum":["tree","json"],"default":"tree"},"detail":{"type":"string","enum":["ids","default"],"default":"default"}},"required":["detail"]}"#;
        assert!(tool_help("search_graph", schema).ends_with("  --format <tree|json> [default: tree]\n  --detail <ids|default> [required] [default: default]\n"));
    }
    #[test]
    fn cli_print_index_tool_help_choices() {
        let schema = r#"{"properties":{"mode":{"type":"string","enum":["full","moderate","fast","cross-repo-intelligence"],"default":"full"}}}"#;
        assert!(tool_help("index_repository", schema).contains(
            "--mode <full|moderate|fast|cross-repo-intelligence> [default: full]"
        ));
    }
    #[test]
    fn cli_build_args_json_unknown_flag_rejected() {
        let schema = r#"{"properties":{"depth":{"type":"integer"}}}"#;
        assert_eq!(
            build_args(
                "trace_path",
                Some(schema),
                ["--max-depth", "1"].into_iter()
            )
            .unwrap_err(),
            "unknown flag --max-depth for this tool (did you mean --depth?) — run 'cli trace_path --help' for the supported flags"
        );
    }
}

#[cfg(test)]
#[path = "query_cli_test.rs"]
mod parity_tests;
