//! Extract Kubernetes and Kustomize records from YAML syntax trees.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ptr, slice};

use crate::ffi_output;
use crate::lang_specs::lang;
use crate::native_tree::{BorrowedNode, RawNode};

#[path = "extract_k8s_refs.rs"]
mod refs;
use refs::*;

type Node<'tree> = BorrowedNode<'tree>;
type Scalar<'source> = Option<&'source [u8]>;
const FIELD_MAX: usize = 255;
const PATH_MAX: usize = 511;

#[repr(i32)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FactKind {
    #[default]
    Ref,
    Crd,
    Deploy,
    Route,
    Source,
    Image,
    Env,
    Patch,
}

#[repr(C)]
struct Text {
    bytes: *const u8,
    len: usize,
}

impl Text {
    fn from_optional(value: Scalar<'_>) -> Self {
        value.map_or(
            Self {
                bytes: ptr::null(),
                len: 0,
            },
            |value| {
                ffi_output::bytes(value);
                Self {
                    bytes: value.as_ptr(),
                    len: value.len(),
                }
            },
        )
    }
}

#[repr(C)]
struct DefView {
    name: Text,
    qn: Text,
    version: Text,
    labels: Text,
    first_line: c_int,
    last_line: c_int,
}

macro_rules! fact_fields {
    ($($field:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Default)]
        struct Fact<'source> {
            fact: FactKind,
            def_index: c_int,
            $($field: Scalar<'source>,)+
            // The pipeline retains these tags after freeing the file arena.
            via: Option<&'static CStr>,
            edge: Option<&'static CStr>,
            line: c_int,
            start_line: c_int,
            end_line: c_int,
        }

        #[repr(C)]
        struct FactView {
            fact: FactKind,
            def_index: c_int,
            $($field: Text,)+
            via: *const c_char,
            edge: *const c_char,
            line: c_int,
            start_line: c_int,
            end_line: c_int,
        }

        impl From<Fact<'_>> for FactView {
            fn from(row: Fact<'_>) -> Self {
                Self {
                    fact: row.fact,
                    def_index: row.def_index,
                    $($field: Text::from_optional(row.$field),)+
                    via: row.via.map_or(ptr::null(), ffi_output::c_str),
                    edge: row.edge.map_or(ptr::null(), ffi_output::c_str),
                    line: row.line,
                    start_line: row.start_line,
                    end_line: row.end_line,
                }
            }
        }
    };
}
fact_fields!(
    kind, ns, name, route, container, key, group, version, path, selector, url,
    release
);

#[repr(C)]
struct Sinks {
    definition: unsafe extern "C" fn(*mut c_void, *const DefView) -> c_int,
    import: unsafe extern "C" fn(*mut c_void, *const Text, *const Text),
    fact: unsafe extern "C" fn(*mut c_void, *const FactView),
    deploy_namespace: unsafe extern "C" fn(*mut c_void, *const Text),
}

struct Output<'context> {
    context: *mut c_void,
    sinks: &'context Sinks,
}

impl Output<'_> {
    fn definition(
        &self,
        name: &[u8],
        qn: &[u8],
        version: Scalar<'_>,
        labels: Scalar<'_>,
        node: Node<'_>,
    ) -> c_int {
        let (first, last) = node.rows();
        let view = DefView {
            name: Text::from_optional(Some(name)),
            qn: Text::from_optional(Some(qn)),
            version: Text::from_optional(version),
            labels: Text::from_optional(labels),
            first_line: first.wrapping_add(1) as c_int,
            last_line: last.wrapping_add(1) as c_int,
        };
        // SAFETY: The live sink copies all borrowed fields before returning.
        unsafe {
            ffi_output::written(&view, 1);
            (self.sinks.definition)(self.context, &view)
        }
    }

    fn import(&self, name: &[u8], path: &[u8]) {
        let name = Text::from_optional(Some(name));
        let path = Text::from_optional(Some(path));
        // SAFETY: The live sink copies both borrowed slices before returning.
        unsafe {
            ffi_output::written(&name, 1);
            ffi_output::written(&path, 1);
            (self.sinks.import)(self.context, &name, &path);
        }
    }

    fn fact(&self, fact: Fact<'_>) {
        let view = FactView::from(fact);
        // SAFETY: The live sink copies all borrowed fields before returning.
        unsafe {
            ffi_output::written(&view, 1);
            (self.sinks.fact)(self.context, &view);
        }
    }

    fn deploy_namespace(&self, namespace: &[u8]) {
        let view = Text::from_optional(Some(namespace));
        // SAFETY: The live sink copies the borrowed namespace before returning.
        unsafe {
            ffi_output::written(&view, 1);
            (self.sinks.deploy_namespace)(self.context, &view);
        }
    }
}

fn line(node: Node<'_>) -> c_int {
    node.rows().0.wrapping_add(1) as c_int
}

fn contains(text: &[u8], part: &[u8]) -> bool {
    text.windows(part.len()).any(|span| span == part)
}

fn not_template(text: &[u8]) -> bool {
    !contains(text, b"{{")
}

