//! Resolve Sphinx domains, directives, and includes into document-link outcomes.

use crate::native_graph_buffer::{
    Node, cbm_gbuf_find_by_label, cbm_gbuf_find_by_name, cbm_gbuf_find_by_qn,
};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::{ptr, slice};

const PATH_CAP: usize = 1024;
const RAW_CAP: usize = 4096;
const FIELDS: usize = 8;
const PIECES: usize = 64;
const ALIAS_DEPTH: usize = 12;
const INCLUDE_FILE_MAX: usize = 8 * 1024 * 1024;

unsafe extern "C" {
    fn cbm_pipeline_file_node(
        graph: *const c_void,
        project: *const c_char,
        path: *const c_char,
    ) -> *const Node;
    fn cbm_doclink_md_folder(
        md: *const c_void,
        path: *const c_char,
    ) -> *const Node;
    fn cbm_doclink_md_segment(
        md: *const c_void,
        path: *const c_char,
        first: u32,
        last: u32,
        member: *const c_char,
    ) -> *const Node;
    fn cbm_doclink_md_test_path(path: *const c_char) -> bool;
    fn cbm_fopen(path: *const c_char, mode: *const c_char) -> *mut libc::FILE;
}

#[repr(C)]
pub(crate) struct BuildFile {
    path: *const c_char,
    scope: *const c_char,
    run_file: c_int,
}

// Layout and discriminants come from cbm_doclink_outcome_t in doc_links.h.
#[repr(C)]
pub(crate) struct Outcome {
    kind: c_int,
    target: *const Node,
    exact: bool,
    reason: c_int,
    first: u32,
    last: u32,
}

#[repr(i32)]
enum Reason {
    Missing = 0,
    Ambiguous = 1,
    TestOnly = 3,
    Unparseable = 6,
}

impl Outcome {
    const LOCAL: Self = Self {
        kind: 2,
        target: ptr::null(),
        exact: false,
        reason: 0,
        first: 0,
        last: 0,
    };

    fn unresolved(reason: Reason) -> Self {
        Self {
            kind: 1,
            reason: reason as c_int,
            ..Self::LOCAL
        }
    }

    fn edge(node: &Node, exact: bool, first: u32, last: u32) -> Self {
        Self {
            kind: 0,
            target: node,
            exact,
            first,
            last,
            ..Self::LOCAL
        }
    }

    fn exact(node: &Node) -> Self {
        Self::edge(node, true, 0, 0)
    }
}

#[derive(Clone, Copy)]
enum Lookup<'a> {
    Absent,
    Hit(&'a Node, bool),
    Ambiguous,
    TestOnly,
}

impl Lookup<'_> {
    fn outcome(self, absent: Outcome) -> Outcome {
        match self {
            Self::Absent => absent,
            Self::Hit(node, exact) => Outcome::edge(node, exact, 0, 0),
            Self::Ambiguous => Outcome::unresolved(Reason::Ambiguous),
            Self::TestOnly => Outcome::unresolved(Reason::TestOnly),
        }
    }
}

struct Graph {
    raw: *const c_void,
    md: *const c_void,
}

unsafe fn bytes<'a>(value: *const c_char) -> Option<&'a [u8]> {
    // SAFETY: The caller supplies either NULL or a live C string.
    (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) }.to_bytes())
}

fn c_string(value: &[u8]) -> CString {
    CString::new(value).expect("doc-link strings contain no embedded NUL")
}

impl Graph {
    fn by_label(&self, label: &CStr) -> impl Iterator<Item = &Node> {
        self.nodes(label, cbm_gbuf_find_by_label)
    }

    fn by_name(&self, name: &[u8]) -> impl Iterator<Item = &Node> {
        self.nodes(&c_string(name), cbm_gbuf_find_by_name)
    }

    fn nodes(
        &self,
        key: &CStr,
        find: unsafe extern "C" fn(
            *const c_void,
            *const c_char,
            *mut *const *const Node,
            *mut c_int,
        ) -> c_int,
    ) -> impl Iterator<Item = &Node> + use<'_> {
        let mut nodes = ptr::null();
        let mut count = 0;
        // SAFETY: The graph and its lookup arrays are read-only during resolution.
        let nodes = unsafe {
            if find(self.raw, key.as_ptr(), &mut nodes, &mut count) == 0
                && count > 0
            {
                slice::from_raw_parts(nodes, count as usize)
            } else {
                &[]
            }
        };
        nodes.iter().map(|&node| {
            // SAFETY: Every entry in a successful lookup points to a graph node.
            unsafe { &*node }
        })
    }

    fn by_qn(&self, name: &[u8]) -> Option<&Node> {
        // SAFETY: The graph is live and does not keep the lookup key.
        unsafe {
            cbm_gbuf_find_by_qn(self.raw, c_string(name).as_ptr()).as_ref()
        }
    }

    fn file(&self, project: &CStr, path: &[u8]) -> Option<&Node> {
        // SAFETY: The graph is live and does not keep the lookup keys.
        unsafe {
            cbm_pipeline_file_node(
                self.raw,
                project.as_ptr(),
                c_string(path).as_ptr(),
            )
            .as_ref()
        }
    }

    fn folder(&self, path: &[u8]) -> Option<&Node> {
        // SAFETY: The Markdown index is live and does not keep the lookup key.
        unsafe {
            cbm_doclink_md_folder(self.md, c_string(path).as_ptr()).as_ref()
        }
    }

    fn segment(&self, path: &[u8], first: u32, last: u32) -> Option<&Node> {
        // SAFETY: The Markdown index is live and does not keep the lookup key.
        unsafe {
            cbm_doclink_md_segment(
                self.md,
                c_string(path).as_ptr(),
                first,
                last,
                ptr::null(),
            )
            .as_ref()
        }
    }
}

