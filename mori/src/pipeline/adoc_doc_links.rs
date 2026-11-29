//! Resolve AsciiDoc includes and Antora Javadoc references.

use crate::native_doc_links::{
    BuildFile, Graph, Outcome, PATH_CAP, Reason, bounded, bytes, c_string,
    dirname, label, path, read_include, split_first, split_last, trunc, word,
};
use crate::native_graph_buffer::Node;
use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};
use std::{ptr, slice};

const EXPAND_PASSES: usize = 10;
const TAG_COUNT: usize = 16;
const TAG_CAP: usize = 128;

unsafe extern "C" {
    fn mori_adoc_links_indexable(filename: *const c_char) -> bool;
}

#[derive(Default)]
struct Component {
    root: Vec<u8>,
    name: Vec<u8>,
    attributes: Vec<(Vec<u8>, Vec<u8>)>,
    scans: Vec<Scan>,
}

struct Scan {
    dir: Vec<u8>,
    into: Vec<u8>,
}

struct Index {
    project: CString,
    repo: Option<Vec<u8>>,
    run_paths: Vec<Option<Vec<u8>>>,
    components: Vec<Component>,
    playbook: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Index {
    fn read_scope(&mut self, path: &[u8], scope: &[u8]) {
        let mut lines =
            scope.split(|&b| b == b'\n').filter(|line| !line.is_empty());
        lines.next();
        let mut component = match lines.next() {
            Some(b"C") => Some(Component {
                root: dirname(path).to_vec(),
                ..Default::default()
            }),
            Some(b"P") => None,
            _ => return,
        };
        for line in lines {
            let Some((key, value)) = split_first(line, b'\t') else {
                continue;
            };
            match (key, component.as_mut()) {
                (b"N", Some(component)) => component.name = value.to_vec(),
                (b"D", Some(component)) => component.scans.push(Scan {
                    dir: value.to_vec(),
                    into: Vec::new(),
                }),
                (b"I", Some(component)) => {
                    if let Some(scan) = component.scans.last_mut() {
                        scan.into = value.to_vec();
                    }
                }
                (b"A", component) => {
                    let Some((key, value)) = split_first(value, b'\t') else {
                        continue;
                    };
                    if let Some(component) = component {
                        component
                            .attributes
                            .push((key.to_vec(), value.to_vec()));
                    } else if !self.playbook.iter().any(|(name, _)| name == key)
                    {
                        self.playbook.push((key.to_vec(), value.to_vec()));
                    }
                }
                _ => {}
            }
        }
        if let Some(component) = component {
            self.components.push(component);
        }
    }

    fn component(&self, doc: &[u8]) -> Option<&Component> {
        let mut best: Option<&Component> = None;
        for component in &self.components {
            let separator: &[u8] =
                if component.root.is_empty() { b"" } else { b"/" };
            let prefix =
                bounded(&[&component.root, separator, b"modules/"], PATH_CAP);
            if doc.starts_with(&prefix)
                && best.is_none_or(|previous| {
                    component.root.len() > previous.root.len()
                })
            {
                best = Some(component);
            }
        }
        best
    }

    fn attribute<'a>(
        &'a self,
        component: &'a Component,
        key: &[u8],
    ) -> Option<&'a [u8]> {
        component
            .attributes
            .iter()
            .chain(&self.playbook)
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_slice())
    }

    fn expand(&self, component: &Component, value: &[u8]) -> Option<Vec<u8>> {
        if value.len() >= PATH_CAP {
            return None;
        }
        let mut current = value.to_vec();
        let mut undefined = false;
        for _ in 0..EXPAND_PASSES {
            let mut next = Vec::new();
            let mut changed = false;
            undefined = false;
            let mut i = 0;
            while i < current.len() {
                let mut replacement = None;
                if current[i] == b'{'
                    && (i == 0 || current[i - 1] != b'\\')
                    && current.get(i + 1).is_some_and(|&b| word(b))
                {
                    let key_start = i + 1;
                    let len = current[key_start..]
                        .iter()
                        .take_while(|&&b| word(b) || b == b'-')
                        .count();
                    let key_end = key_start + len;
                    if current.get(key_end) == Some(&b'}') {
                        replacement = self
                            .attribute(component, &current[key_start..key_end]);
                        undefined |= replacement.is_none();
                        if replacement.is_some() {
                            i = key_end;
                        }
                    }
                }
                if let Some(value) = replacement {
                    if next.len() + value.len() >= PATH_CAP {
                        return None;
                    }
                    next.extend_from_slice(value);
                    changed = true;
                } else {
                    next.push(current[i]);
                }
                if next.len() >= PATH_CAP {
                    return None;
                }
                i += 1;
            }
            current = next;
            if !changed {
                break;
            }
        }
        (!undefined).then_some(current)
    }

    fn target<'a>(
        &self,
        graph: &'a Graph,
        doc: &[u8],
        component: Option<&Component>,
        target: &[u8],
    ) -> Result<(Vec<u8>, &'a Node), Outcome> {
        if find(target, b"://").is_some() {
            return Err(Outcome::LOCAL);
        }
        if let (Some(component), Some((resource, target))) =
            (component, split_first(target, b'$'))
        {
            return self.resource(graph, doc, component, resource, target);
        }
        let relative = normalize(trunc(dirname(doc), PATH_CAP), target)
            .ok_or(Outcome::LOCAL)?;
        if let Some(file) = graph.file(&self.project, &relative) {
            return Ok((relative, file));
        }
        let parent = dirname(&relative);
        Err(
            if indexable(&relative)
                && !parent.is_empty()
                && graph.folder(parent).is_some()
            {
                Outcome::unresolved(Reason::Missing)
            } else {
                Outcome::LOCAL
            },
        )
    }

    fn resource<'a>(
        &self,
        graph: &'a Graph,
        doc: &[u8],
        component: &Component,
        resource: &[u8],
        target: &[u8],
    ) -> Result<(Vec<u8>, &'a Node), Outcome> {
        let resource = trunc(resource, PATH_CAP);
        let resource = split_last(resource, b'@')
            .map_or(resource, |(_, resource)| resource);
        let (module, family) = match split_last(resource, b':') {
            Some((prefix, family)) => {
                let module = match split_first(prefix, b':') {
                    Some((name, module))
                        if name == component.name.as_slice() =>
                    {
                        module
                    }
                    Some(_) => return Err(Outcome::LOCAL),
                    None => prefix,
                };
                (module, family)
            }
            None => {
                let start = component.root.len()
                    + usize::from(!component.root.is_empty());
                let module = doc
                    .get(start..)
                    .and_then(|doc| doc.strip_prefix(b"modules/"))
                    .and_then(|relative| split_first(relative, b'/'))
                    .map_or(b"ROOT".as_slice(), |(name, _)| {
                        trunc(name, PATH_CAP)
                    });
                (module, resource)
            }
        };
        let family_dir: &[u8] = match family {
            b"example" => b"examples",
            b"partial" => b"partials",
            b"page" => b"pages",
            b"image" => b"images",
            b"attachment" => b"attachments",
            _ => return Err(Outcome::unresolved(Reason::Unparseable)),
        };
        let virtual_path = bounded(
            &[b"modules/", module, b"/", family_dir, b"/", target],
            PATH_CAP,
        );
        if let Some(path) = normalize(&component.root, &virtual_path)
            && let Some(file) = graph.file(&self.project, &path)
        {
            return Ok((path, file));
        }
        for scan in &component.scans {
            let into = trim_end_slashes(trim_dot_slash(&scan.into));
            let Some(relative) = virtual_path
                .strip_prefix(into)
                .and_then(|suffix| suffix.strip_prefix(b"/"))
            else {
                continue;
            };
            if into.is_empty() {
                continue;
            }
            let relative = bounded(&[&scan.dir, b"/", relative], PATH_CAP);
            if let Some(path) = normalize(&component.root, &relative)
                && let Some(file) = graph.file(&self.project, &path)
            {
                return Ok((path, file));
            }
            let dir = trim_dot_slash(&scan.dir);
            if dir == b"build"
                || dir.starts_with(b"build/")
                || find(dir, b"/build/").is_some()
            {
                return Err(Outcome::LOCAL);
            }
        }
        Err(if indexable(&virtual_path) {
            Outcome::unresolved(Reason::Missing)
        } else {
            Outcome::LOCAL
        })
    }

    fn include(
        &self,
        graph: &Graph,
        doc: &[u8],
        arg: &[u8],
        tags: &[u8],
        lines: &[u8],
    ) -> Outcome {
        let component = self.component(doc);
        let target = if arg.contains(&b'{') {
            let Some(target) =
                component.and_then(|component| self.expand(component, arg))
            else {
                return Outcome::unresolved(Reason::Unparseable);
            };
            target
        } else {
            trunc(arg, PATH_CAP).to_vec()
        };
        let (path, file) = match self.target(graph, doc, component, &target) {
            Ok(found) => found,
            Err(outcome) => return outcome,
        };
        if tags.is_empty() && lines.is_empty() {
            return Outcome::exact(file);
        }
        let text = self.repo.as_deref();
        let (region, text) = if tags.is_empty() {
            let Some(region) = line_range(lines) else {
                return Outcome::unresolved(Reason::Unparseable);
            };
            (region, text.and_then(|repo| read_include(repo, &path)))
        } else {
            let text = text.and_then(|repo| read_include(repo, &path));
            let Some(region) =
                text.as_deref().and_then(|text| tag_range(text, tags))
            else {
                return Outcome::exact(file);
            };
            (region, text)
        };
        let (first, last) = region;
        let segment = match text {
            Some(text) => graph.region(&path, &text, first, last),
            None => graph.segment(&path, first, last),
        };
        Outcome::edge(
            segment.unwrap_or(file),
            true,
            first,
            if last == u32::MAX { 0 } else { last },
        )
    }

    fn resolve_attribute(
        &self,
        graph: &Graph,
        doc: &[u8],
        attr: &[u8],
        raw: &[u8],
        value: &[u8],
    ) -> Outcome {
        let Some(component) = self.component(doc) else {
            return Outcome::LOCAL;
        };
        let resolved = if raw.is_empty() {
            self.attribute(component, attr).map(|attr| (attr, attr))
        } else {
            Some((raw, value))
        };
        let Some((raw, value)) = resolved else {
            return Outcome::LOCAL;
        };
        if find(raw, b"{javadoc-root}").is_none() {
            return Outcome::LOCAL;
        }
        self.expand(component, value)
            .map_or(Outcome::LOCAL, |value| javadoc(graph, &value))
    }
}