fn reference_namespace(ns: Scalar<'_>) -> Scalar<'_> {
    ns.filter(|ns| !ns.is_empty() && !ns.starts_with(b"<") && not_template(ns))
}

fn c_string(text: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(text.len() + 1).ok()?;
    bytes.extend_from_slice(text);
    bytes.push(0);
    ffi_output::bytes(&bytes);
    Some(bytes)
}

unsafe fn input_string<'a>(pointer: *const c_char) -> &'a [u8] {
    if pointer.is_null() {
        return &[];
    }
    // SAFETY: This helper receives only the C entry point's live strings.
    unsafe { CStr::from_ptr(pointer) }.to_bytes()
}

fn first_content(node: Node<'_>) -> Option<Node<'_>> {
    node.named_children()
        .find(|child| child.kind() != c"comment")
}

fn flow_value(node: Node<'_>) -> Option<Node<'_>> {
    node.named_children().find(|child| {
        !matches!(child.kind().to_bytes(), b"anchor" | b"tag" | b"comment")
    })
}

fn block_content(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() == c"block_node" {
        first_content(node)
    } else {
        Some(node)
    }
}

fn document_mapping(node: Node<'_>) -> Option<Node<'_>> {
    block_content(first_content(node)?)
        .filter(|node| node.kind() == c"block_mapping")
}

fn unwrap(mut node: Node<'_>) -> Option<Node<'_>> {
    for _ in 0..2 {
        node = match node.kind().to_bytes() {
            b"block_node" => first_content(node)?,
            b"flow_node" => flow_value(node)?,
            _ => break,
        };
    }
    Some(node)
}

fn pair_value(pair: Node<'_>) -> Option<Node<'_>> {
    block_content(
        pair.named_children()
            .skip(1)
            .find(|child| child.kind() != c"comment")?,
    )
}

fn is_mapping(node: Node<'_>) -> bool {
    matches!(node.kind().to_bytes(), b"block_mapping" | b"flow_mapping")
}

fn is_pair(node: Node<'_>) -> bool {
    matches!(node.kind().to_bytes(), b"block_mapping_pair" | b"flow_pair")
}

fn is_sequence(node: Node<'_>) -> bool {
    matches!(node.kind().to_bytes(), b"block_sequence" | b"flow_sequence")
}

fn sequence_items(
    node: Option<Node<'_>>,
) -> impl Iterator<Item = Option<Node<'_>>> {
    node.filter(|&node| is_sequence(node))
        .into_iter()
        .flat_map(Node::named_children)
        .filter_map(sequence_item)
        .map(unwrap)
}

fn sequence_item(item: Node<'_>) -> Option<Node<'_>> {
    match item.kind().to_bytes() {
        b"block_sequence_item" => {
            first_content(item).filter(|child| child.kind() != c"comment")
        }
        b"comment" => None,
        _ => Some(item),
    }
}

#[derive(Clone, Copy)]
struct Yaml<'source>(&'source [u8]);

impl<'source> Yaml<'source> {
    fn text(self, node: Node<'_>) -> Scalar<'source> {
        let text = node.text(self.0)?;
        if text.is_empty() {
            return None;
        }
        // The native extractor reads each source span as a C string.
        text.split(|&byte| byte == 0).next()
    }

    fn scalar(self, mut node: Node<'_>) -> Scalar<'source> {
        for _ in 0..4 {
            match node.kind().to_bytes() {
                b"flow_node" => node = flow_value(node)?,
                b"plain_scalar" => return self.text(node),
                b"double_quote_scalar" | b"single_quote_scalar" => {
                    return self.text(node).map(|text| {
                        if text.len() >= 2 {
                            &text[1..text.len() - 1]
                        } else {
                            text
                        }
                    });
                }
                _ => break,
            }
        }
        None
    }

    fn key(self, pair: Node<'_>) -> Scalar<'source> {
        self.scalar(pair.named_children().next()?)
    }

    fn field_pair<'tree>(
        self,
        mapping: Node<'tree>,
        field: &[u8],
    ) -> Option<Node<'tree>> {
        mapping
            .named_children()
            .find(|&pair| is_pair(pair) && self.key(pair) == Some(field))
    }

    fn field(self, mapping: Node<'_>, field: &[u8]) -> Scalar<'source> {
        self.scalar(pair_value(self.field_pair(mapping, field)?)?)
    }

    fn child<'tree>(
        self,
        mapping: Option<Node<'tree>>,
        field: &[u8],
    ) -> Option<Node<'tree>> {
        let mapping = mapping.filter(|&node| is_mapping(node))?;
        unwrap(pair_value(self.field_pair(mapping, field)?)?)
    }

    fn field_text(
        self,
        mapping: Option<Node<'_>>,
        field: &[u8],
    ) -> Scalar<'source> {
        self.scalar(self.child(mapping, field)?)
    }
}

fn capped(text: &[u8]) -> &[u8] {
    &text[..text.len().min(FIELD_MAX)]
}

fn first_slash(text: &[u8]) -> Option<usize> {
    text.iter().position(|&byte| byte == b'/')
}

fn inline_line(line: &[u8], indent: usize) -> Option<(&[u8], &[u8])> {
    let rest = &line[indent..];
    if rest.is_empty() || rest.starts_with(b"#") {
        return None;
    }
    let colon = rest
        .iter()
        .position(|&byte| byte == b':')
        .unwrap_or(rest.len());
    let key = &rest[..colon];
    let raw_value = &rest[(colon + 1).min(rest.len())..];
    let skip = raw_value.iter().take_while(|&&byte| byte == b' ').count();
    let start = indent + (colon + 1).min(rest.len()) + skip;
    let value = &line[start..];
    let end = value
        .iter()
        .enumerate()
        .position(|(i, &byte)| {
            byte == b'#' && start + i > 0 && line[start + i - 1] == b' '
        })
        .unwrap_or(value.len());
    let value = &value[..end];
    let end = value
        .iter()
        .rposition(|byte| !b" \r".contains(byte))
        .map_or(0, |i| i + 1);
    let value = match &value[..end] {
        [open @ (b'"' | b'\''), inner @ .., close] if open == close => inner,
        value => value,
    };
    Some((capped(key), capped(value)))
}

fn inline_patch(text: &[u8], base: Fact<'_>, output: &Output<'_>) {
    let mut row = base;
    let mut top = None;
    let mut meta = None;
    let mut in_meta = false;
    let mut lines = text.split(|&byte| byte == b'\n').peekable();
    while let Some(line) = lines.next() {
        let indent = line.iter().take_while(|&&byte| byte == b' ').count();
        let doc_end = line[indent..].starts_with(b"---");
        if !doc_end && let Some((key, value)) = inline_line(line, indent) {
            let top = *top.get_or_insert(indent);
            if indent == top {
                in_meta = key == b"metadata" && value.is_empty();
                meta = None;
                match key {
                    b"kind" if !value.is_empty() => row.kind = Some(value),
                    b"apiVersion" if !value.is_empty() => {
                        row.group = Some(
                            first_slash(value)
                                .map_or(b"core", |at| &value[..at]),
                        );
                    }
                    _ => {}
                }
            } else if in_meta
                && indent > top
                && indent == *meta.get_or_insert(indent)
            {
                match key {
                    b"name" if !value.is_empty() => row.name = Some(value),
                    b"namespace" if !value.is_empty() => row.ns = Some(value),
                    _ => {}
                }
            }
        }
        if doc_end || lines.peek().is_none() {
            if row.kind.is_some() && row.name.is_some() {
                output.fact(row);
            }
            row = base;
            top = None;
            in_meta = false;
        }
    }
}

fn block_pairs(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    node.named_children()
        .filter(|node| node.kind() == c"block_mapping_pair")
}

fn kust_items(sequence: Node<'_>) -> impl Iterator<Item = (Node<'_>, Node<'_>)> {
    sequence.named_children().filter_map(|item| {
        if item.kind() != c"block_sequence_item" {
            return None;
        }
        let mapping = block_content(first_content(item)?)?;
        (mapping.kind() == c"block_mapping").then_some((item, mapping))
    })
}

fn kust_target<'source>(
    yaml: Yaml<'source>,
    node: Node<'_>,
    target: &mut Fact<'source>,
    unsupported: &mut bool,
) {
    for pair in block_pairs(node) {
        let Some((key, value)) = yaml.key(pair).zip(
            pair_value(pair)
                .and_then(|node| yaml.scalar(node))
                .filter(|s| !s.is_empty()),
        ) else {
            continue;
        };
        match key {
            b"kind" => target.kind = Some(value),
            b"group" => target.group = Some(value),
            b"version" => target.version = Some(value),
            b"name" => target.name = Some(value),
            b"namespace" => target.ns = Some(value),
            b"labelSelector" => target.selector = Some(value),
            b"annotationSelector" => *unsupported = true,
            _ => {}
        }
    }
}

fn kust_patches(yaml: Yaml<'_>, sequence: Node<'_>, output: &Output<'_>) {
    for (item, mapping) in kust_items(sequence) {
        let mut path = None;
        let mut inline = None;
        let mut target = Fact::default();
        let mut has_target = false;
        let mut unsupported = false;
        for pair in block_pairs(mapping) {
            let Some((key, node)) = yaml.key(pair).zip(pair_value(pair)) else {
                continue;
            };
            match key {
                b"path" => path = yaml.scalar(node),
                b"patch" if node.kind() == c"block_scalar" => {
                    inline = yaml.text(node).and_then(|text| {
                        text.iter()
                            .position(|&byte| byte == b'\n')
                            .map(|at| &text[at + 1..])
                    });
                }
                b"patch" => inline = yaml.scalar(node),
                b"target" if node.kind() == c"block_mapping" => {
                    has_target = true;
                    kust_target(yaml, node, &mut target, &mut unsupported);
                }
                _ => {}
            }
        }
        let path = path.filter(|path| !path.is_empty());
        if let Some(path) = path {
            output.import(b"patches", path);
        }
        let base = Fact {
            fact: FactKind::Patch,
            def_index: -1,
            via: Some(c"patch"),
            edge: Some(c"OVERRIDE"),
            path,
            line: line(item),
            ..Fact::default()
        };
        if has_target {
            if !unsupported
                && (target.kind.is_some()
                    || target.name.is_some()
                    || target.selector.is_some())
            {
                output.fact(Fact {
                    kind: target.kind,
                    group: target.group,
                    version: target.version,
                    name: target.name,
                    ns: target.ns,
                    selector: target.selector,
                    ..base
                });
            }
        } else if let Some(text) = inline {
            inline_patch(text, base, output);
        } else if path.is_some() {
            output.fact(base);
        }
    }
}

fn kust_charts(yaml: Yaml<'_>, sequence: Node<'_>, output: &Output<'_>) {
    for (item, mapping) in kust_items(sequence) {
        let mut row = Fact {
            fact: FactKind::Deploy,
            def_index: -1,
            via: Some(c"kustomize"),
            edge: Some(c"DEPLOYS"),
            line: line(item),
            ..Fact::default()
        };
        for pair in block_pairs(mapping) {
            let Some((key, value)) = yaml.key(pair).zip(
                pair_value(pair)
                    .and_then(|node| yaml.scalar(node))
                    .filter(|s| !s.is_empty()),
            ) else {
                continue;
            };
            match key {
                b"name" => row.name = Some(value),
                b"repo" => row.url = Some(value),
                b"version" => row.version = Some(value),
                b"releaseName" => row.release = Some(value),
                b"namespace" => row.ns = Some(value),
                b"valuesFile" => row.path = Some(value),
                _ => {}
            }
        }
        if row.name.is_some() {
            if let Some(path) = row.path {
                output.import(b"valuesFile", path);
            }
            output.fact(row);
        }
    }
}

fn documents(root: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    root.named_children()
        .filter(|node| node.kind() == c"document")
        .filter_map(document_mapping)
}

fn kustomize(
    root: Node<'_>,
    yaml: Yaml<'_>,
    module: &[u8],
    output: &Output<'_>,
) {
    for mapping in documents(root) {
        if let Some(kind) = block_pairs(mapping)
            .filter(|&pair| yaml.key(pair) == Some(b"kind"))
            .filter_map(|pair| yaml.scalar(pair_value(pair)?))
            .find(|kind| !kind.is_empty())
        {
            let qn = [module, b".", kind].concat();
            output.definition(kind, &qn, None, None, mapping);
        }
        for pair in block_pairs(mapping) {
            let Some((key, sequence)) = yaml.key(pair).zip(
                pair_value(pair).filter(|node| node.kind() == c"block_sequence"),
            ) else {
                continue;
            };
            if key == b"helmCharts" {
                kust_charts(yaml, sequence, output);
            } else if matches!(
                key,
                b"resources"
                    | b"bases"
                    | b"patches"
                    | b"components"
                    | b"patchesStrategicMerge"
                    | b"crds"
            ) {
                for item in sequence
                    .named_children()
                    .filter(|item| item.kind() == c"block_sequence_item")
                {
                    for path in
                        item.children().filter_map(|value| yaml.scalar(value))
                    {
                        output.import(key, path);
                    }
                }
                if key == b"patches" {
                    kust_patches(yaml, sequence, output);
                }
            }
        }
    }
}

#[derive(Default)]
struct Identity<'source> {
    api_version: &'source [u8],
    kind: &'source [u8],
    name: &'source [u8],
    namespace: &'source [u8],
    labels: Option<Vec<u8>>,
}

fn plain_label(text: &[u8]) -> bool {
    !text.starts_with(b"<")
        && not_template(text)
        && !text
            .iter()
            .any(|&byte| byte < b' ' || b",=\"\\".contains(&byte))
}

fn labels(yaml: Yaml<'_>, node: Node<'_>) -> Option<Vec<u8>> {
    if node.kind() != c"block_mapping" {
        return None;
    }
    let mut labels: Vec<_> = block_pairs(node)
        .filter_map(|pair| {
            let key = yaml.key(pair)?;
            let value = yaml.scalar(pair_value(pair)?)?;
            (!key.is_empty() && plain_label(key) && plain_label(value))
                .then(|| [key, b"=", value].concat())
        })
        .collect();
    if labels.is_empty() {
        return None;
    }
    labels.sort_unstable();
    Some(labels.join(&b','))
}

impl<'source> Identity<'source> {
    fn read(yaml: Yaml<'source>, mapping: Node<'_>) -> Self {
        let mut id = Self::default();
        for pair in block_pairs(mapping) {
            let Some((key, value)) = yaml.key(pair).zip(pair_value(pair)) else {
                continue;
            };
            match key {
                b"metadata" if value.kind() == c"block_mapping" => {
                    for pair in block_pairs(value) {
                        let Some((key, value)) =
                            yaml.key(pair).zip(pair_value(pair))
                        else {
                            continue;
                        };
                        match key {
                            b"name" => {
                                if let Some(value) = yaml.scalar(value) {
                                    id.name = capped(value);
                                }
                            }
                            b"namespace" => {
                                if let Some(value) = yaml.scalar(value) {
                                    id.namespace = capped(value);
                                }
                            }
                            b"labels" => id.labels = labels(yaml, value),
                            _ => {}
                        }
                    }
                }
                b"kind" => {
                    if let Some(value) = yaml.scalar(value) {
                        id.kind = capped(value);
                    }
                }
                b"apiVersion" => {
                    if let Some(value) = yaml.scalar(value) {
                        id.api_version = capped(value);
                    }
                }
                _ => {}
            }
        }
        id
    }

    fn group(&self) -> &'source [u8] {
        if self.api_version.is_empty() || self.api_version.starts_with(b"<") {
            b"?"
        } else {
            first_slash(self.api_version)
                .map_or(b"core", |at| &self.api_version[..at])
        }
    }

    fn version(&self) -> Scalar<'source> {
        if self.api_version.starts_with(b"<") {
            return None;
        }
        if let Some(at) = first_slash(self.api_version) {
            let version = &self.api_version[at + 1..];
            return (!version.is_empty()).then_some(version);
        }
        matches!(self.api_version, [b'v', b'0'..=b'9', ..])
            .then_some(self.api_version)
    }
}