fn path(node: &Node) -> &[u8] {
    // SAFETY: A graph node lends its strings for the same lifetime as the node.
    unsafe { bytes(node.file_path) }.unwrap_or_default()
}

fn label(node: &Node) -> &[u8] {
    // SAFETY: A graph node lends its strings for the same lifetime as the node.
    unsafe { bytes(node.label) }.unwrap_or_default()
}

fn qn(node: &Node) -> &[u8] {
    // SAFETY: A graph node lends its strings for the same lifetime as the node.
    unsafe { bytes(node.qualified_name) }.unwrap_or_default()
}

fn test_path(node: &Node) -> bool {
    // SAFETY: The graph owns a valid path string, if present.
    unsafe { cbm_doclink_md_test_path(node.file_path) }
}

fn split_last(value: &[u8], delimiter: u8) -> Option<(&[u8], &[u8])> {
    let pos = value.iter().rposition(|&b| b == delimiter)?;
    Some((&value[..pos], &value[pos + 1..]))
}

fn split_first(value: &[u8], delimiter: u8) -> Option<(&[u8], &[u8])> {
    let pos = value.iter().position(|&b| b == delimiter)?;
    Some((&value[..pos], &value[pos + 1..]))
}

fn dirname(path: &[u8]) -> &[u8] {
    split_last(path, b'/').map_or(b"", |(dir, _)| dir)
}

fn trunc(value: &[u8], capacity: usize) -> &[u8] {
    &value[..value.len().min(capacity - 1)]
}

fn bounded(parts: &[&[u8]], capacity: usize) -> Vec<u8> {
    let mut value = parts.concat();
    value.truncate(capacity - 1);
    value
}

struct Module {
    file: Vec<u8>,
    qn_base: Vec<u8>,
    is_package: bool,
}

struct Alias {
    level: c_int,
    source: Vec<u8>,
    original: Vec<u8>,
}

struct Config {
    dir: Vec<u8>,
    primary: Vec<u8>,
    extlinks: Vec<Vec<u8>>,
    intersphinx: Vec<Vec<u8>>,
}

struct Index {
    project: CString,
    repo: Option<Vec<u8>>,
    run_paths: Vec<Option<Vec<u8>>>,
    modules: HashMap<Vec<u8>, Vec<Module>>,
    roots: HashSet<Vec<u8>>,
    aliases: HashMap<Vec<u8>, HashMap<Vec<u8>, Alias>>,
    module_nodes: HashMap<Vec<u8>, *const Node>,
    configs: Vec<Config>,
}

impl Index {
    fn build_modules(&mut self, graph: &Graph) {
        let packages: HashSet<_> = graph
            .by_label(c"File")
            .filter_map(|node| match split_last(path(node), b'/') {
                Some((dir, b"__init__.py")) => Some(dir),
                _ => None,
            })
            .collect();
        for node in graph.by_label(c"File") {
            let file = path(node);
            let Some(stem) = file.strip_suffix(b".py") else {
                continue;
            };
            if stem.is_empty() || file.len() >= PATH_CAP {
                continue;
            }
            let is_package =
                file.rsplit(|&b| b == b'/').next() == Some(b"__init__.py");
            let stem = if is_package {
                let Some((dir, _)) = split_last(stem, b'/') else {
                    continue;
                };
                dir
            } else {
                stem
            };
            let mut dir = if is_package { stem } else { dirname(stem) };
            while packages.contains(dir) {
                let Some((parent, _)) = split_last(dir, b'/') else {
                    dir = b"";
                    break;
                };
                dir = parent;
            }
            let start = if dir.is_empty() { 0 } else { dir.len() + 1 };
            if start >= stem.len() {
                continue;
            }
            let dotted = |value: &[u8]| -> Vec<u8> {
                value
                    .iter()
                    .map(|&b| if b == b'/' { b'.' } else { b })
                    .collect()
            };
            let name = dotted(&stem[start..]);
            self.roots.insert(
                name.split(|&b| b == b'.')
                    .next()
                    .unwrap_or_default()
                    .to_vec(),
            );
            self.modules.entry(name).or_default().push(Module {
                file: file.to_vec(),
                qn_base: [self.project.as_bytes(), b".", &dotted(stem)].concat(),
                is_package,
            });
        }
        for node in graph.by_label(c"Module") {
            let file = path(node);
            if file.ends_with(b".py") {
                self.module_nodes.entry(file.to_vec()).or_insert(node);
            }
        }
    }

    fn read_scope(&mut self, path: &[u8], scope: &[u8]) {
        let mut config = Config {
            dir: dirname(path).to_vec(),
            primary: b"py".to_vec(),
            extlinks: Vec::new(),
            intersphinx: Vec::new(),
        };
        let mut is_config = false;
        for line in scope.split(|&b| b == b'\n').filter(|line| !line.is_empty())
        {
            let fields: Vec<_> =
                line.split(|&b| b == b'\t').take(FIELDS).collect();
            match fields.as_slice() {
                [b"I", level, source, original, alias] => {
                    self.aliases
                        .entry(path.to_vec())
                        .or_default()
                        .entry(alias.to_vec())
                        .or_insert_with(|| Alias {
                            // SAFETY: The temporary C string stays live for the call.
                            level: unsafe {
                                libc::atoi(c_string(level).as_ptr())
                            },
                            source: source.to_vec(),
                            original: original.to_vec(),
                        });
                }
                [b"C", ..] => is_config = true,
                [b"D", primary] => config.primary = primary.to_vec(),
                [b"X", extlink] => config.extlinks.push(extlink.to_vec()),
                [b"S", name] => config.intersphinx.push(name.to_vec()),
                _ => {}
            }
        }
        if is_config {
            self.configs.push(config);
        }
    }