fn basename(path: &[u8]) -> &[u8] {
    split_last(path, b'/').map_or(path, |(_, name)| name)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|part| part == needle)
}

fn trim_dot_slash(mut dir: &[u8]) -> &[u8] {
    while let Some(after) = dir.strip_prefix(b"./") {
        dir = after;
    }
    dir
}

fn trim_end_slashes(path: &[u8]) -> &[u8] {
    let end = path
        .iter()
        .rposition(|&byte| byte != b'/')
        .map_or(0, |i| i + 1);
    &path[..end]
}

fn indexable(path: &[u8]) -> bool {
    // SAFETY: The filename is borrowed only for the duration of the call.
    unsafe { mori_adoc_links_indexable(c_string(basename(path)).as_ptr()) }
}

fn normalize(base: &[u8], path: &[u8]) -> Option<Vec<u8>> {
    let separator: &[u8] = if base.is_empty() || path.is_empty() {
        b""
    } else {
        b"/"
    };
    let joined = bounded(&[base, separator, path], PATH_CAP * 2);
    let mut result = Vec::new();
    for part in joined.split(|&b| b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                if result.is_empty() {
                    return None;
                }
                result.truncate(dirname(&result).len());
            }
            _ => {
                if result.len() + part.len() + 2 > PATH_CAP {
                    return None;
                }
                if !result.is_empty() {
                    result.push(b'/');
                }
                result.extend_from_slice(part);
            }
        }
    }
    Some(result)
}