fn file_base(project: &[u8], path: &[u8]) -> Vec<u8> {
    let mut base = Vec::with_capacity(project.len() + path.len() + 1);
    base.extend_from_slice(project);
    for segment in path
        .split(|byte| b"/\\".contains(byte))
        .filter(|s| !s.is_empty())
    {
        base.push(b'.');
        base.extend_from_slice(segment);
    }
    base
}

fn manifests(
    root: Node<'_>,
    yaml: Yaml<'_>,
    project: &[u8],
    path: &[u8],
    output: &Output<'_>,
) {
    let base = file_base(project, path);
    for mapping in documents(root) {
        let id = Identity::read(yaml, mapping);
        if id.kind.is_empty() || id.name.is_empty() || id.kind.starts_with(b"<")
        {
            continue;
        }
        let group = id.group();
        let namespace =
            if id.namespace.is_empty() || id.namespace.starts_with(b"<") {
                b"-".as_slice()
            } else {
                id.namespace
            };
        let name = [id.kind, b"/", id.name].concat();
        let qn = [
            base.as_slice(),
            b"::",
            group,
            b"/",
            id.kind,
            b"/",
            namespace,
            b"/",
            id.name,
        ]
        .concat();
        let index = output.definition(
            &name,
            &qn,
            id.version(),
            id.labels.as_deref(),
            mapping,
        );
        Walker::new(yaml, output, group, id.kind, index).document(mapping);
    }
}