    fn config(&self, doc: &[u8]) -> Option<&Config> {
        let mut dir = dirname(doc);
        if dir.len() >= PATH_CAP {
            return None;
        }
        loop {
            // Match bsearch's midpoint when a stored scope is duplicated.
            let mut candidates = self.configs.as_slice();
            while !candidates.is_empty() {
                let mid = candidates.len() / 2;
                let config = &candidates[mid];
                candidates = match dir.cmp(&config.dir) {
                    std::cmp::Ordering::Equal => return Some(config),
                    std::cmp::Ordering::Less => &candidates[..mid],
                    std::cmp::Ordering::Greater => &candidates[mid + 1..],
                };
            }
            if dir.is_empty() {
                return None;
            }
            dir = dirname(dir);
        }
    }

    fn run_path(&self, run_file: c_int) -> Option<&[u8]> {
        self.run_paths
            .get(usize::try_from(run_file).ok()?)?
            .as_deref()
    }
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn py_target(target: &[u8]) -> bool {
    target.split(|&b| b == b'.').all(|part| {
        part.first().is_some_and(|b| !b.is_ascii_digit())
            && part.iter().all(|&b| word(b) || !b.is_ascii())
    })
}

fn py_label(kind: &[u8], label: &[u8]) -> bool {
    match kind {
        b"class" | b"exc" | b"exception" => label == b"Class",
        b"meth" | b"method" | b"classmethod" | b"staticmethod"
        | b"decoratormethod" => label == b"Method",
        b"func" | b"function" | b"decorator" | b"deco" => label == b"Function",
        b"attr" | b"attribute" | b"property" => {
            matches!(label, b"Variable" | b"Method")
        }
        b"data" | b"const" => label == b"Variable",
        b"mod" | b"module" => label == b"Module",
        _ => true,
    }
}

impl Index {
    fn dotted<'a>(&self, graph: &'a Graph, dotted: &[u8]) -> Lookup<'a> {
        if dotted.is_empty() || dotted.len() >= PATH_CAP {
            return Lookup::Absent;
        }
        let mut current = dotted.to_vec();
        for _ in 0..=ALIAS_DEPTH {
            match self.dotted_step(graph, &current) {
                Ok(result) => return result,
                Err(next) => current = next,
            }
        }
        Lookup::Absent
    }

    // A re-export supplies the name to try on the next pass.
    fn dotted_step<'a>(
        &self,
        graph: &'a Graph,
        dotted: &[u8],
    ) -> Result<Lookup<'a>, Vec<u8>> {
        let mut ends = [0; PIECES];
        let mut count = 0;
        for (i, end) in dotted
            .iter()
            .enumerate()
            .filter_map(|(i, &b)| (b == b'.').then_some(i))
            .chain(std::iter::once(dotted.len()))
            .take(PIECES)
            .enumerate()
        {
            ends[i] = end;
            count = i + 1;
        }
        let Some((end, modules)) = ends[..count].iter().rev().find_map(|&end| {
            self.modules
                .get(&dotted[..end])
                .map(|modules| (end, modules))
        }) else {
            return Ok(Lookup::Absent);
        };
        let [module] = modules.as_slice() else {
            return Ok(Lookup::Ambiguous);
        };
        let rest = dotted.get(end + 1..).unwrap_or_default();
        if rest.is_empty() {
            let target = self
                .module_nodes
                .get(module.file.as_slice())
                .map(|&node| {
                    // SAFETY: The complete graph owns each cached node until index destruction.
                    unsafe { &*node }
                })
                .or_else(|| {
                    if module.is_package {
                        graph.folder(dirname(&module.file))
                    } else {
                        None
                    }
                });
            return Ok(
                target.map_or(Lookup::Absent, |node| Lookup::Hit(node, true))
            );
        }
        if let Some(node) =
            graph.by_qn(&bounded(&[&module.qn_base, b".", rest], PATH_CAP * 2))
        {
            return Ok(Lookup::Hit(node, true));
        }
        if module.is_package {
            let first = split_first(rest, b'.').map_or(rest, |(first, _)| first);
            if let Some(alias) = self
                .aliases
                .get(module.file.as_slice())
                .and_then(|a| a.get(first))
            {
                let source = if alias.level > 0 {
                    let mut package = &dotted[..end];
                    for _ in 1..alias.level {
                        let Some((parent, _)) = split_last(package, b'.') else {
                            package = b"";
                            break;
                        };
                        package = parent;
                    }
                    join_dotted(&[package, &alias.source], PATH_CAP)
                } else {
                    trunc(&alias.source, PATH_CAP).to_vec()
                };
                let separator: &[u8] =
                    if source.is_empty() { b"" } else { b"." };
                let next = [
                    source.as_slice(),
                    separator,
                    &alias.original,
                    &rest[first.len()..],
                ]
                .concat();
                if !next.is_empty() && next.len() < PATH_CAP {
                    return Err(next);
                }
            }
        }
        Ok(Lookup::Absent)
    }

    fn unique_python<'a>(
        &self,
        graph: &'a Graph,
        target: &[u8],
        kind: &[u8],
        module: &[u8],
        directive: bool,
    ) -> Lookup<'a> {
        let module_base = self
            .modules
            .get(module)
            .and_then(|modules| match modules.as_slice() {
                [module] => Some(module.qn_base.as_slice()),
                _ => None,
            })
            .filter(|_| !module.is_empty());
        let dotted = split_last(target, b'.');
        let bare_allowed = if directive {
            module_base.is_some()
        } else {
            matches!(
                kind,
                b"class" | b"exc" | b"func" | b"data" | b"const" | b"deco"
            )
        };
        if (dotted.is_none() && !bare_allowed) || target.len() >= PATH_CAP - 1 {
            return Lookup::Absent;
        }
        let name = dotted.map_or(target, |(_, name)| name);
        let suffix = [b".", target].concat();
        let (mut hit, mut in_module, mut test_hits) = (None, None, false);
        let (mut hits, mut module_hits) = (0, 0);
        for node in graph.by_name(name) {
            let node_label = label(node);
            if !matches!(
                node_label,
                b"Class"
                    | b"Function"
                    | b"Method"
                    | b"Variable"
                    | b"Module"
                    | b"Field"
                    | b"Enum"
                    | b"Interface"
                    | b"Type"
            ) || !py_label(kind, node_label)
                || !path(node).ends_with(b".py")
                || !qn(node).ends_with(&suffix)
            {
                continue;
            }
            if test_path(node) {
                test_hits = true;
                continue;
            }
            hit = Some(node);
            hits += 1;
            if module_base.is_some_and(|base| {
                qn(node)
                    .strip_prefix(base)
                    .is_some_and(|rest| rest.starts_with(b"."))
            }) {
                in_module = Some(node);
                module_hits += 1;
            }
        }
        if module_base.is_some() {
            if (directive || hits > 1) && module_hits > 0 {
                (hit, hits) = (in_module, module_hits);
            } else if directive {
                hits = 0;
            }
        }
        match hits {
            1 => hit.map_or(Lookup::Absent, |node| Lookup::Hit(node, false)),
            0 if test_hits => Lookup::TestOnly,
            0 => Lookup::Absent,
            _ => Lookup::Ambiguous,
        }
    }

    fn resolve_python<'a>(
        &self,
        graph: &'a Graph,
        target: &[u8],
        kind: &[u8],
        scope: (&[u8], &[u8]),
        specific: bool,
        directive: bool,
    ) -> Lookup<'a> {
        let (module, class) = scope;
        let mut forms = Vec::with_capacity(4);
        if specific {
            if !module.is_empty() && !class.is_empty() {
                forms.push(bounded(
                    &[module, b".", class, b".", target],
                    PATH_CAP,
                ));
            }
            if !module.is_empty() {
                forms.push(bounded(&[module, b".", target], PATH_CAP));
            }
            forms.push(trunc(target, PATH_CAP).to_vec());
        } else {
            forms.push(trunc(target, PATH_CAP).to_vec());
            if !class.is_empty() {
                forms.push(bounded(&[class, b".", target], PATH_CAP));
            }
            if !module.is_empty() {
                forms.push(bounded(&[module, b".", target], PATH_CAP));
                if !class.is_empty() {
                    forms.push(bounded(
                        &[module, b".", class, b".", target],
                        PATH_CAP,
                    ));
                }
            }
        }
        let module_kind = matches!(kind, b"mod" | b"module" | b"obj");
        for form in forms {
            let result = self.dotted(graph, &form);
            if let Lookup::Hit(node, _) = result
                && (module_kind || !matches!(label(node), b"Module" | b"Folder"))
            {
                return result;
            }
        }
        self.unique_python(graph, target, kind, module, directive)
    }

    fn missing_python(&self, target: &[u8]) -> Outcome {
        if let Some((root, _)) = split_first(target, b'.')
            && root.len() < PATH_CAP
            && self.roots.contains(root)
        {
            Outcome::unresolved(Reason::Missing)
        } else {
            Outcome::LOCAL
        }
    }
}

