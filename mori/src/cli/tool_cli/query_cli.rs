//! Tool flags and help, parsed by a clap command built from the tool schema.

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

use clap::builder::{PossibleValuesParser, ValueParser};
use clap::error::ErrorKind;
use clap::{Arg, ArgAction, Command};
use serde::Deserialize;
use serde::de::{MapAccess, Visitor};
use serde_json::value::RawValue;
use std::ffi::OsString;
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

const AFTER_HELP: &str = "Arguments can also come from a JSON file or stdin:
  mori cli <tool> --args-file <path-to-json>
  echo '<json>' | mori cli <tool>

Before the tool name, --json prints the raw MCP result envelope.";

/// The clap command for one tool, and its typed fields as (name, type).
/// The fields are `None` when the schema has no readable properties.
pub(super) fn command(
    tool: &str,
    schema: Option<&str>,
) -> (Command, Option<Vec<(String, String)>>) {
    let command = Command::new(tool.to_owned())
        .bin_name(format!("mori cli {tool}"))
        .no_binary_name(true)
        .after_help(AFTER_HELP);
    let schema = schema.and_then(|s| serde_json::from_str::<Schema>(s).ok());
    let Some(props) = schema.as_ref().and_then(Schema::properties) else {
        return (command, None);
    };
    let required = schema.and_then(|s| s.required);
    let display = |v: &Value| {
        v.as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| v.to_string())
    };
    let mut fields = Vec::new();
    let mut args = Vec::new();
    for (name, p) in props.0 {
        let Some(kind) = p.get("type").and_then(Value::as_str) else {
            continue;
        };
        let choices = p
            .get("enum")
            .and_then(Value::as_array)
            .filter(|choices| kind == "string" && !choices.is_empty())
            .and_then(|choices| {
                choices
                    .iter()
                    .map(|choice| choice.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            });
        let arg = Arg::new(name.clone())
            .long(name.replace('_', "-"))
            .action(ArgAction::Append)
            .value_name(kind.to_owned())
            .value_parser(ValueParser::os_string());
        // A bare flag is true for a boolean and "" for other scalars.
        let arg = match (kind, choices) {
            (_, Some(choices)) => arg
                .num_args(1)
                .value_parser(PossibleValuesParser::new(choices)),
            ("array", _) => arg.num_args(1),
            ("boolean", _) => arg.num_args(0..=1).default_missing_value("true"),
            _ => arg.num_args(0..=1).default_missing_value(""),
        };
        // The tool applies its own defaults and required checks, so a clap
        // default or requirement would change the arguments it receives.
        let mut help = p
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if required
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|required| {
                required.iter().any(|v| v.as_str() == Some(&name))
            })
        {
            help.push_str(" [required]");
        }
        if let Some(default) = p.get("default") {
            help.push_str(&format!(" [default: {}]", display(default)));
        }
        args.push(arg.help(help.trim_start().to_owned()));
        fields.push((name, kind.to_owned()));
    }
    (command.args(args), Some(fields))
}

fn os(bytes: Vec<u8>) -> Option<OsString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes).ok().map(Into::into)
    }
}

fn json_string(value: &[u8]) -> Option<Value> {
    std::str::from_utf8(value).ok().map(Value::from)
}

fn array_items(value: &[u8]) -> Option<Vec<Value>> {
    if value.starts_with(b"[")
        && let Ok(Value::Array(mut items)) = serde_json::from_slice(value)
    {
        // The tools read C strings, which end at the first NUL.
        for item in &mut items {
            if let Value::String(s) = item {
                s.truncate(s.find('\0').unwrap_or(s.len()));
            }
        }
        return Some(items);
    }
    Some(vec![json_string(value)?])
}

fn scalar(kind: &str, value: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(value).ok();
    match kind {
        "boolean" => Some(Value::from(matches!(value, b"true" | b"1" | b"yes"))),
        "integer" => match text.and_then(decimal) {
            Some(number) => Some(Value::from(number)),
            None => json_string(value),
        },
        "number" => match text.and_then(floating) {
            Some(number) => serde_json::Number::from_f64(number).map(Into::into),
            None => json_string(value),
        },
        _ => json_string(value),
    }
}