fn number(input: &mut &[u8]) -> Option<u32> {
    let len = input.iter().take_while(|b| b.is_ascii_digit()).count();
    if len == 0 {
        return None;
    }
    let (digits, rest) = input.split_at(len);
    *input = rest;
    // Preserve strtoul's platform width and the subsequent uint32_t conversion.
    Some(digits.iter().fold(c_ulong::from(0u8), |value, &digit| {
        value
            .saturating_mul(10)
            .saturating_add(c_ulong::from(digit - b'0'))
    }) as u32)
}

fn line_range(mut value: &[u8]) -> Option<(u32, u32)> {
    let (mut first, mut last) = (u32::MAX, 0);
    while !value.is_empty() {
        let skip = value
            .iter()
            .take_while(|&&b| matches!(b, b';' | b',' | b' ' | b'"'))
            .count();
        value = &value[skip..];
        if value.is_empty() {
            break;
        }
        let start = number(&mut value)?;
        let end = if let Some(range) = value.strip_prefix(b"..") {
            value = range;
            if let Some(rest) = value.strip_prefix(b"-1") {
                value = rest;
                u32::MAX
            } else {
                number(&mut value)?
            }
        } else {
            start
        };
        if start == 0 || end < start {
            return None;
        }
        first = first.min(start);
        last = last.max(end);
    }
    (last > 0).then_some((first, last))
}