fn join_dotted(parts: &[&[u8]], capacity: usize) -> Vec<u8> {
    let mut value = parts
        .iter()
        .copied()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(&b'.');
    value.truncate(capacity - 1);
    value
}

const PY_ROLES: &[&[u8]] = &[
    b"func", b"class", b"meth", b"attr", b"mod", b"exc", b"data", b"obj",
    b"const", b"deco",
];
const C_ROLES: &[&[u8]] = &[
    b"func",
    b"macro",
    b"struct",
    b"union",
    b"enum",
    b"enumerator",
    b"type",
    b"member",
    b"data",
    b"var",
];
const PY_OBJECTS: &[&[u8]] = &[
    b"class",
    b"exception",
    b"method",
    b"classmethod",
    b"staticmethod",
    b"attribute",
    b"property",
    b"function",
    b"decorator",
    b"decoratormethod",
    b"data",
    b"module",
];
const C_OBJECTS: &[&[u8]] = &[
    b"function",
    b"macro",
    b"type",
    b"struct",
    b"union",
    b"enum",
    b"enumerator",
    b"member",
    b"var",
];

fn domain<'a>(
    name: &'a [u8],
    primary: &'a [u8],
    object: bool,
) -> (&'a [u8], &'a [u8]) {
    if let Some((domain, rest)) = split_first(name, b':') {
        return (trunc(domain, PATH_CAP), rest);
    }
    let member = match (primary, object) {
        (b"py", false) => PY_ROLES.contains(&name),
        (b"c", false) => C_ROLES.contains(&name),
        (b"py", true) => PY_OBJECTS.contains(&name) || name == b"currentmodule",
        (b"c", true) => {
            C_OBJECTS.contains(&name)
                || matches!(
                    name,
                    b"namespace" | b"namespace-push" | b"namespace-pop"
                )
        }
        _ => false,
    };
    (if member { primary } else { b"std" }, name)
}