/// The JSON arguments a tool takes, from its command-line flags. The error is
/// clap's rendered usage error.
pub(super) fn build_args_bytes<'a>(
    tool: &[u8],
    schema: Option<&str>,
    flags: impl Iterator<Item = &'a [u8]>,
) -> Result<Vec<u8>, String> {
    let (mut command, fields) = command(&String::from_utf8_lossy(tool), schema);
    let mut refuse = |kind, message: String| {
        command.error(kind, message).render().to_string()
    };
    let invalid = |name: &str| format!("invalid value for '--{name}'");
    // clap cannot pair `--key -value`, stop at `--` without a positional, or
    // accept a flag it was not told about, so each flag is paired with its
    // value here. clap then sees `--key=value` or a bare `--key`.
    let mut flags = flags.peekable();
    let mut given: Vec<(&[u8], Option<&[u8]>)> = Vec::new();
    while let Some(flag) = flags.next() {
        if flag == b"--" {
            break;
        }
        let Some(flag) = flag.strip_prefix(b"--") else {
            return Err(refuse(
                ErrorKind::UnknownArgument,
                format!(
                    "unexpected argument '{}' (expected --flag value)",
                    String::from_utf8_lossy(flag)
                ),
            ));
        };
        given.push(if let Some(eq) = flag.iter().position(|b| *b == b'=') {
            (&flag[..eq], Some(&flag[eq + 1..]))
        } else if flags.peek().is_some_and(|next| !next.starts_with(b"--")) {
            (flag, flags.next())
        } else {
            (flag, None)
        });
    }
    let mut out: Vec<(String, Value)> = Vec::new();
    let Some(fields) = fields else {
        // Without a schema there is nothing to build a command from, so
        // every flag passes through as a string for the tool to judge.
        for (key, value) in given {
            let name = String::from_utf8_lossy(key).replace('-', "_");
            let value = json_string(value.unwrap_or_default())
                .filter(|_| std::str::from_utf8(key).is_ok())
                .ok_or_else(|| refuse(ErrorKind::InvalidUtf8, invalid(&name)))?;
            out.push((name, value));
        }
        return Ok(object(&out));
    };
    let mut tokens = Vec::new();
    for (key, value) in given {
        let mut token = b"--".to_vec();
        token.extend(key.iter().map(|b| if *b == b'_' { b'-' } else { *b }));
        if let Some(value) = value {
            token.push(b'=');
            token.extend_from_slice(value);
        }
        let name = String::from_utf8_lossy(&token).into_owned();
        tokens.push(os(token).ok_or_else(|| {
            refuse(
                ErrorKind::InvalidUtf8,
                format!("'{name}' is not valid UTF-8"),
            )
        })?);
    }
    let matches = command
        .try_get_matches_from_mut(tokens)
        .map_err(|error| error.render().to_string())?;
    let mut values = Vec::new();
    for (name, kind) in &fields {
        if let (Some(indices), Some(raws)) =
            (matches.indices_of(name), matches.get_raw(name))
        {
            values
                .extend(indices.zip(raws).map(|(i, raw)| (i, name, kind, raw)));
        }
    }
    values.sort_by_key(|(index, ..)| *index);
    for (_, name, kind, raw) in values {
        let raw = raw.as_encoded_bytes();
        let value = if kind == "array" {
            array_items(raw).map(Value::Array)
        } else {
            scalar(kind, raw)
        };
        let Some(value) = value else {
            let flag = name.replace('_', "-");
            return Err(command
                .error(ErrorKind::InvalidValue, invalid(&flag))
                .render()
                .to_string());
        };
        match (value, out.iter_mut().find(|(key, _)| key == name)) {
            (Value::Array(items), Some((_, Value::Array(existing)))) => {
                existing.extend(items);
            }
            (value, _) => out.push((name.clone(), value)),
        }
    }
    Ok(object(&out))
}

// A repeated scalar flag is written once per occurrence, as the tools expect.
fn object(fields: &[(String, Value)]) -> Vec<u8> {
    let mut args = vec![b'{'];
    for (key, value) in fields {
        if args.len() > 1 {
            args.push(b',');
        }
        args.extend(Value::from(key.as_str()).to_string().into_bytes());
        args.push(b':');
        args.extend(value.to_string().into_bytes());
    }
    args.push(b'}');
    args
}

#[cfg(test)]
pub(super) fn build_args<'a>(
    tool: &str,
    schema: Option<&str>,
    flags: impl Iterator<Item = &'a str>,
) -> Result<Vec<u8>, String> {
    build_args_bytes(tool.as_bytes(), schema, flags.map(str::as_bytes))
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
    command(tool, Some(schema)).0.render_help().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_c_integer_coercion() {
        assert_eq!(decimal(" \x0b\t+42"), Some(42));
        assert_eq!(decimal("999999999999999999999999"), Some(c_long::MAX));
        assert_eq!(decimal("-999999999999999999999999"), Some(c_long::MIN));
        assert_eq!(decimal("1 "), None);
        assert_eq!(decimal("0x2"), None);
        assert_eq!(decimal("999999999999999999999999x"), None);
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
    fn tool_help_lists_schema_flags() {
        let schema = r#"{"properties":{"repo_path":{"type":"string","description":"Repository root"},"mode":{"type":"string","enum":["full","fast"],"default":"full"},"limit":{"type":"integer","default":50},"paths":{"type":"array"},"force":{"type":"boolean"}},"required":["repo_path"]}"#;
        let help = tool_help("index_repository", schema);
        for line in [
            "Usage: mori cli index_repository [OPTIONS]",
            "--repo-path [<string>]  Repository root [required]",
            "--mode <string>         [default: full] [possible values: full, fast]",
            "--limit [<integer>]     [default: 50]",
            "--paths <array>",
            "--force [<boolean>]",
            "mori cli <tool> --args-file <path-to-json>",
        ] {
            assert!(help.contains(line), "{line}\n{help}");
        }
    }
    #[test]
    fn misspelled_flag_names_the_close_one() {
        let schema = r#"{"properties":{"depth":{"type":"integer"}}}"#;
        let error =
            build_args("trace_path", Some(schema), ["--dept", "1"].into_iter())
                .unwrap_err();
        assert!(
            error.contains("unexpected argument '--dept' found"),
            "{error}"
        );
        assert!(error.contains("a similar argument exists: '--depth'"));
        assert!(error.contains("Usage: mori cli trace_path"));
    }
    #[test]
    fn enumerated_flag_refuses_other_values() {
        let schema = r#"{"properties":{"mode":{"type":"string","enum":["full","fast"]}}}"#;
        for flags in [&["--mode", "bogus"][..], &["--mode"], &["--mode="]] {
            let error = build_args(
                "index_repository",
                Some(schema),
                flags.iter().copied(),
            )
            .unwrap_err();
            assert!(error.contains("[possible values: full, fast]"), "{error}");
        }
    }
}

#[cfg(test)]
#[path = "query_cli_test.rs"]
mod table_tests;
