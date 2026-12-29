//! Named array elements and their contiguous descendant tables.

use super::syntax::{
    Key, Strings, assignment, header, lines, newline, overlaps, payload_start,
    single, validate_strings,
};
use super::{Edit, Error, Output, Result};

pub(super) enum Operation<'a> {
    InstallExact(&'a [u8]),
    RemoveExact(&'a [u8]),
}

/// The body holds single-key, single-line assignments without duplicates,
/// and one of them sets `identity_key` to `identity`.
pub(super) fn validate_body(
    operation: &Operation<'_>,
    identity_key: &[u8],
    identity: &[u8],
) -> Result<()> {
    let (Operation::InstallExact(body) | Operation::RemoveExact(body)) =
        *operation;
    validate_strings(body)?;
    let mut keys: Vec<Key> = Vec::new();
    let mut has_identity = false;
    for line in lines(body, 0..body.len()) {
        if header(body, line)?.is_some() {
            return Err(Error);
        }
        if !line.significant(body) {
            continue;
        }
        let entry = assignment(body, line)?.ok_or(Error)?;
        if entry.multiline || entry.key.len() != 1 || keys.contains(&entry.key) {
            return Err(Error);
        }
        if single(&entry.key, identity_key) {
            if entry.string_value()? != identity {
                return Err(Error);
            }
            has_identity = true;
        }
        keys.push(entry.key);
    }
    if has_identity { Ok(()) } else { Err(Error) }
}

#[derive(Default)]
struct Target {
    start: usize,
    direct_significant_end: usize,
    last_significant_end: usize,
    descendants: bool,
    identity_matches: Option<bool>,
}

fn finish(
    current: &mut Option<Target>,
    matched: &mut Option<Target>,
) -> Result<()> {
    if let Some(current) = current.take()
        && current.identity_matches.ok_or(Error)?
        && matched.replace(current).is_some()
    {
        return Err(Error);
    }
    Ok(())
}

fn scan(
    data: &[u8],
    table: &[u8],
    identity_key: &[u8],
    identity: &[u8],
) -> Result<Option<Target>> {
    let root = vec![table.to_vec()];
    let mut matched = None;
    let mut current = None::<Target>;
    let mut strings = Strings::default();
    let mut at_root = true;
    for line in lines(data, 0..data.len()) {
        let multiline = strings.in_multiline();
        strings.scan(data, line)?;
        if !multiline && let Some(header) = header(data, line)? {
            at_root = false;
            if header.key == root {
                if !header.array {
                    return Err(Error);
                }
                finish(&mut current, &mut matched)?;
                current = Some(Target {
                    start: line.edit_start(data),
                    direct_significant_end: line.end,
                    last_significant_end: line.end,
                    ..Target::default()
                });
            } else if header.key.starts_with(&root) {
                let target = current.as_mut().ok_or(Error)?;
                target.descendants = true;
                target.last_significant_end = line.end;
            } else {
                finish(&mut current, &mut matched)?;
            }
            continue;
        }
        if let Some(target) = &mut current {
            let significant = line.significant(data);
            if significant {
                target.last_significant_end = line.end;
                if !target.descendants {
                    target.direct_significant_end = line.end;
                }
            }
            if !multiline {
                let entry = assignment(data, line)?;
                if significant && entry.is_none() {
                    return Err(Error);
                }
                if !target.descendants
                    && let Some(entry) = entry
                    && single(&entry.key, identity_key)
                    && target
                        .identity_matches
                        .replace(entry.string_value()? == identity)
                        .is_some()
                {
                    return Err(Error);
                }
            }
        } else if at_root
            && !multiline
            && let Some(entry) = assignment(data, line)?
            && overlaps(&entry.key, &root)
        {
            return Err(Error);
        }
    }
    strings.finish()?;
    finish(&mut current, &mut matched)?;
    Ok(matched)
}

fn render(
    out: &mut Output,
    table: &[u8],
    body: &[u8],
    newline: &[u8],
) -> Result<()> {
    out.append(b"[[")?;
    out.append(table)?;
    out.append(b"]]")?;
    out.append(newline)?;
    out.normalized(body, newline)?;
    if !body.is_empty() && !body.ends_with(b"\n") {
        out.append(newline)?;
    }
    Ok(())
}

fn insert(
    data: &[u8],
    table: &[u8],
    body: &[u8],
    newline: &[u8],
) -> Result<Output> {
    let mut out = Output::start_append(data, newline)?;
    if data.len() > payload_start(data)
        && (out.len() < newline.len() * 2
            || &out[out.len() - newline.len() * 2..out.len() - newline.len()]
                != newline)
    {
        out.append(newline)?;
    }
    render(&mut out, table, body, newline)?;
    Ok(out)
}

pub(super) fn edit(
    data: &[u8],
    table: &[u8],
    identity_key: &[u8],
    identity: &[u8],
    operation: Operation<'_>,
) -> Result<Edit> {
    let target = scan(data, table, identity_key, identity)?;
    let newline = newline(data);
    let (Operation::InstallExact(body) | Operation::RemoveExact(body)) =
        operation;
    let remove = matches!(operation, Operation::RemoveExact(_));
    let Some(target) = target else {
        return if remove {
            Ok(Edit::Unchanged)
        } else {
            insert(data, table, body, newline).map(Edit::Write)
        };
    };
    if target.direct_significant_end != target.last_significant_end {
        return Ok(Edit::Foreign);
    }
    let mut expected = Output::default();
    render(&mut expected, table, body, newline)?;
    if data[target.start..target.direct_significant_end] != *expected {
        Ok(Edit::Foreign)
    } else if remove {
        Output::copy_without(data, target.start..target.last_significant_end)
            .map(Edit::Write)
    } else {
        Ok(Edit::Unchanged)
    }
}