fn trim_start_space(value: &[u8]) -> &[u8] {
    let count = value.iter().take_while(|&&b| b == b' ').count();
    &value[count..]
}

fn trim_end(value: &[u8], remove: impl Fn(u8) -> bool) -> &[u8] {
    let end = value.iter().rposition(|&b| !remove(b)).map_or(0, |i| i + 1);
    &value[..end]
}

fn parse_target(content: &[u8]) -> (Vec<u8>, bool, bool) {
    let mut cleaned = Vec::new();
    let mut input = content.iter().copied().peekable();
    while cleaned.len() < PATH_CAP - 1 {
        let Some(byte) = input.next() else { break };
        if byte == b'\\' && matches!(input.peek(), Some(b' ' | b'\t')) {
            input.next();
        } else {
            cleaned.push(byte);
        }
    }
    let mut target = cleaned.as_slice();
    if let Some(title) = target.strip_suffix(b">")
        && let Some((prefix, inner)) = split_last(title, b'<')
        && !prefix.is_empty()
        && !inner.is_empty()
        && !inner.contains(&b'>')
    {
        target = trim_end(trim_start_space(inner), |b| b == b' ');
    }
    let mut bang = false;
    for _ in 0..2 {
        if let Some(rest) = target.strip_prefix(b"!") {
            target = rest;
            bang = true;
        }
        target = target.strip_prefix(b"~").unwrap_or(target);
    }
    let specific = target.starts_with(b".");
    target = target.strip_prefix(b".").unwrap_or(target);
    target = target.strip_suffix(b"()").unwrap_or(target);
    (
        trim_end(trim_start_space(target), |b| b == b' ').to_vec(),
        bang,
        specific,
    )
}

fn c_file(path: &[u8]) -> bool {
    let extensions: &[&[u8]] = &[
        b".c", b".h", b".cc", b".cpp", b".cxx", b".hh", b".hpp", b".hxx",
    ];
    extensions.iter().any(|extension| path.ends_with(extension))
}

fn c_definition(node: &Node) -> bool {
    matches!(
        label(node),
        b"Function" | b"Type" | b"Variable" | b"Field" | b"Method"
    ) || node.end_line > node.start_line
}

fn c_name<'a>(
    graph: &'a Graph,
    name: &[u8],
    data: bool,
    in_file: Option<&[u8]>,
) -> Lookup<'a> {
    let (mut hit, mut definition) = (None, None);
    let (mut hits, mut definitions) = (0, 0);
    for node in graph.by_name(name) {
        let file = path(node);
        let accepted = match label(node) {
            b"Function" | b"Class" | b"Enum" | b"Struct" | b"Type" => true,
            b"Variable" => data,
            b"Method" => file.ends_with(b".c") || file.ends_with(b".h"),
            _ => false,
        };
        if !accepted || !c_file(file) {
            continue;
        }
        let is_definition = c_definition(node);
        if let Some(in_file) = in_file {
            if file != in_file {
                continue;
            }
        } else if test_path(node) || !is_definition {
            continue;
        }
        hit = Some(node);
        hits += 1;
        if is_definition {
            definition = Some(node);
            definitions += 1;
        }
    }
    if in_file.is_some() && hits > 1 && definitions == 1 {
        return definition
            .map_or(Lookup::Absent, |node| Lookup::Hit(node, true));
    }
    match hits {
        0 => Lookup::Absent,
        1 => hit
            .map_or(Lookup::Absent, |node| Lookup::Hit(node, in_file.is_some())),
        _ => Lookup::Ambiguous,
    }
}

fn c_member<'a>(
    graph: &'a Graph,
    owner: Option<&[u8]>,
    name: &[u8],
) -> Lookup<'a> {
    let suffix =
        owner.map(|owner| bounded(&[b".", owner, b".", name], PATH_CAP));
    let mut hit = None;
    for node in graph.by_name(name) {
        if label(node) != b"Field"
            || !c_file(path(node))
            || test_path(node)
            || suffix
                .as_ref()
                .is_some_and(|suffix| !qn(node).ends_with(suffix))
        {
            continue;
        }
        if hit.is_some() {
            return Lookup::Ambiguous;
        }
        hit = Some(node);
    }
    hit.map_or(Lookup::Absent, |node| Lookup::Hit(node, false))
}

fn c_identifier(name: &[u8]) -> bool {
    name.first().is_some_and(|b| !b.is_ascii_digit())
        && name.iter().copied().all(word)
}

fn strip_c_keyword(target: &[u8]) -> &[u8] {
    let keywords: &[&[u8]] = &[b"struct ", b"union ", b"enum ", b"typedef "];
    keywords
        .iter()
        .find_map(|keyword| target.strip_prefix(*keyword))
        .unwrap_or(target)
}

fn c_role(graph: &Graph, kind: &[u8], target: &[u8]) -> Outcome {
    let mut cleaned = Vec::new();
    let mut input = strip_c_keyword(target).iter().copied().peekable();
    while cleaned.len() < PATH_CAP - 1 {
        let Some(byte) = input.next() else { break };
        if byte == b'-' && input.peek() == Some(&b'>') {
            input.next();
            cleaned.push(b'.');
        } else {
            cleaned.push(byte);
        }
    }
    let target = trim_end(&cleaned, |b| matches!(b, b' ' | b'*'));
    let target = trim_start_space(target.strip_suffix(b"()").unwrap_or(target));
    let (owner, name) =
        split_last(target, b'.').map_or((None, target), |(prefix, name)| {
            (
                Some(
                    split_last(prefix, b'.').map_or(prefix, |(_, owner)| owner),
                ),
                name,
            )
        });
    if !c_identifier(name) || owner.is_some_and(|owner| !c_identifier(owner)) {
        return Outcome::unresolved(Reason::Unparseable);
    }
    let result = if kind == b"member" || owner.is_some() {
        c_member(graph, owner, name)
    } else {
        c_name(graph, name, matches!(kind, b"data" | b"var"), None)
    };
    let absent = if matches!(result, Lookup::Absent)
        && graph.by_name(name).any(|node| c_file(path(node)))
    {
        Outcome::unresolved(Reason::Missing)
    } else {
        Outcome::LOCAL
    };
    result.outcome(absent)
}