fn tag_directive(line: &[u8], tag: &[u8]) -> Option<bool> {
    for (i, _) in line.iter().enumerate() {
        if i > 0 && word(line[i - 1]) {
            continue;
        }
        let text = &line[i..];
        let (is_end, text) = if let Some(text) = text.strip_prefix(b"tag::") {
            (false, text)
        } else if let Some(text) = text.strip_prefix(b"end::") {
            (true, text)
        } else {
            continue;
        };
        if let Some(after) = text
            .strip_prefix(tag)
            .and_then(|rest| rest.strip_prefix(b"[]"))
            && matches!(after.first(), None | Some(b' ' | b'\r'))
        {
            return Some(is_end);
        }
    }
    None
}

fn tag_range(text: &[u8], tags: &[u8]) -> Option<(u32, u32)> {
    let tags = tags
        .split(|&b| matches!(b, b';' | b','))
        .filter(|tag| {
            !tag.is_empty()
                && tag.len() < TAG_CAP
                && tag[0] != b'!'
                && !tag.contains(&b'*')
        })
        .take(TAG_COUNT);
    let (mut first, mut last) = (u32::MAX, 0);
    for tag in tags {
        let (mut start, mut line_number) = (0, 0);
        let mut found = false;
        for line in text.split_inclusive(|&b| b == b'\n') {
            line_number += 1;
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            match tag_directive(line, tag) {
                Some(false) if start == 0 => start = line_number + 1,
                Some(true) if start > 0 => {
                    if start < line_number {
                        first = first.min(start);
                        last = last.max(line_number - 1);
                        found = true;
                    }
                    start = 0;
                }
                _ => {}
            }
        }
        if start > 0 && start <= line_number {
            first = first.min(start);
            last = last.max(line_number);
            found = true;
        }
        if !found {
            return None;
        }
    }
    (last > 0).then_some((first, last))
}

fn class_label(node: &Node) -> bool {
    matches!(
        label(node),
        b"Class" | b"Interface" | b"Enum" | b"Type" | b"Trait"
    )
}