fn kind_in(list: &[u8], kind: &[u8]) -> bool {
    !kind.is_empty()
        && list.windows(kind.len()).enumerate().any(|(offset, span)| {
            span == kind
                && offset > 0
                && list[offset - 1] == b'|'
                && list.get(offset + kind.len()) == Some(&b'|')
        })
}

fn path_matches(pattern: &[u8], path: &[u8]) -> bool {
    let (mut p, mut at) = (0, 0);
    let mut star = None;
    while let Some(&byte) = path.get(at) {
        match pattern.get(p) {
            Some(b'*') => {
                p += 1;
                star = Some((p, at));
            }
            Some(&expected) if expected == byte => {
                p += 1;
                at += 1;
            }
            _ => {
                let Some((resume, mark)) =
                    star.filter(|&(_, mark)| path[mark] != b'.')
                else {
                    return false;
                };
                at = mark + 1;
                p = resume;
                star = Some((resume, at));
            }
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}

fn pod_path(kind: &[u8]) -> &[u8] {
    match kind {
        b"Pod" => b"spec",
        b"CronJob" => b"spec.jobTemplate.spec.template.spec",
        kind if kind_in(b"|Deployment|StatefulSet|DaemonSet|ReplicaSet|ReplicationController|Job|Rollout|", kind) => b"spec.template.spec",
        _ => b"",
    }
}

struct Walker<'source, 'output, 'context> {
    yaml: Yaml<'source>,
    output: &'output Output<'context>,
    group: &'source [u8],
    kind: &'source [u8],
    index: c_int,
    crd_group: &'source [u8],
    crd_kind: &'source [u8],
    deploy_namespace: Scalar<'source>,
    helm_chart: Scalar<'source>,
    helm_source: Scalar<'source>,
}

impl<'source, 'output, 'context> Walker<'source, 'output, 'context> {
    fn new(
        yaml: Yaml<'source>,
        output: &'output Output<'context>,
        group: &'source [u8],
        kind: &'source [u8],
        index: c_int,
    ) -> Self {
        Self {
            yaml,
            output,
            group,
            kind,
            index,
            crd_group: b"",
            crd_kind: b"",
            deploy_namespace: None,
            helm_chart: None,
            helm_source: None,
        }
    }

    fn matches_source(&self, groups: Option<&[u8]>, kinds: &[u8]) -> bool {
        groups.is_none_or(|groups| kind_in(groups, self.group))
            && kind_in(kinds, self.kind)
    }

    fn fact(&self, fact: Fact<'_>) {
        self.output.fact(Fact {
            def_index: self.index,
            ..fact
        });
    }

    fn reference(
        &self,
        kind: &[u8],
        ns: Scalar<'_>,
        name: Scalar<'_>,
        via: &'static CStr,
        edge: &'static CStr,
    ) {
        let Some(name) =
            name.filter(|name| !name.is_empty() && not_template(name))
        else {
            return;
        };
        if kind.is_empty() || !not_template(kind) {
            return;
        }
        self.fact(Fact {
            kind: Some(kind),
            ns: reference_namespace(ns),
            name: Some(name),
            via: Some(via),
            edge: Some(edge),
            ..Fact::default()
        });
    }

    fn deploy_leaf(&mut self, path: &[u8], value: &'source [u8]) {
        let flux = self.matches_source(
            Some(b"|kustomize.toolkit.fluxcd.io|"),
            b"|Kustomization|",
        );
        let argo = self.matches_source(Some(b"|argoproj.io|"), b"|Application|");
        if (flux && path == b"spec.targetNamespace")
            || (argo && path == b"spec.destination.namespace")
        {
            self.deploy_namespace = not_template(value).then_some(value);
            return;
        }
        if self
            .matches_source(Some(b"|helm.toolkit.fluxcd.io|"), b"|HelmRelease|")
        {
            match path {
                b"spec.chart.spec.chart" if not_template(value) => {
                    self.helm_chart = Some(value)
                }
                b"spec.chart.spec.sourceRef.kind" => {
                    self.helm_source = Some(value)
                }
                _ => {}
            }
            return;
        }
        if self.matches_source(
            Some(b"|source.toolkit.fluxcd.io|"),
            b"|OCIRepository|",
        ) && path == b"spec.url"
        {
            if not_template(value) && !contains(value, b"$\x7b") {
                self.fact(Fact {
                    fact: FactKind::Source,
                    name: Some(value),
                    via: Some(c"ocirepository"),
                    ..Fact::default()
                });
            }
            return;
        }
        if ((flux && path == b"spec.path")
            || (argo
                && matches!(path, b"spec.source.path" | b"spec.sources[].path")))
            && not_template(value)
        {
            self.fact(Fact {
                fact: FactKind::Deploy,
                name: Some(value),
                via: Some(if flux { c"flux" } else { c"argo" }),
                ..Fact::default()
            });
        }
    }

    fn leaf(&mut self, path: &[u8], value: &'source [u8]) {
        let pod = pod_path(self.kind);
        if !pod.is_empty()
            && let Some(rel) = path
                .strip_prefix(pod)
                .and_then(|tail| tail.strip_prefix(b"."))
        {
            for &LeafRef(pattern, kind, via) in POD_REFS {
                if pattern == rel {
                    self.reference(kind, None, Some(value), via, c"USAGE");
                }
            }
            let holders: &[&[u8]] = &[
                b"containers[].",
                b"initContainers[].",
                b"ephemeralContainers[].",
            ];
            for holder in holders {
                if let Some(tail) = rel.strip_prefix(*holder) {
                    for &LeafRef(pattern, kind, via) in CONTAINER_REFS {
                        if pattern == tail {
                            self.reference(
                                kind,
                                None,
                                Some(value),
                                via,
                                c"USAGE",
                            );
                        }
                    }
                }
            }
        }
        for &ObjectRef(groups, kinds, pattern, kind, via, edge) in
            OBJECT_REFS.iter().chain(CRD_LEAF_REFS)
        {
            if self.matches_source(groups, kinds) && path_matches(pattern, path)
            {
                self.reference(kind, None, Some(value), via, edge);
            }
        }
        self.deploy_leaf(path, value);
        if self.kind == b"CustomResourceDefinition" {
            match path {
                b"spec.group" => self.crd_group = capped(value),
                b"spec.names.kind" => self.crd_kind = capped(value),
                _ => {}
            }
        }
    }

    fn mapping_reference(&self, mapping: Node<'_>, rule: &MappingRef) {
        let &MappingRef(_, _, _, kind, allowed, default, via, edge) = rule;
        let kind = kind.or_else(|| {
            self.yaml
                .field(mapping, b"kind")
                .or(default)
                .filter(|kind| {
                    allowed.is_none_or(|allowed| kind_in(allowed, kind))
                })
        });
        if let Some(kind) = kind {
            self.reference(
                kind,
                self.yaml.field(mapping, b"namespace"),
                self.yaml.field(mapping, b"name"),
                via,
                edge,
            );
        }
    }

    fn route(
        &self,
        host: Scalar<'_>,
        path: Scalar<'_>,
        namespace: Scalar<'_>,
        name: Scalar<'_>,
        via: &'static CStr,
    ) {
        let host = host.filter(|host| !host.is_empty()).unwrap_or(b"*");
        let path = path.filter(|path| !path.is_empty()).unwrap_or(b"/");
        if !not_template(host) || !not_template(path) || host.contains(&b'/') {
            return;
        }
        let sep = if path.starts_with(b"/") {
            b"".as_slice()
        } else {
            b"/"
        };
        let route = [host, sep, path].concat();
        self.fact(Fact {
            fact: FactKind::Route,
            kind: name.map(|_| b"Service".as_slice()),
            ns: reference_namespace(namespace),
            name: name.filter(|name| not_template(name)),
            via: Some(via),
            edge: Some(c"INFRA_MAPS"),
            route: Some(&route),
            ..Fact::default()
        });
    }

    fn ingress_routes(&self, rule: Node<'_>) {
        let host = self.yaml.field_text(Some(rule), b"host");
        let http = self.yaml.child(Some(rule), b"http");
        for path in sequence_items(self.yaml.child(http, b"paths")) {
            let backend = self.yaml.child(path, b"backend");
            let service = self.yaml.child(backend, b"service");
            let name = self
                .yaml
                .field_text(service, b"name")
                .or_else(|| self.yaml.field_text(backend, b"serviceName"));
            self.route(
                host,
                self.yaml.field_text(path, b"path"),
                None,
                name,
                c"ingress",
            );
        }
    }

    fn http_route_target(
        &self,
        rule: Option<Node<'_>>,
        host: Scalar<'_>,
        path: Scalar<'_>,
    ) {
        let mut any = false;
        for backend in sequence_items(self.yaml.child(rule, b"backendRefs")) {
            if self
                .yaml
                .field_text(backend, b"kind")
                .is_some_and(|kind| kind != b"Service")
            {
                continue;
            }
            self.route(
                host,
                path,
                self.yaml.field_text(backend, b"namespace"),
                self.yaml.field_text(backend, b"name"),
                c"httproute",
            );
            any = true;
        }
        if !any {
            self.route(host, path, None, None, c"httproute");
        }
    }

    fn http_route_host(&self, rule: Option<Node<'_>>, host: Scalar<'_>) {
        let mut matches =
            sequence_items(self.yaml.child(rule, b"matches")).peekable();
        if matches.peek().is_none() {
            self.http_route_target(rule, host, None);
        }
        for entry in matches {
            let path = self.yaml.child(entry, b"path");
            self.http_route_target(
                rule,
                host,
                self.yaml.field_text(path, b"value"),
            );
        }
    }

    fn http_routes(&self, spec: Node<'_>) {
        let hosts = self.yaml.child(Some(spec), b"hostnames");
        for rule in sequence_items(self.yaml.child(Some(spec), b"rules")) {
            let mut hostnames = sequence_items(hosts).peekable();
            if hostnames.peek().is_none() {
                self.http_route_host(rule, None);
            }
            for hostname in hostnames {
                self.http_route_host(
                    rule,
                    hostname.and_then(|node| self.yaml.scalar(node)),
                );
            }
        }
    }

    fn env_source(&self, item: Node<'_>) -> &'static CStr {
        let Some(from) = self.yaml.field_pair(item, b"valueFrom") else {
            return c"value";
        };
        let first_kind = pair_value(from).and_then(unwrap).and_then(|mapping| {
            mapping
                .named_children()
                .filter(|&pair| is_pair(pair))
                .find_map(|pair| self.yaml.key(pair))
        });
        let kinds: &[&CStr] = &[
            c"configMapKeyRef",
            c"secretKeyRef",
            c"fieldRef",
            c"resourceFieldRef",
            c"fileKeyRef",
        ];
        kinds
            .iter()
            .copied()
            .find(|kind| Some(kind.to_bytes()) == first_kind)
            .unwrap_or(c"valueFrom")
    }

    fn env_address(&self, item: Node<'_>, key: &[u8], container: Scalar<'_>) {
        let Some(value) = self
            .yaml
            .field_text(Some(item), b"value")
            .and_then(c_string)
        else {
            return;
        };
        let Some(key_c) = c_string(key) else {
            return;
        };
        let mut service = [0; 64];
        let mut namespace = [0; 64];
        // SAFETY: The inputs are terminated and both native outputs have 64 writable bytes.
        if unsafe {
            cbm_env_address(
                key_c.as_ptr().cast(),
                value.as_ptr().cast(),
                service.as_mut_ptr(),
                service.len(),
                namespace.as_mut_ptr(),
                namespace.len(),
            )
        } != 0
        {
            // SAFETY: On success the helper returns terminated DNS labels.
            let (service, namespace) = unsafe {
                (
                    input_string(service.as_ptr()),
                    input_string(namespace.as_ptr()),
                )
            };
            self.fact(Fact {
                kind: Some(b"Service"),
                ns: (!namespace.is_empty()).then_some(namespace),
                name: Some(service),
                via: Some(c"env"),
                edge: Some(c"CONNECTS_TO"),
                key: Some(key),
                container,
                line: line(item),
                ..Fact::default()
            });
        }
    }

    fn container(&self, path: &[u8], node: Node<'_>) {
        let last = path.rsplit(|&byte| byte == b'.').next().unwrap_or_default();
        if !matches!(
            last,
            b"containers[]" | b"initContainers[]" | b"ephemeralContainers[]"
        ) {
            return;
        }
        let container = self
            .yaml
            .field_text(Some(node), b"name")
            .filter(|name| !name.is_empty() && not_template(name));
        let image_node = self.yaml.child(Some(node), b"image");
        if let Some(image) = image_node.and_then(|node| self.yaml.scalar(node))
            && ((!image.is_empty()
                && !image.contains(&b'$')
                && !image.contains(&b' ')
                && not_template(image))
                || image.contains(&b'<'))
        {
            let (start, end) = node.rows();
            self.fact(Fact {
                fact: FactKind::Image,
                name: Some(image),
                container,
                via: Some(c"container"),
                line: image_node.map_or(0, line),
                start_line: start.wrapping_add(1) as c_int,
                end_line: end.wrapping_add(1) as c_int,
                ..Fact::default()
            });
        }
        for item in sequence_items(self.yaml.child(Some(node), b"env"))
            .flatten()
            .filter(|&item| is_mapping(item))
        {
            let Some(key) = self
                .yaml
                .field_text(Some(item), b"name")
                .filter(|key| !key.is_empty() && not_template(key))
            else {
                continue;
            };
            self.fact(Fact {
                fact: FactKind::Env,
                name: Some(key),
                container,
                via: Some(self.env_source(item)),
                line: line(item),
                ..Fact::default()
            });
            self.env_address(item, key, container);
        }
    }

    fn mapping(&self, path: &[u8], node: Node<'_>) {
        self.container(path, node);
        for rule in MAPPING_REFS.iter().chain(CRD_MAPPING_REFS) {
            let &MappingRef(groups, kinds, pattern, ..) = rule;
            if self.matches_source(groups, kinds) && path_matches(pattern, path)
            {
                self.mapping_reference(node, rule);
            }
        }
        if path == b"spec.rules[]"
            && self.matches_source(
                Some(b"|networking.k8s.io|extensions|"),
                b"|Ingress|",
            )
        {
            self.ingress_routes(node);
        }
        if path == b"spec"
            && self.matches_source(
                Some(b"|gateway.networking.k8s.io|"),
                b"|HTTPRoute|",
            )
        {
            self.http_routes(node);
        }
    }

    fn walk(&mut self, node: Node<'_>, path: &mut [u8; PATH_MAX], len: usize) {
        let Some(node) = unwrap(node) else {
            return;
        };
        if is_mapping(node) {
            self.mapping(&path[..len], node);
            for pair in node.named_children().filter(|&node| is_pair(node)) {
                let Some(key) = self.yaml.key(pair) else {
                    continue;
                };
                let start = len + usize::from(len > 0);
                let end = start + key.len();
                if end == len || end > path.len() {
                    continue;
                }
                if len > 0 {
                    path[len] = b'.';
                }
                path[start..end].copy_from_slice(key);
                let value = pair_value(pair);
                let scalar = value
                    .and_then(unwrap)
                    .and_then(|node| self.yaml.scalar(node));
                if let Some(scalar) = scalar {
                    self.leaf(&path[..end], scalar);
                } else if let Some(value) = value {
                    self.walk(value, path, end);
                }
            }
        } else if is_sequence(node) && len + 2 <= path.len() {
            path[len..len + 2].copy_from_slice(b"[]");
            for child in node.named_children().filter_map(sequence_item) {
                self.walk(child, path, len + 2);
            }
        }
    }

    fn document(mut self, mapping: Node<'_>) {
        self.walk(mapping, &mut [0; PATH_MAX], 0);
        if let Some(chart) = self.helm_chart {
            self.fact(Fact {
                fact: FactKind::Deploy,
                kind: self.helm_source,
                name: Some(chart),
                via: Some(c"helmrelease"),
                ..Fact::default()
            });
        }
        if let Some(namespace) = self.deploy_namespace {
            self.output.deploy_namespace(namespace);
        }
        if !self.crd_group.is_empty() && !self.crd_kind.is_empty() {
            self.fact(Fact {
                fact: FactKind::Crd,
                name: Some(self.crd_group),
                kind: Some(self.crd_kind),
                ..Fact::default()
            });
        }
    }
}

unsafe extern "C" {
    fn cbm_env_address(
        key: *const c_char,
        value: *const c_char,
        svc: *mut c_char,
        svc_sz: usize,
        namespace: *mut c_char,
        ns_sz: usize,
    ) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_extract_k8s(
    root: RawNode,
    source: *const u8,
    len: usize,
    language: c_int,
    project: *const c_char,
    path: *const c_char,
    module: *const c_char,
    context: *mut c_void,
    sinks: &Sinks,
) {
    if root.is_null() {
        return;
    }
    // SAFETY: The C entry point lends the live syntax tree and its source buffer.
    let root = unsafe { BorrowedNode::from_root(&root) };
    let yaml = Yaml(unsafe { slice::from_raw_parts(source, len) });
    let output = Output { context, sinks };
    // SAFETY: C also lends the project, path and module strings for this call.
    match language {
        lang::K8S => unsafe {
            manifests(
                root,
                yaml,
                input_string(project),
                input_string(path),
                &output,
            )
        },
        lang::KUSTOMIZE => unsafe {
            kustomize(root, yaml, input_string(module), &output)
        },
        _ => {}
    }
}