fn c_signature_name<'a>(kind: &[u8], signature: &'a [u8]) -> Option<&'a [u8]> {
    if kind == b"function" {
        for (i, &byte) in signature.iter().enumerate() {
            if byte != b'(' {
                continue;
            }
            let Some(pointer) =
                trim_start_space(&signature[i + 1..]).strip_prefix(b"*")
            else {
                continue;
            };
            let pointer = trim_start_space(pointer);
            let len = pointer.iter().take_while(|&&b| word(b)).count();
            if len > 0
                && let Some(after) =
                    trim_start_space(&pointer[len..]).strip_prefix(b")")
                && trim_start_space(after).starts_with(b"(")
            {
                return Some(trunc(&pointer[..len], PATH_CAP));
            }
        }
        return signature.split_inclusive(|&b| b == b'(').find_map(|part| {
            let part = part.strip_suffix(b"(")?;
            let name =
                trim_end(part, |b| b == b' ').rsplit(|&b| !word(b)).next()?;
            c_identifier(name).then(|| trunc(name, PATH_CAP))
        });
    }
    let signature = if kind == b"macro" {
        signature
    } else {
        strip_c_keyword(signature)
    };
    let mut identifiers = signature.split(|&b| !word(b));
    let name = if kind == b"macro" {
        identifiers.next().filter(|name| c_identifier(name))?
    } else {
        identifiers.rfind(|name| c_identifier(name))?
    };
    (name.len() < PATH_CAP).then_some(name)
}

fn normalize(base: &[u8], path: &[u8]) -> Option<Vec<u8>> {
    let separator: &[u8] = if base.is_empty() || path.is_empty() {
        b""
    } else {
        b"/"
    };
    let joined = bounded(&[base, separator, path], PATH_CAP * 2);
    let mut segments = Vec::new();
    for segment in joined.split(|&b| b == b'/') {
        match segment {
            b"" | b"." => {}
            b".." => {
                segments.pop()?;
            }
            _ if segments.len() < PIECES * 2 => segments.push(segment),
            _ => return None,
        }
    }
    let mut normalized = Vec::new();
    for segment in segments {
        if normalized.len() + segment.len() + 2 > PATH_CAP {
            return None;
        }
        if !normalized.is_empty() {
            normalized.push(b'/');
        }
        normalized.extend_from_slice(segment);
    }
    Some(normalized)
}

fn read_include(repo: &[u8], path: &[u8]) -> Option<Vec<u8>> {
    let absolute = c_string(&bounded(&[repo, b"/", path], PATH_CAP * 2));
    // SAFETY: The path and mode are live C strings.
    let file = unsafe { cbm_fopen(absolute.as_ptr(), c"rb".as_ptr()) };
    if file.is_null() {
        return None;
    }
    let mut text = vec![0; INCLUDE_FILE_MAX];
    // SAFETY: file is open and the buffer holds at least INCLUDE_FILE_MAX writable bytes.
    let len = unsafe {
        let len = libc::fread(text.as_mut_ptr().cast(), 1, text.len(), file);
        libc::fclose(file);
        len
    };
    text.truncate(len);
    Some(text)
}

fn number(value: &mut &[u8]) -> Option<u32> {
    let digits = value.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let (prefix, rest) = value.split_at(digits);
    *value = rest;
    Some(prefix.iter().fold(0, |acc, &b| {
        if acc < u32::MAX / 10 {
            acc * 10 + u32::from(b - b'0')
        } else {
            u32::MAX
        }
    }))
}

fn line_span(mut value: &[u8]) -> (u32, u32) {
    let (mut first, mut last) = (0, 0);
    while !value.is_empty() {
        if matches!(value[0], b' ' | b',') {
            value = &value[1..];
            continue;
        }
        let start = number(&mut value);
        let (start, end) = if let Some(rest) = value.strip_prefix(b"-") {
            value = rest;
            (start.unwrap_or(1), number(&mut value).unwrap_or(u32::MAX))
        } else if let Some(start) = start {
            (start, start)
        } else {
            value = &value[1..];
            continue;
        };
        if start > 0 && end >= start {
            first = if first == 0 { start } else { first.min(start) };
            last = last.max(end);
        }
    }
    (first, last)
}