fn javadoc(graph: &Graph, value: &[u8]) -> Outcome {
    const PREFIX: &[u8] = b"xref:attachment$api/";
    let Some(start) = find(value, PREFIX) else {
        return Outcome::LOCAL;
    };
    let Some((_, path_in_module)) =
        split_first(&value[start + PREFIX.len()..], b'/')
    else {
        return Outcome::LOCAL;
    };
    let Some(html) = find(path_in_module, b".html") else {
        return Outcome::LOCAL;
    };
    if path_in_module[..html].contains(&b'[') {
        return Outcome::LOCAL;
    }
    let relative = trunc(&path_in_module[..html], PATH_CAP);
    let type_name = basename(relative);
    if matches!(type_name, b"package-summary" | b"module-summary")
        || relative == b"index"
    {
        return Outcome::LOCAL;
    }
    let package = &relative[..relative.len() - type_name.len()];
    let outer =
        split_first(type_name, b'.').map_or(type_name, |(outer, _)| outer);
    let wanted =
        split_last(type_name, b'.').map_or(type_name, |(_, inner)| inner);
    let anchor = path_in_module[html + b".html".len()..]
        .strip_prefix(b"#")
        .and_then(|anchor| {
            anchor.split(|&b| matches!(b, b'[' | b'(' | b'-')).next()
        })
        .map_or(b"".as_slice(), |anchor| trunc(anchor, PATH_CAP));

    let java_tail = bounded(&[package, outer, b".java"], PATH_CAP * 2);
    let kotlin_tail = bounded(&[package, outer, b".kt"], PATH_CAP * 2);
    let mut file = None;
    for main_only in [true, false] {
        for node in graph.by_name(outer).filter(|node| class_label(node)) {
            let path = path(node);
            let tail = if path.ends_with(b".java") {
                &java_tail
            } else if path.ends_with(b".kt") {
                &kotlin_tail
            } else {
                continue;
            };
            if !path.strip_suffix(tail.as_slice()).is_some_and(|prefix| {
                prefix.is_empty() || prefix.ends_with(b"/")
            }) || (main_only && find(path, b"/src/main/").is_none())
            {
                continue;
            }
            if file.is_some_and(|existing| existing != path) {
                return Outcome::unresolved(Reason::Ambiguous);
            }
            file = Some(path);
        }
        if file.is_some() {
            break;
        }
    }
    let Some(file) = file else {
        return Outcome::unresolved(Reason::Missing);
    };
    let ty = graph
        .by_name(wanted)
        .filter(|node| class_label(node) && path(node) == file)
        .min_by_key(|node| (node.start_line, node.id));
    let Some(ty) = ty else {
        return Outcome::unresolved(Reason::GraphGap);
    };
    if anchor.is_empty() {
        return Outcome::exact(ty);
    }
    let mut members = graph.by_name(anchor).filter(|node| {
        matches!(
            label(node),
            b"Method" | b"Field" | b"Variable" | b"Function"
        ) && path(node) == file
            && (ty.start_line..=ty.end_line).contains(&node.start_line)
    });
    match (members.next(), members.next()) {
        (Some(member), None) => Outcome::exact(member),
        _ => Outcome::exact(ty),
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_adoc_links_build(
    project: *const c_char,
    repo: *const c_char,
    files: *const BuildFile,
    file_count: c_int,
    run_count: c_int,
) -> *mut c_void {
    // SAFETY: The adapter supplies live project and repository strings and build files.
    let mut index = Index {
        project: unsafe { CStr::from_ptr(project) }.to_owned(),
        repo: unsafe { bytes(repo) }.map(<[u8]>::to_vec),
        run_paths: vec![None; run_count.max(0) as usize],
        components: Vec::new(),
        playbook: Vec::new(),
    };
    if file_count > 0 {
        // SAFETY: The adapter keeps the array and its strings live during the build.
        for file in unsafe { slice::from_raw_parts(files, file_count as usize) }
        {
            let path = unsafe { bytes(file.path) };
            if file.run_file >= 0
                && let Some(slot) =
                    index.run_paths.get_mut(file.run_file as usize)
            {
                *slot = path.map(<[u8]>::to_vec);
            }
            if let (Some(path), Some(scope)) =
                (path, unsafe { bytes(file.scope) })
                && scope.starts_with(b"ad1\n")
            {
                index.read_scope(path, scope);
            }
        }
    }
    Box::into_raw(Box::new(index)).cast()
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_adoc_links_destroy(index: *mut c_void) {
    // SAFETY: The adapter returns each boxed index exactly once.
    drop(unsafe { Box::from_raw(index.cast::<Index>()) });
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_adoc_links_resolve(
    index: *const c_void,
    md: *const c_void,
    run_file: c_int,
    raw: *const c_char,
    syntax: c_int,
    graph: *const c_void,
    out: *mut Outcome,
) -> bool {
    // SAFETY: The adapter passes a live index and an optional borrowed token string.
    let index = unsafe { &*index.cast::<Index>() };
    let doc = usize::try_from(run_file)
        .ok()
        .and_then(|i| index.run_paths.get(i))
        .and_then(Option::as_deref);
    let result = match (doc, unsafe { bytes(raw) }) {
        (Some(doc), Some(raw)) if syntax != 0 && raw.len() < PATH_CAP * 2 => {
            let mut fields = raw.split(|&b| b == b'\t');
            let [_, arg, tags, lines] =
                std::array::from_fn(|_| fields.next().unwrap_or_default());
            // SAFETY: The adapter keeps both indexes live during resolution.
            let graph = unsafe { Graph::new(graph, md) };
            match syntax {
                1 => index.include(&graph, doc, arg, tags, lines),
                2 => index.resolve_attribute(&graph, doc, arg, tags, lines),
                _ => Outcome::LOCAL,
            }
        }
        (Some(_), Some(_)) if syntax == 0 => return false,
        _ => Outcome::unresolved(Reason::Unparseable),
    };
    // SAFETY: The adapter supplies writable storage for one native outcome.
    unsafe { out.write(result) };
    true
}
