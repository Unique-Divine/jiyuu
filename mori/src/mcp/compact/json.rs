use super::{header, text};
use crate::decorator_tags::json::{Value, parse, write_value};
use std::fmt::Write;

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn scalar(out: &mut String, value: &Value) {
    match value {
        Value::Str(s) => text(out, s.as_bytes(), false),
        Value::Object(_) | Value::Array(_) => encoded(out, value),
        _ => {
            let mut bytes = Vec::new();
            write_value(&mut bytes, value);
            out.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
}

fn encoded(out: &mut String, value: &Value) {
    let mut bytes = Vec::new();
    write_value(&mut bytes, value);
    text(out, &bytes, false);
}

fn block(out: &mut String, s: &str, depth: usize) {
    out.push_str(if s.ends_with("\n\n") {
        "|+\n"
    } else if s.ends_with('\n') {
        "|\n"
    } else {
        "|-\n"
    });
    for line in s.split_terminator('\n') {
        indent(out, depth + 1);
        for c in line.chars() {
            if c != '\t' && c.is_ascii_control() {
                let _ = write!(out, "\\u{:04x}", c as u32);
            } else {
                out.push(c);
            }
        }
        out.push('\n');
    }
}

fn columns(items: &[Value]) -> Option<Vec<&[u8]>> {
    let Value::Object(first) = items.first()? else {
        return None;
    };
    if first.is_empty()
        || !items.iter().all(|item| {
            matches!(item,Value::Object(row) if row.len()==first.len())
                && first.iter().all(|(k, _)| item.get(k).is_some())
        })
    {
        return None;
    }
    Some(first.iter().map(|(k, _)| k.as_bytes()).collect())
}

fn array(out: &mut String, key: &str, items: &[Value], depth: usize) {
    if let Some(cols) = columns(items) {
        header(out, key.as_bytes(), items.len() as i32, &cols);
        for row in items {
            indent(out, depth + 1);
            for (i, key) in cols.iter().enumerate() {
                if i != 0 {
                    out.push(' ');
                }
                if let Ok(k) = str::from_utf8(key)
                    && let Some(cell) = row.get(k)
                {
                    scalar(out, cell);
                }
            }
            out.push('\n');
        }
        return;
    }
    text(out, key.as_bytes(), true);
    let _ = writeln!(out, ": {}", items.len());
    for item in items {
        match item {
            Value::Object(fields) => {
                indent(out, depth + 1);
                out.push_str("-\n");
                for (k, v) in fields {
                    field(out, k, v, depth + 2);
                }
            }
            Value::Array(_) => field(out, "-", item, depth + 1),
            _ => {
                indent(out, depth + 1);
                out.push_str("- ");
                scalar(out, item);
                out.push('\n');
            }
        }
    }
}

fn field(out: &mut String, key: &str, value: &Value, depth: usize) {
    indent(out, depth);
    if depth >= 32 {
        text(out, key.as_bytes(), true);
        out.push_str(": ");
        encoded(out, value);
        out.push('\n');
        return;
    }
    if let Value::Array(items) = value {
        return array(out, key, items, depth);
    }
    text(out, key.as_bytes(), true);
    match value {
        Value::Object(fields) => {
            out.push_str(":\n");
            for (k, v) in fields {
                field(out, k, v, depth + 1);
            }
        }
        Value::Str(s) if !s.contains('\0') && s.contains(['\n', '\r']) => {
            out.push_str(": ");
            block(out, s, depth);
        }
        _ => {
            out.push_str(": ");
            scalar(out, value);
            out.push('\n');
        }
    }
}

fn render(raw: &[u8]) -> Option<String> {
    let root = parse(raw)?;
    let mut out = String::new();
    match &root {
        Value::Object(fields) => {
            for (k, v) in fields {
                field(&mut out, k, v, 0);
            }
        }
        Value::Array(items) => array(&mut out, "items", items, 0),
        _ => {
            out.push_str("value: ");
            scalar(&mut out, &root);
            out.push('\n');
        }
    }
    Some(out)
}

pub(crate) fn tree(raw: &[u8]) -> Option<String> {
    // Protocol threads have 256 KiB. Include parser and recursive drop in the larger stack.
    if raw
        .iter()
        .filter(|b| matches!(b, b'[' | b'{'))
        .take(17)
        .count()
        <= 16
    {
        return render(raw);
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn_scoped(scope, || render(raw))
            .ok()?
            .join()
            .ok()?
    })
}

#[test]
fn nested_table_on_protocol_stack() {
    let result = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let input = format!("{}0{}", "[".repeat(512), "]".repeat(512));
            tree(input.as_bytes()).is_some()
        })
        .unwrap()
        .join()
        .unwrap();
    assert!(result);
}

#[test]
fn real_ties_round_to_even() {
    assert_eq!(
        tree(b"1000000000000000.2").as_deref(),
        Some("value: 1000000000000000.2\n")
    );
}

#[test]
fn rejects_inputs_beyond_the_shared_parser_limit() {
    let input = format!("{}0{}", "[".repeat(4097), "]".repeat(4097));
    assert!(tree(input.as_bytes()).is_none());
}