impl Index {
    fn file<'a>(
        &self,
        graph: &'a Graph,
        relative: &[u8],
        folder_too: bool,
    ) -> Result<&'a Node, Outcome> {
        if !relative.is_empty() {
            if let Some(file) = graph.file(&self.project, relative) {
                return Ok(file);
            }
            if folder_too && let Some(folder) = graph.folder(relative) {
                return Ok(folder);
            }
        }
        let dir = dirname(relative);
        Err(if !dir.is_empty() && graph.folder(dir).is_some() {
            Outcome::unresolved(Reason::Missing)
        } else {
            Outcome::LOCAL
        })
    }

    fn doc_path(&self, doc: &[u8], arg: &[u8]) -> Option<Vec<u8>> {
        if let Some(path) = arg.strip_prefix(b"/") {
            normalize(
                self.config(doc).map_or(b"", |config| config.dir.as_slice()),
                path,
            )
        } else {
            normalize(trunc(dirname(doc), PATH_CAP), arg)
        }
    }

    fn include(
        &self,
        graph: &Graph,
        doc: &[u8],
        name: &[u8],
        arg: &[u8],
    ) -> Outcome {
        if arg.contains(&b'$') {
            return Outcome::unresolved(Reason::Unparseable);
        }
        let relative = if name == b"kernel-include" {
            normalize(b"", arg)
        } else {
            self.doc_path(doc, arg)
        };
        relative.map_or(Outcome::LOCAL, |relative| {
            self.file(graph, &relative, false)
                .map_or_else(|outcome| outcome, Outcome::exact)
        })
    }

    fn literal_include(
        &self,
        graph: &Graph,
        doc: &[u8],
        arg: &[u8],
        lines: &[u8],
        py_object: &[u8],
    ) -> Outcome {
        if arg.is_empty() || arg.contains(&b'$') {
            return Outcome::unresolved(Reason::Unparseable);
        }
        let Some(relative) = self.doc_path(doc, arg) else {
            return Outcome::LOCAL;
        };
        let file = match self.file(graph, &relative, false) {
            Ok(file) => file,
            Err(outcome) => return outcome,
        };
        if !py_object.is_empty() {
            let target = relative.strip_suffix(b".py").and_then(|stem| {
                let stem = stem.strip_suffix(b"/__init__").unwrap_or(stem);
                let dotted: Vec<_> = stem
                    .iter()
                    .map(|&b| if b == b'/' { b'.' } else { b })
                    .collect();
                graph.by_qn(&bounded(
                    &[self.project.as_bytes(), b".", &dotted, b".", py_object],
                    PATH_CAP * 2,
                ))
            });
            return target
                .map_or(Outcome::unresolved(Reason::Missing), Outcome::exact);
        }
        let (first, mut last) = line_span(lines);
        if first == 0 {
            return Outcome::exact(file);
        }
        if last == u32::MAX
            && let Some(text) = self
                .repo
                .as_deref()
                .and_then(|repo| read_include(repo, &relative))
        {
            let count = text.iter().filter(|&&b| b == b'\n').count() as u32
                + u32::from(text.last().is_some_and(|&b| b != b'\n'));
            last = count.max(first);
        }
        if last == u32::MAX {
            Outcome::edge(file, true, first, 0)
        } else {
            Outcome::edge(
                graph.segment(&relative, first, last).unwrap_or(file),
                true,
                first,
                last,
            )
        }
    }

    fn kernel_doc(&self, graph: &Graph, arg: &[u8], name: &[u8]) -> Outcome {
        if arg.is_empty() {
            return Outcome::unresolved(Reason::Unparseable);
        }
        let Some(relative) = normalize(b"", arg) else {
            return Outcome::LOCAL;
        };
        let file = match self.file(graph, &relative, false) {
            Ok(file) => file,
            Err(outcome) => return outcome,
        };
        if name.is_empty() {
            return Outcome::exact(file);
        }
        let mut found = c_name(graph, name, true, Some(&relative));
        if matches!(found, Lookup::Absent) && relative.ends_with(b".h") {
            found = c_name(graph, name, false, None);
        }
        found.outcome(Outcome::unresolved(Reason::Missing))
    }

    fn py_role(
        &self,
        graph: &Graph,
        config: Option<&Config>,
        kind: &[u8],
        content: &[u8],
        module: &[u8],
        class: &[u8],
    ) -> Outcome {
        let (target, bang, specific) = parse_target(content);
        if bang {
            return Outcome::LOCAL;
        }
        if let Some((namespace, _)) = split_first(&target, b':')
            && config.is_some_and(|config| {
                config.intersphinx.iter().any(|name| name == namespace)
            })
        {
            return Outcome::LOCAL;
        }
        if !py_target(&target) {
            return Outcome::unresolved(Reason::Unparseable);
        }
        self.resolve_python(
            graph,
            &target,
            kind,
            (module, class),
            specific,
            false,
        )
        .outcome(self.missing_python(&target))
    }

    fn py_object(
        &self,
        graph: &Graph,
        kind: &[u8],
        target: &[u8],
        module: &[u8],
        name: &[u8],
    ) -> Outcome {
        if kind == b"module" {
            return if py_target(target) {
                self.dotted(graph, target)
                    .outcome(Outcome::unresolved(Reason::Missing))
            } else {
                Outcome::unresolved(Reason::Unparseable)
            };
        }
        if name.is_empty() {
            return Outcome::unresolved(Reason::Unparseable);
        }
        let full = join_dotted(&[module, name], PATH_CAP);
        let result = self.dotted(graph, &full);
        if let Lookup::Hit(node, _) = result
            && !matches!(label(node), b"Module" | b"Folder" | b"File")
        {
            return result.outcome(Outcome::LOCAL);
        }
        self.resolve_python(graph, name, kind, (module, b""), false, true)
            .outcome(Outcome::unresolved(Reason::Missing))
    }

    fn autodoc(
        &self,
        graph: &Graph,
        kind: &[u8],
        target: &[u8],
        module: &[u8],
    ) -> Outcome {
        let target = trunc(target, PATH_CAP);
        let target = trim_end(
            split_first(target, b'(').map_or(target, |(name, _)| name),
            |b| b == b' ',
        );
        if !py_target(target) {
            return Outcome::unresolved(Reason::Unparseable);
        }
        let full = if kind == b"automodule" {
            target.to_vec()
        } else {
            join_dotted(&[module, target], PATH_CAP)
        };
        let mut found = self.dotted(graph, &full);
        if !matches!(found, Lookup::Hit(..)) && full != target {
            found = self.dotted(graph, target);
        }
        if matches!(found, Lookup::Hit(..)) {
            found.outcome(Outcome::LOCAL)
        } else {
            Outcome::unresolved(Reason::Missing)
        }
    }

    fn extlink(&self, graph: &Graph, content: &[u8]) -> Outcome {
        let (target, _, _) = parse_target(content);
        if target.is_empty() {
            return Outcome::unresolved(Reason::Unparseable);
        }
        let first = target
            .iter()
            .position(|&b| b != b'/')
            .unwrap_or(target.len());
        let Some(relative) = normalize(b"", &target[first..]) else {
            return Outcome::LOCAL;
        };
        self.file(graph, &relative, true)
            .map_or_else(|outcome| outcome, Outcome::exact)
    }
}

impl Index {
    fn resolve(
        &self,
        graph: &Graph,
        doc: &[u8],
        raw: &[u8],
        syntax: c_int,
    ) -> Outcome {
        if raw.len() >= RAW_CAP {
            return Outcome::unresolved(Reason::Unparseable);
        }
        let mut fields = raw.split(|&b| b == b'\t');
        let [_, name, target, module, class, _, full_name, _] =
            std::array::from_fn::<_, FIELDS, _>(|_| {
                fields.next().unwrap_or_default()
            });
        let config = self.config(doc);
        let primary =
            config.map_or(b"py".as_slice(), |config| config.primary.as_slice());
        // Syntax IDs are mapped by the C resolver adapter.
        match syntax {
            1 => match domain(name, primary, false) {
                (b"py", role) if PY_ROLES.contains(&role) => {
                    self.py_role(graph, config, role, target, module, class)
                }
                (b"c", role) if C_ROLES.contains(&role) => {
                    let (target, bang, _) = parse_target(target);
                    if bang {
                        Outcome::LOCAL
                    } else {
                        c_role(graph, role, &target)
                    }
                }
                (b"std", role)
                    if config.is_some_and(|config| {
                        config.extlinks.iter().any(|ext| ext == role)
                    }) =>
                {
                    self.extlink(graph, target)
                }
                _ => Outcome::LOCAL,
            },
            2 => match domain(name, primary, true) {
                (b"py", directive) if PY_OBJECTS.contains(&directive) => {
                    self.py_object(graph, directive, target, module, full_name)
                }
                (b"c", directive) if C_OBJECTS.contains(&directive) => {
                    let Some(name) = c_signature_name(directive, target) else {
                        return Outcome::unresolved(Reason::Unparseable);
                    };
                    let found = if directive == b"member" {
                        c_member(graph, None, name)
                    } else {
                        c_name(graph, name, directive == b"var", None)
                    };
                    found.outcome(Outcome::unresolved(Reason::Missing))
                }
                _ => Outcome::LOCAL,
            },
            3 => self.autodoc(graph, name, target, module),
            4 => self.include(graph, doc, name, target),
            5 => self.literal_include(graph, doc, name, target, module),
            6 => self.kernel_doc(graph, name, target),
            _ => Outcome::LOCAL,
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rst_links_build(
    project: *const c_char,
    repo: *const c_char,
    graph: *const c_void,
    files: *const BuildFile,
    file_count: c_int,
    run_count: c_int,
) -> *mut c_void {
    if project.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: The adapter supplies live project and repository strings and build files.
    let mut index = Index {
        project: unsafe { CStr::from_ptr(project) }.to_owned(),
        repo: unsafe { bytes(repo) }.map(<[u8]>::to_vec),
        run_paths: vec![None; run_count.max(0) as usize],
        modules: HashMap::new(),
        roots: HashSet::new(),
        aliases: HashMap::new(),
        module_nodes: HashMap::new(),
        configs: Vec::new(),
    };
    index.build_modules(&Graph {
        raw: graph,
        md: ptr::null(),
    });
    if file_count > 0 {
        // SAFETY: The build file array is borrowed for the duration of this call.
        for file in unsafe { slice::from_raw_parts(files, file_count as usize) }
        {
            // SAFETY: The adapter keeps both strings alive through the build.
            let path = unsafe { bytes(file.path) };
            if file.run_file >= 0
                && let Some(slot) =
                    index.run_paths.get_mut(file.run_file as usize)
            {
                *slot = path.map(<[u8]>::to_vec);
            }
            if let (Some(path), Some(scope)) =
                (path, unsafe { bytes(file.scope) })
                && scope.starts_with(b"py1\n")
            {
                index.read_scope(path, scope);
            }
        }
    }
    index
        .configs
        .sort_by(|left, right| left.dir.cmp(&right.dir));
    Box::into_raw(Box::new(index)).cast()
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rst_links_destroy(index: *mut c_void) {
    // SAFETY: The adapter returns each boxed index exactly once.
    drop(unsafe { Box::from_raw(index.cast::<Index>()) });
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_rst_links_resolve(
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
    let outcome = match (index.run_path(run_file), unsafe { bytes(raw) }) {
        (Some(doc), Some(raw)) => {
            if syntax == 0 {
                return false; // The adapter handles Markdown delegation.
            }
            index.resolve(&Graph { raw: graph, md }, doc, raw, syntax)
        }
        _ => Outcome::unresolved(Reason::Unparseable),
    };
    // SAFETY: The caller provides writable storage for one native outcome.
    unsafe { out.write(outcome) };
    true
}
