//! Resolve extracted Markdown references against the complete generation's graph.
//! The graph owns nodes, and the native pipeline owns the project and file paths.
//! The resolver borrows those through destroy and is read-only after build.

use crate::native_graph_buffer::{
    Node, cbm_gbuf_find_by_label, cbm_gbuf_find_by_name,
};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::marker::PhantomData;
use std::{ptr, slice};

const PATH_CAP: usize = 1024;
const MAX_PIECES: usize = 80;
const CODE_LABELS: &[&CStr] = &[
    c"Function",
    c"Method",
    c"Class",
    c"Struct",
    c"Interface",
    c"Trait",
    c"Enum",
    c"Type",
    c"Variable",
    c"Constant",
    c"Field",
    c"Table",
    c"View",
    c"Trigger",
];

#[repr(C)]
pub(crate) struct BuildFile {
    path: *const c_char,
    scope: *const c_char,
    run_file: c_int,
}

#[repr(C)]
struct Span {
    shape: c_int,
    path: *const c_char,
    member: *const c_char,
    first: u32,
    last: u32,
    instance: bool,
    colon: bool,
}

#[repr(C)]
pub(crate) struct Outcome {
    kind: c_int,
    target: *const Node,
    exact: bool,
    reason: c_int,
    first: u32,
    last: u32,
}

#[derive(Clone, Copy)]
#[repr(i32)]
enum Reason {
    Missing = 0,
    Ambiguous = 1,
    TestOnly = 3,
    Unparseable = 6,
}

impl Outcome {
    fn edge(&mut self, target: NodeRef<'_>, first: u32, last: u32) {
        self.kind = 0;
        self.target = target.0;
        self.exact = true;
        self.first = first;
        self.last = last;
    }

    fn unresolved(&mut self, reason: Reason) {
        self.kind = 1;
        self.reason = reason as c_int;
    }

    fn local(&mut self) {
        self.kind = 2;
    }
}

unsafe extern "C" {
    fn cbm_doclink_md_classify_span(
        raw: *const c_char,
        len: usize,
        buf: *mut c_char,
        cap: usize,
        out: *mut Span,
    ) -> bool;
    fn cbm_doclink_md_line_fragment(
        frag: *const c_char,
        first: *mut u32,
        last: *mut u32,
    ) -> bool;
    fn mori_md_file_node(
        graph: *const c_void,
        project: *const c_char,
        path: *const c_char,
    ) -> *const Node;
    fn mori_md_file_kind(path: *const c_char, base: *const c_char) -> c_int;
    fn mori_md_read_member_file(
        path: *const c_char,
        len: *mut usize,
    ) -> *mut c_char;
    fn mori_md_free_member_file(text: *mut c_char);
}

// SAFETY: A non-null pointer must refer to a NUL-terminated string live for 'a.
unsafe fn cstr<'a>(raw: *const c_char) -> Option<&'a CStr> {
    if raw.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(raw) })
    }
}

#[derive(Clone, Copy)]
struct NodeRef<'a>(&'a Node);

impl<'a> NodeRef<'a> {
    fn label(self) -> &'a CStr {
        // SAFETY: These strings belong to the borrowed native node.
        unsafe { cstr(self.0.label) }.unwrap_or(c"")
    }

    fn name(self) -> Option<&'a [u8]> {
        unsafe { cstr(self.0.name) }.map(CStr::to_bytes)
    }

    fn qn(self) -> &'a [u8] {
        unsafe { cstr(self.0.qualified_name) }
            .unwrap_or(c"")
            .to_bytes()
    }

    fn path(self) -> Option<&'a [u8]> {
        unsafe { cstr(self.0.file_path) }.map(CStr::to_bytes)
    }

    fn covers(self, first: u32, last: u32) -> bool {
        self.0.start_line > 0
            && self.0.start_line as u32 <= first
            && self.0.end_line as u32 >= last
    }

    fn span(self) -> i32 {
        self.0.end_line.wrapping_sub(self.0.start_line)
    }
}

// The native buffer and its secondary indexes are immutable through resolution.
#[derive(Clone, Copy)]
struct Graph<'a>(*const c_void, PhantomData<&'a Node>);

impl<'a> Graph<'a> {
    fn nodes(
        self,
        key: &CStr,
        find: unsafe extern "C" fn(
            *const c_void,
            *const c_char,
            *mut *const *const Node,
            *mut c_int,
        ) -> c_int,
    ) -> impl Iterator<Item = NodeRef<'a>> {
        let mut nodes = ptr::null();
        let mut count = 0;
        // SAFETY: The graph lends its node pointer array. The lookup does not keep the key.
        let status =
            unsafe { find(self.0, key.as_ptr(), &mut nodes, &mut count) };
        let nodes = if status == 0 && !nodes.is_null() && count > 0 {
            unsafe { slice::from_raw_parts(nodes, count as usize) }
        } else {
            &[]
        };
        nodes
            .iter()
            .filter_map(|node| unsafe { node.as_ref() }.map(NodeRef))
    }

    fn by_label(self, label: &CStr) -> impl Iterator<Item = NodeRef<'a>> {
        self.nodes(label, cbm_gbuf_find_by_label)
    }

    fn by_name(self, name: &CStr) -> impl Iterator<Item = NodeRef<'a>> {
        self.nodes(name, cbm_gbuf_find_by_name)
    }

    fn file(self, project: &CStr, path: &[u8]) -> Option<NodeRef<'a>> {
        let mut key = [0; PATH_CAP];
        key[..path.len()].copy_from_slice(path);
        // SAFETY: The graph owns the returned node. Normalized paths fit in key.
        unsafe {
            mori_md_file_node(self.0, project.as_ptr(), key.as_ptr().cast())
                .as_ref()
        }
        .map(NodeRef)
    }
}

fn split_last(value: &[u8], delimiter: u8) -> Option<(&[u8], &[u8])> {
    let at = value.iter().rposition(|&b| b == delimiter)?;
    Some((&value[..at], &value[at + 1..]))
}

fn basename(path: &[u8]) -> &[u8] {
    split_last(path, b'/').map_or(path, |(_, base)| base)
}

fn norm_byte(b: u8) -> u8 {
    if b == b'-' {
        b'_'
    } else {
        b.to_ascii_lowercase()
    }
}

fn norm_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter()
            .copied()
            .map(norm_byte)
            .eq(b.iter().copied().map(norm_byte))
}

fn in_list(value: &[u8], list: &[&[u8]]) -> bool {
    list.iter().any(|item| norm_eq(value, item))
}

fn file_kind(path: &[u8]) -> c_int {
    let offset = path.len() - basename(path).len();
    let mut key = [0; PATH_CAP];
    let owned;
    let path = if path.len() < PATH_CAP {
        key[..path.len()].copy_from_slice(path);
        key.as_ptr().cast::<c_char>()
    } else {
        owned = CString::new(path).expect("repository paths contain no NUL");
        owned.as_ptr()
    };
    // SAFETY: The basename is a suffix of the same NUL-terminated path.
    unsafe { mori_md_file_kind(path, path.add(offset)) }
}

fn code_file(path: &[u8]) -> bool {
    file_kind(path) == 2
}

struct Package<'a> {
    chain: Vec<u8>,
    node: NodeRef<'a>,
    file: Option<&'a [u8]>,
}

struct Definition<'a> {
    path: &'a [u8],
    node: NodeRef<'a>,
}

struct Index<'a> {
    project: &'a CStr,
    repo: Option<&'a CStr>,
    run_paths: Vec<Option<&'a [u8]>>,
    basenames: HashSet<&'a [u8]>,
    packages: HashMap<Vec<u8>, Vec<Package<'a>>>,
    top: HashSet<Vec<u8>>,
    defs: Vec<Definition<'a>>,
    adrs: HashMap<&'a [u8], NodeRef<'a>>,
    folders: HashMap<&'a [u8], NodeRef<'a>>,
}

impl<'a> Index<'a> {
    fn build(
        project: &'a CStr,
        repo: Option<&'a CStr>,
        graph: Graph<'a>,
        run_paths: Vec<Option<&'a [u8]>>,
    ) -> Self {
        let mut index = Self {
            project,
            repo,
            run_paths,
            basenames: HashSet::new(),
            packages: HashMap::new(),
            top: HashSet::new(),
            defs: Vec::new(),
            adrs: HashMap::new(),
            folders: HashMap::new(),
        };
        let mut seen_packages = HashSet::new();
        // Keep the graph's File order. The first node for each package key wins.
        for node in graph.by_label(c"File") {
            let Some(path) = node.path().filter(|p| !p.is_empty()) else {
                continue;
            };
            let base = basename(path);
            index.basenames.insert(base);
            if !code_file(path) {
                continue;
            }
            let dir = split_last(path, b'/').map_or(&[][..], |(dir, _)| dir);
            let stem = split_last(base, b'.').map_or(base, |(stem, _)| {
                if stem.is_empty() { base } else { stem }
            });
            let key = &path[..path.len() - base.len() + stem.len()];
            index.add_package(&mut seen_packages, key, node, Some(path));
            if dir.is_empty() {
                index
                    .top
                    .insert(stem.iter().copied().map(norm_byte).collect());
            } else if in_list(stem, &[b"__init__", b"mod", b"index", b"lib"]) {
                index.add_package(&mut seen_packages, dir, node, Some(path));
            }
        }
        for node in graph.by_label(c"Folder") {
            let Some(path) = node.path().filter(|p| !p.is_empty()) else {
                continue;
            };
            index.folders.insert(path, node);
            index.add_package(&mut seen_packages, path, node, None);
            if !path.contains(&b'/') {
                index
                    .top
                    .insert(path.iter().copied().map(norm_byte).collect());
            }
        }
        for node in graph.by_label(c"ADR") {
            if let Some(path) = node.path().filter(|p| !p.is_empty()) {
                index.adrs.insert(path, node);
            }
        }
        for label in CODE_LABELS {
            for node in graph.by_label(label) {
                if let Some(path) = node.path().filter(|p| !p.is_empty()) {
                    index.defs.push(Definition { path, node });
                }
            }
        }
        index.defs.sort_unstable_by_key(|d| {
            (d.path, d.node.0.start_line, d.node.0.id)
        });
        index
    }

    fn add_package(
        &mut self,
        seen: &mut HashSet<&'a [u8]>,
        key: &'a [u8],
        node: NodeRef<'a>,
        file: Option<&'a [u8]>,
    ) {
        if !seen.insert(key) {
            return;
        }
        let split = key.iter().rposition(|&b| matches!(b, b'/' | b'.'));
        let (chain, name) =
            split.map_or((&[][..], key), |at| (&key[..at], &key[at + 1..]));
        if !name.is_empty() {
            let chain = chain
                .iter()
                .map(|&b| if b == b'/' { b'.' } else { b })
                .collect();
            self.packages
                .entry(name.to_vec())
                .or_default()
                .push(Package { chain, node, file });
        }
    }

    fn defs_at<'s>(
        &'s self,
        path: &[u8],
    ) -> impl Iterator<Item = NodeRef<'a>> + use<'a, 's> {
        // Keep this lookup on the node set, since incremental buffers may omit DEFINES edges.
        let start = self.defs.partition_point(|d| d.path < path);
        let end = self.defs[start..].partition_point(|d| d.path == path);
        self.defs[start..start + end].iter().map(|d| d.node)
    }

    fn folder(&self, path: &[u8]) -> Option<NodeRef<'a>> {
        self.folders.get(path).copied()
    }

    fn segment(
        &self,
        path: &[u8],
        first: u32,
        last: u32,
        member: Option<&[u8]>,
    ) -> Result<Option<NodeRef<'a>>, Reason> {
        if first > 0
            && let Some(node) = self
                .defs_at(path)
                .filter(|node| node.covers(first, last))
                .min_by_key(|n| (n.span(), Reverse(n.0.start_line), n.0.id))
        {
            return Ok(Some(node));
        }
        let Some(member) = member else {
            return Ok(None);
        };
        let (name, owner) = member_names(member);
        let name = name.ok_or(Reason::Missing)?;
        let matches =
            self.defs_at(path).filter(|node| node.name() == Some(name));
        let mut hits = Tally::default();
        let mut owned = Tally::default();
        for node in matches {
            hits.record(Some(node));
            if owner.is_some_and(|owner| owned_by(node, name.len(), owner)) {
                owned.record(Some(node));
            }
        }
        match (owned.hits, hits.hits) {
            (1, _) => Ok(owned.value),
            (0, 1) => Ok(hits.value),
            (_, 0) => Err(Reason::Missing),
            _ => Err(Reason::Ambiguous),
        }
    }

    fn file_writes(&self, path: &[u8], member: &[u8]) -> bool {
        let (Some(name), Some(repo)) = (member_names(member).0, self.repo)
        else {
            return true;
        };
        let repo = repo.to_bytes();
        let len = repo.len() + 1 + path.len();
        if len >= PATH_CAP {
            return true;
        }
        let mut abs = [0; PATH_CAP];
        abs[..repo.len()].copy_from_slice(repo);
        abs[repo.len()] = b'/';
        abs[repo.len() + 1..len].copy_from_slice(path);
        let mut text_len = 0;
        // SAFETY: abs is NUL-terminated. The native reader owns the allocation contract.
        let text = unsafe {
            mori_md_read_member_file(abs.as_ptr().cast(), &mut text_len)
        };
        if text.is_null() {
            return true;
        }
        let bytes =
            unsafe { slice::from_raw_parts(text.cast::<u8>(), text_len) };
        let writes = bytes.windows(name.len()).enumerate().any(|(at, part)| {
            part == name
                && (at == 0 || !ident_byte(bytes[at - 1]))
                && bytes.get(at + name.len()).is_none_or(|&b| !ident_byte(b))
        });
        unsafe { mori_md_free_member_file(text) };
        writes
    }
}

fn member_names(member: &[u8]) -> (Option<&[u8]>, Option<&[u8]>) {
    let member = if member.ends_with(b")") {
        let open = member
            .iter()
            .position(|&b| b == b'(')
            .unwrap_or(member.len());
        &member[..open]
    } else {
        member
    };
    let mut parts = member
        .rsplit(|&b| matches!(b, b':' | b'.'))
        .filter(|p| !p.is_empty());
    (parts.next(), parts.next())
}

fn owned_by(node: NodeRef<'_>, name_len: usize, owner: &[u8]) -> bool {
    let qn = node.qn();
    // C requires room for the owner, name, and two additional bytes.
    if qn.len() < name_len + owner.len() + 2 {
        return false;
    }
    let end = qn.len() - name_len - 1;
    qn[end] == b'.'
        && qn[..end]
            .strip_suffix(owner)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with(b"."))
}

fn ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 128
}

struct Tally<T> {
    value: Option<T>,
    hits: u8,
}

impl<T> Default for Tally<T> {
    fn default() -> Self {
        Self {
            value: None,
            hits: 0,
        }
    }
}

impl<T> Tally<T> {
    fn record(&mut self, value: Option<T>) {
        if self.hits == 0 {
            self.value = value;
        }
        self.hits = (self.hits + 1).min(2);
    }
}

const TEST_DIRS: &[&[u8]] = &[
    b"test",
    b"tests",
    b"testing",
    b"__tests__",
    b"spec",
    b"specs",
    b"testdata",
    b"test_data",
    b"fixtures",
    b"e2e",
    b"integration_tests",
    b"testutil",
    b"testutils",
    b"benchmark",
    b"benchmarks",
    b"bench",
    b"mocks",
    b"mock",
    b"fakes",
    b"fake",
    b"testlib",
];

fn test_path(path: &[u8]) -> bool {
    let mut parts = path.rsplit(|&b| b == b'/');
    let base = parts.next().unwrap_or_default();
    if parts.any(|dir| in_list(dir, TEST_DIRS))
        || base.starts_with(b"test_")
        || base == b"conftest.py"
    {
        return true;
    }
    let Some((stem, ext)) = split_last(base, b'.') else {
        return false;
    };
    let lower_ext = !ext.is_empty() && ext.iter().all(u8::is_ascii_lowercase);
    (lower_ext
        && [b"_test".as_slice(), b".test", b".spec"]
            .iter()
            .any(|e| stem.ends_with(e)))
        || (ext == b"rb" && stem.ends_with(b"_spec"))
        || (in_list(ext, &[b"java", b"kt", b"cs", b"scala", b"groovy", b"php"])
            && (stem.ends_with(b"Test") || stem.ends_with(b"Tests")))
}

const TRANSPARENT: &[&[u8]] = &[
    b"src",
    b"lib",
    b"mod",
    b"__init__",
    b"index",
    b"main",
    b"java",
    b"kotlin",
    b"scala",
    b"groovy",
];
const JVM_ROOTS: &[&[u8]] = &[
    b"com",
    b"org",
    b"net",
    b"io",
    b"edu",
    b"gov",
    b"java",
    b"javax",
    b"jakarta",
    b"android",
    b"androidx",
    b"kotlin",
    b"kotlinx",
];
const JVM_EXTS: &[&[u8]] = &[b"java", b"kt", b"kts", b"scala", b"groovy"];
const CASED_TYPE_EXTS: &[&[u8]] =
    &[b"java", b"kt", b"kts", b"scala", b"groovy", b"cs"];
const C_FAMILY_EXTS: &[&[u8]] = &[
    b"c", b"h", b"cc", b"cpp", b"cxx", b"hpp", b"hh", b"hxx", b"ipp", b"inl",
    b"tpp",
];

fn ext_in(path: &[u8], exts: &[&[u8]]) -> bool {
    split_last(basename(path), b'.').is_some_and(|(_, ext)| in_list(ext, exts))
}

fn classlike(label: &CStr) -> bool {
    [
        c"Class",
        c"Struct",
        c"Interface",
        c"Trait",
        c"Enum",
        c"Type",
    ]
    .contains(&label)
}

fn node_chain<'a>(project: &CStr, node: NodeRef<'a>) -> Option<&'a [u8]> {
    let name = node.name().filter(|name| !name.is_empty())?;
    let rest = node
        .qn()
        .strip_prefix(project.to_bytes())?
        .strip_prefix(b".")?;
    let prefix = rest.strip_suffix(name)?;
    if prefix.is_empty() {
        Some(prefix)
    } else {
        prefix.strip_suffix(b".")
    }
}

/// Match an aligned suffix, skipping source-root pieces as needed.
fn chain_match<'a>(
    chain: &'a [u8],
    written: &[&[u8]],
    exact: bool,
    types_exact: bool,
) -> Option<&'a [u8]> {
    let mut remaining = Some(chain).filter(|chain| !chain.is_empty());
    let mut written = written.iter().rev().peekable();
    while let Some(&&want) = written.peek() {
        let chain = remaining?;
        let (left, piece) = split_last(chain, b'.')
            .map_or((None, chain), |(left, part)| (Some(left), part));
        let same = piece == want
            || (!exact
                && norm_eq(piece, want)
                && !(types_exact
                    && piece.first().is_some_and(u8::is_ascii_uppercase)));
        if same {
            written.next();
        } else if !in_list(piece, TRANSPARENT) {
            return None;
        }
        remaining = left;
    }
    Some(remaining.unwrap_or_default())
}

fn rooted(chain_left: &[u8]) -> bool {
    chain_left.is_empty()
        || in_list(
            split_last(chain_left, b'.').map_or(chain_left, |(_, last)| last),
            TRANSPARENT,
        )
}

struct Candidate<'a> {
    node: NodeRef<'a>,
    module_file: Option<&'a [u8]>,
}

impl<'a> Index<'a> {
    fn jvm_folder(&self, dir: &[u8]) -> bool {
        if dir.len() + 1 >= PATH_CAP {
            return false;
        }
        let mut prefix = [0; PATH_CAP];
        prefix[..dir.len()].copy_from_slice(dir);
        prefix[dir.len()] = b'/';
        let prefix = &prefix[..dir.len() + 1];
        let start = self.defs.partition_point(|d| d.path < prefix);
        self.defs.get(start).is_some_and(|d| {
            d.path.starts_with(prefix) && ext_in(d.path, JVM_EXTS)
        })
    }

    fn other_copy(&self, doc: &[u8], file: &[u8]) -> bool {
        let common = doc
            .iter()
            .zip(file)
            .take_while(|(a, b)| a == b)
            .enumerate()
            .filter_map(|(i, (&b, _))| (b == b'/').then_some(i + 1))
            .last()
            .unwrap_or(0);
        let Some(doc_end) = doc[common..].iter().position(|&b| b == b'/') else {
            return false;
        };
        let Some(file_start) = file[common..].iter().position(|&b| b == b'/')
        else {
            return false;
        };
        let suffix = &file[common + file_start..];
        let doc_end = common + doc_end;
        if suffix.iter().filter(|&&b| b == b'/').take(3).count() < 3
            || doc_end + suffix.len() >= PATH_CAP
        {
            return false;
        }
        let mut twin = [0; PATH_CAP];
        twin[..doc_end].copy_from_slice(&doc[..doc_end]);
        twin[doc_end..doc_end + suffix.len()].copy_from_slice(suffix);
        self.defs_at(&twin[..doc_end + suffix.len()])
            .next()
            .is_some()
    }

    fn root_known(&self, graph: Graph<'a>, root: &[u8]) -> bool {
        if root.len() >= PATH_CAP {
            return false;
        }
        let mut key = [0; PATH_CAP];
        for (dst, &src) in key.iter_mut().zip(root) {
            *dst = norm_byte(src);
        }
        if self.top.contains(&key[..root.len()]) {
            return true;
        }
        key[..root.len()].copy_from_slice(root);
        let name = CStr::from_bytes_until_nul(&key)
            .expect("root lookup key is terminated");
        graph.by_name(name).any(|node| {
            classlike(node.label()) && node.path().is_some_and(code_file)
        })
    }

    fn module_item(&self, file: &[u8], name: &[u8]) -> Option<NodeRef<'a>> {
        let mut hits = self.defs_at(file).filter(|node| {
            node.name() == Some(name)
                && ![c"Method", c"Field"].contains(&node.label())
        });
        let hit = hits.next()?;
        hits.next().is_none().then_some(hit)
    }

    fn resolve_name(
        &self,
        graph: Graph<'a>,
        doc: &[u8],
        path: &[u8],
        instance: bool,
        colon: bool,
        out: &mut Outcome,
    ) {
        out.unresolved(Reason::Unparseable);
        let mut parts = [&[][..]; MAX_PIECES];
        let mut count = 0;
        for part in path.split(|&b| b == b'.') {
            let Some(slot) = parts.get_mut(count) else {
                return;
            };
            *slot = part;
            count += 1;
        }
        if count < 2 {
            return;
        }
        let (name, qualifier) =
            parts[..count].split_last().expect("at least two pieces");
        if name.len() >= PATH_CAP {
            return;
        }
        let root = qualifier[0];
        let doc_test = test_path(doc);
        let std_root = root == b"std";
        let jvm_root = in_list(root, JVM_ROOTS);
        let [mut def_exact, mut mod_exact, mut def_folded, mut mod_folded] =
            std::array::from_fn::<_, 4, _>(|_| Tally::default());
        let mut test_hit = false;
        let mut key = [0; PATH_CAP];
        key[..name.len()].copy_from_slice(name);
        let key = CStr::from_bytes_until_nul(&key)
            .expect("name lookup key is terminated");
        for node in graph.by_name(key) {
            let Some(file) = node.path() else { continue };
            let label = node.label();
            if !CODE_LABELS.contains(&label) || !code_file(file) {
                continue;
            }
            let Some(chain) = node_chain(self.project, node) else {
                continue;
            };
            if colon && !file.ends_with(b".py") && !file.ends_with(b".pyi") {
                continue;
            }
            if label == c"Field" {
                let owner =
                    split_last(chain, b'.').map_or(chain, |(_, owner)| owner);
                if instance || qualifier.last().copied() != Some(owner) {
                    continue;
                }
            }
            let (exact, left) =
                if let Some(left) = chain_match(chain, qualifier, true, false) {
                    (true, left)
                } else if let Some(left) =
                    chain_match(chain, qualifier, false, false)
                {
                    (false, left)
                } else {
                    continue;
                };
            // A refused candidate still counts toward ambiguity in its tier.
            let refused = (std_root && ext_in(file, C_FAMILY_EXTS))
                || (!exact
                    && ext_in(file, CASED_TYPE_EXTS)
                    && chain_match(chain, qualifier, false, true).is_none())
                || (jvm_root && ext_in(file, JVM_EXTS) && !rooted(left))
                || self.other_copy(doc, file);
            if !doc_test && test_path(file) {
                test_hit = true;
                continue;
            }
            let tally = if exact {
                &mut def_exact
            } else {
                &mut def_folded
            };
            tally.record((!refused).then_some(Candidate {
                node,
                module_file: None,
            }));
        }
        if let Some(packages) = self.packages.get(*name) {
            for package in packages {
                let chain = &package.chain;
                let (exact, left) = if let Some(left) =
                    chain_match(chain, qualifier, true, false)
                {
                    (true, left)
                } else if let Some(left) =
                    chain_match(chain, qualifier, false, false)
                {
                    (false, left)
                } else {
                    continue;
                };
                let file = package
                    .file
                    .or_else(|| package.node.path())
                    .unwrap_or_default();
                let refused = (std_root && ext_in(file, C_FAMILY_EXTS))
                    || (jvm_root && ext_in(file, JVM_EXTS) && !rooted(left))
                    || self.other_copy(doc, file)
                    || (package.file.is_none()
                        && package.node.label() == c"Folder"
                        && self.jvm_folder(file));
                if !doc_test && test_path(file) {
                    test_hit = true;
                    continue;
                }
                let tally = if exact {
                    &mut mod_exact
                } else {
                    &mut mod_folded
                };
                tally.record((!refused).then_some(Candidate {
                    node: package.node,
                    module_file: package.file,
                }));
            }
        }
        // As-written definitions, as-written packages, then the folded equivalents.
        if let Some(tally) = [def_exact, mod_exact, def_folded, mod_folded]
            .into_iter()
            .find(|t| t.hits > 0)
        {
            if tally.hits > 1 {
                out.unresolved(Reason::Ambiguous);
                return;
            }
            if let Some(candidate) = tally.value {
                let node = candidate
                    .module_file
                    .and_then(|file| self.module_item(file, name))
                    .unwrap_or(candidate.node);
                out.edge(node, 0, 0);
                return;
            }
        }
        if test_hit {
            out.unresolved(Reason::TestOnly);
        } else if self.root_known(graph, root) {
            out.unresolved(Reason::Missing);
        } else {
            out.local();
        }
    }
}

fn resolve_unique_callable(graph: Graph<'_>, name: &CStr, out: &mut Outcome) {
    let mut hits = graph.by_name(name).filter(|node| {
        [c"Function", c"Method"].contains(&node.label())
            && !node.path().is_some_and(test_path)
    });
    match (hits.next(), hits.next()) {
        (Some(node), None) => {
            out.edge(node, 0, 0);
            out.exact = false;
        }
        (Some(_), Some(_)) => out.unresolved(Reason::Ambiguous),
        _ => out.unresolved(Reason::Missing),
    }
}

#[derive(Default)]
struct Reference<'a> {
    path: &'a [u8],
    first: u32,
    last: u32,
    member: Option<&'a [u8]>,
    name_only: bool,
    dir: bool,
    link: bool,
}

fn join<'a>(
    base: &[u8],
    path: &[u8],
    out: &'a mut [u8; PATH_CAP],
) -> Option<&'a [u8]> {
    let mut len = 0;
    for part in [base, path]
        .into_iter()
        .flat_map(|s| s.split(|&b| b == b'/'))
    {
        match part {
            b"" | b"." => {}
            b".." => {
                if len == 0 {
                    return None;
                }
                len = split_last(&out[..len], b'/')
                    .map_or(0, |(parent, _)| parent.len());
            }
            _ => {
                // Keep the native capacity check, which reserves a slash and terminator.
                if len + part.len() + 2 > PATH_CAP {
                    return None;
                }
                if len != 0 {
                    out[len] = b'/';
                    len += 1;
                }
                let end = len + part.len();
                out[len..end].copy_from_slice(part);
                len = end;
            }
        }
    }
    Some(&out[..len])
}

fn relative_prefix(path: &[u8]) -> usize {
    let mut consumed = 0;
    while consumed < PATH_CAP - 3 {
        let tail = &path[consumed..];
        if tail.starts_with(b"./") {
            consumed += 2;
        } else if tail.starts_with(b"../") {
            consumed += 3;
        } else {
            break;
        }
    }
    consumed
}

impl<'a> Index<'a> {
    fn resolve_path(
        &self,
        graph: Graph<'a>,
        doc: &[u8],
        reference: &Reference<'_>,
        out: &mut Outcome,
    ) {
        let path = reference.path;
        let rooted = path.starts_with(b"/");
        let relative = path.starts_with(b"./") || path.starts_with(b"../");
        let doc_dir = split_last(doc, b'/').map_or(&[][..], |(dir, _)| dir);
        if doc_dir.len() >= PATH_CAP {
            out.unresolved(Reason::Unparseable);
            return;
        }
        let mut attempted = false;
        let mut doc_buf = [0; PATH_CAP];
        let mut root_buf = [0; PATH_CAP];
        let mut tries = [None, None];
        if !rooted {
            attempted = true;
            let prefix = relative_prefix(path);
            let base_len = join(doc_dir, &path[..prefix], &mut doc_buf)
                .map_or(0, <[u8]>::len);
            tries[0] = join(doc_dir, path, &mut doc_buf)
                .map(|target| (target, base_len));
        }
        if !relative && !reference.name_only {
            attempted = true;
            if let Some(target) = join(b"", path, &mut root_buf)
                && tries[0].as_ref().is_none_or(|(first, _)| *first != target)
            {
                tries[1] = Some((target, 0));
            }
        }
        for (target, _) in tries
            .iter()
            .flatten()
            .filter(|(target, _)| !target.is_empty())
        {
            if let Some(file) = graph.file(self.project, target) {
                if *target == doc {
                    out.local();
                    return;
                }
                let segment = self.segment(
                    target,
                    reference.first,
                    reference.last,
                    reference.member,
                );
                match segment {
                    Err(reason)
                        if code_file(target)
                            && (matches!(reason, Reason::Ambiguous)
                                || reference.member.is_some_and(|member| {
                                    !self.file_writes(target, member)
                                })) =>
                    {
                        out.unresolved(reason);
                    }
                    segment => out.edge(
                        segment.ok().flatten().unwrap_or(file),
                        reference.first,
                        reference.last,
                    ),
                }
                return;
            }
            if let Some(folder) = self.folder(target) {
                out.edge(folder, 0, 0);
                return;
            }
        }
        if (attempted && tries.iter().all(Option::is_none))
            || (!reference.dir && file_kind(path) == 0)
        {
            out.local();
            return;
        }
        if reference.name_only
            && !reference.link
            && self.basenames.contains(basename(path))
        {
            out.unresolved(Reason::Ambiguous);
            return;
        }
        let wrote_dir = path.contains(&b'/');
        for (target, base_len) in tries.into_iter().flatten() {
            let parent =
                split_last(target, b'/').map_or(&[][..], |(parent, _)| parent);
            if !parent.is_empty() {
                if (wrote_dir || reference.link) && self.folder(parent).is_some()
                {
                    out.unresolved(Reason::Missing);
                    return;
                }
                if wrote_dir && self.written_ancestor(target, base_len) {
                    out.unresolved(Reason::Missing);
                    return;
                }
            } else if reference.link && !rooted {
                out.unresolved(Reason::Missing);
                return;
            }
        }
        out.local();
    }

    fn written_ancestor(&self, mut path: &[u8], base_len: usize) -> bool {
        while let Some((parent, _)) = split_last(path, b'/') {
            if parent.len() <= base_len {
                break;
            }
            if self.folder(parent).is_some() {
                return true;
            }
            path = parent;
        }
        false
    }

    fn resolve_adr(
        &self,
        graph: Graph<'a>,
        doc: &[u8],
        raw: &[u8],
        out: &mut Outcome,
    ) {
        out.unresolved(Reason::Missing);
        if let Some(id) = adr_id(raw) {
            let name = CString::new(format!("ADR-{id}"))
                .expect("ADR ID contains only ASCII digits");
            let mut hits =
                graph.by_name(&name).filter(|node| node.label() == c"ADR");
            match (hits.next(), hits.next()) {
                (Some(node), None) => out.edge(node, 0, 0),
                (Some(_), Some(_)) => out.unresolved(Reason::Ambiguous),
                _ => {}
            }
            return;
        }
        let mut buf = [0; PATH_CAP];
        if let Some(reference) = link_path(raw, &mut buf) {
            self.resolve_path(graph, doc, &reference, out);
            if out.kind == 0 {
                // SAFETY: An edge outcome holds a live graph node.
                let target = NodeRef(unsafe { &*out.target });
                if let Some(adr) =
                    target.path().and_then(|path| self.adrs.get(path))
                {
                    out.edge(*adr, 0, 0);
                } else {
                    out.unresolved(Reason::Missing);
                }
            }
        }
    }
}

fn adr_id(raw: &[u8]) -> Option<u32> {
    let digits = raw.get(4..)?;
    if !raw[..3].eq_ignore_ascii_case(b"adr")
        || !matches!(raw[3], b'-' | b'_' | b' ')
        || !(1..=5).contains(&digits.len())
        || !digits.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    Some(
        digits
            .iter()
            .fold(0, |id, digit| id * 10 + u32::from(digit - b'0')),
    )
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn link_path<'a>(
    mut raw: &[u8],
    buf: &'a mut [u8; PATH_CAP],
) -> Option<Reference<'a>> {
    while matches!(raw.first(), Some(b'<' | b'>')) {
        raw = &raw[1..];
    }
    while matches!(raw.last(), Some(b'<' | b'>')) {
        raw = &raw[..raw.len() - 1];
    }
    let mut len = 0;
    while let [first, ..] = raw {
        if len == PATH_CAP - 1 {
            return None;
        }
        if let [b'%', high, low, tail @ ..] = raw
            && let (Some(high), Some(low)) = (hex(*high), hex(*low))
            && (high != 0 || low != 0)
        {
            buf[len] = high * 16 + low;
            raw = tail;
        } else {
            buf[len] = *first;
            raw = &raw[1..];
        }
        len += 1;
    }
    buf[len] = 0;
    let mut reference = Reference {
        link: true,
        ..Reference::default()
    };
    if let Some(hash) = buf[..len].iter().position(|&b| b == b'#') {
        // SAFETY: The destination buffer has a terminator at len.
        unsafe {
            cbm_doclink_md_line_fragment(
                buf[hash + 1..].as_ptr().cast(),
                &mut reference.first,
                &mut reference.last,
            );
        }
        len = hash;
    }
    if let Some(query) = buf[..len].iter().position(|&b| b == b'?') {
        len = query;
    }
    if len == 0 {
        return None;
    }
    reference.path = &buf[..len];
    reference.dir = reference.path.ends_with(b"/");
    reference.name_only = !reference.path.contains(&b'/');
    Some(reference)
}

fn classify<'a>(
    raw: &CStr,
    buf: &'a mut [u8; PATH_CAP],
) -> Option<(Span, Reference<'a>)> {
    let mut span = std::mem::MaybeUninit::<Span>::uninit();
    // SAFETY: The classifier writes Span. The path and member point into buf.
    if !unsafe {
        cbm_doclink_md_classify_span(
            raw.as_ptr(),
            raw.to_bytes().len(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            span.as_mut_ptr(),
        )
    } {
        return None;
    }
    let span = unsafe { span.assume_init() };
    let path = unsafe { cstr(span.path) }?.to_bytes();
    let member = unsafe { cstr(span.member) }.map(CStr::to_bytes);
    let reference = Reference {
        path,
        member,
        first: span.first,
        last: span.last,
        name_only: span.shape == 2,
        dir: span.shape == 3,
        link: false,
    };
    Some((span, reference))
}

impl<'a> Index<'a> {
    fn resolve(
        &self,
        graph: Graph<'a>,
        doc: &[u8],
        syntax: c_int,
        raw: &CStr,
        out: &mut Outcome,
    ) {
        let mut buf = [0; PATH_CAP];
        let reference = match syntax {
            1 => {
                let Some(reference) = link_path(raw.to_bytes(), &mut buf) else {
                    out.local();
                    return;
                };
                reference
            }
            2 if raw.to_bytes().len() < PATH_CAP => Reference {
                path: raw.to_bytes(),
                ..Reference::default()
            },
            3 => {
                if let Some((span, reference)) = classify(raw, &mut buf)
                    && span.shape == 4
                {
                    self.resolve_name(
                        graph,
                        doc,
                        reference.path,
                        span.instance,
                        span.colon,
                        out,
                    );
                    return;
                }
                out.unresolved(Reason::Unparseable);
                return;
            }
            4 => {
                let Some((span, reference)) =
                    classify(raw, &mut buf).filter(|(s, _)| s.shape != 4)
                else {
                    out.unresolved(Reason::Unparseable);
                    return;
                };
                if span.shape == 3
                    && reference.path.starts_with(b"/")
                    && !reference.path[1..].contains(&b'/')
                {
                    // A single rooted segment in code is a URL route.
                    out.local();
                    return;
                }
                reference
            }
            5 => {
                self.resolve_adr(graph, doc, raw.to_bytes(), out);
                return;
            }
            6 => {
                resolve_unique_callable(graph, raw, out);
                return;
            }
            _ => {
                out.unresolved(Reason::Unparseable);
                return;
            }
        };
        if reference.path.is_empty() {
            out.unresolved(Reason::Unparseable);
        } else {
            self.resolve_path(graph, doc, &reference, out);
        }
    }
}

fn skippable(line: &[u8]) -> bool {
    let line = trim_indent(line, |b| matches!(b, b' ' | b'\t' | b'\r'));
    match line {
        b"" | [b'*' | b';' | b'%', ..] => true,
        [b'/', b'/' | b'*', ..]
        | [b'\'', b' ', ..]
        | [b'-', b'-', b' ' | b'\t', ..] => true,
        [b'#', ..] => !matches!(line.get(1), Some(b'[' | b'!')),
        _ => line.starts_with(b"<!--"),
    }
}

fn annotation(line: &[u8]) -> bool {
    let line = trim_indent(line, |b| matches!(b, b' ' | b'\t'));
    line.starts_with(b"@") || line.starts_with(b"#[")
}

fn trim_indent(line: &[u8], whitespace: impl Fn(u8) -> bool) -> &[u8] {
    let first = line
        .iter()
        .position(|&b| !whitespace(b))
        .unwrap_or(line.len());
    &line[first..]
}

fn container(label: &CStr) -> bool {
    classlike(label) || [c"Function", c"Method", c"Record"].contains(&label)
}

fn label_priority(label: &CStr) -> u8 {
    if label == c"Type" {
        1
    } else if classlike(label) {
        0
    } else if [c"Function", c"Method"].contains(&label) {
        2
    } else if label == c"Field" {
        3
    } else {
        4
    }
}

fn exact_cover<'a>(
    node: NodeRef<'_>,
    line_text: impl Fn(u32) -> &'a [u8],
    first: u32,
    last: u32,
) -> bool {
    let covered = |line| node.covers(line, line);
    for line in first..=last {
        let text = line_text(line);
        if covered(line) || skippable(text) {
            continue;
        }
        if !annotation(text) {
            return false;
        }
        let next = (line + 1..=last)
            .find(|&n| {
                let text = line_text(n);
                !skippable(text) && !annotation(text)
            })
            .unwrap_or(last + 1);
        if !covered(next) {
            return false;
        }
    }
    true
}

impl<'a> Index<'a> {
    fn region(
        &self,
        path: &[u8],
        text: &[u8],
        first: u32,
        last: u32,
    ) -> Option<NodeRef<'a>> {
        if first == 0 || last < first {
            return None;
        }
        let mut starts = vec![0];
        starts.extend(
            text.iter()
                .enumerate()
                .filter_map(|(i, &b)| (b == b'\n').then_some(i + 1)),
        );
        let last = last.min(starts.len() as u32);
        starts.push(text.len() + 1);
        let line_text = |line: u32| {
            &text[starts[line as usize - 1]..starts[line as usize] - 1]
        };
        if first > last {
            return None;
        }
        let mut a = first;
        let mut b = last;
        while a <= b && skippable(line_text(a)) {
            a += 1;
        }
        while b >= a && skippable(line_text(b)) {
            b -= 1;
        }
        if a > b {
            (a, b) = (first, last);
        }
        let enclosing = self
            .defs_at(path)
            .filter(|n| container(n.label()) && n.covers(a, b))
            .min_by_key(|n| {
                (n.span(), Reverse(n.0.start_line), label_priority(n.label()))
            });
        let mut inside: Vec<_> = self
            .defs_at(path)
            .filter(|n| {
                n.0.start_line > 0
                    && n.0.start_line as u32 >= a
                    && n.0.end_line as u32 <= b
                    && enclosing.is_none_or(|enc| {
                        !ptr::eq(n.0, enc.0)
                            && n.0.start_line >= enc.0.start_line
                            && n.0.end_line <= enc.0.end_line
                    })
            })
            .collect();
        inside.sort_unstable_by_key(|n| {
            (
                n.0.start_line,
                Reverse(n.0.end_line),
                label_priority(n.label()),
                n.0.id,
            )
        });
        let mut nmax = 0;
        for i in 0..inside.len() {
            let node = inside[i];
            let nested = inside[..nmax].iter().any(|parent| {
                parent.0.start_line <= node.0.start_line
                    && node.0.end_line <= parent.0.end_line
            });
            if !nested {
                inside[nmax] = node;
                nmax += 1;
            }
        }
        let maximal = &inside[..nmax];
        match (enclosing, maximal) {
            (Some(enc), [only])
                if classlike(enc.label())
                    && exact_cover(*only, line_text, a, b) =>
            {
                Some(*only)
            }
            (Some(enc), _) => Some(enc),
            (None, [only]) => Some(*only),
            _ => None,
        }
    }
}

// The native resolver table supplies valid pointers. Build's file array is
// temporary, but its strings and the graph stay live until destroy.
// No operation mutates the index after publishing it to resolve workers.

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_md_links_build(
    project: *const c_char,
    repo: *const c_char,
    graph: *const c_void,
    files: *const BuildFile,
    file_count: c_int,
    run_file_count: c_int,
) -> *mut c_void {
    let Some(project) = (unsafe { cstr(project) }) else {
        return ptr::null_mut();
    };
    let repo = unsafe { cstr(repo) };
    let mut run_paths = vec![None; run_file_count.max(0) as usize];
    if file_count > 0 && !files.is_null() {
        for file in unsafe { slice::from_raw_parts(files, file_count as usize) }
        {
            if let Some(slot) = run_paths.get_mut(file.run_file as usize) {
                *slot = unsafe { cstr(file.path) }.map(CStr::to_bytes);
            }
        }
    }
    Box::into_raw(Box::new(Index::build(
        project,
        repo,
        Graph(graph, PhantomData),
        run_paths,
    )))
    .cast()
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_md_links_destroy(index: *mut c_void) {
    if !index.is_null() {
        drop(unsafe { Box::from_raw(index.cast::<Index<'_>>()) });
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn mori_md_links_resolve(
    index: *const c_void,
    run_file: c_int,
    raw: *const c_char,
    syntax: c_int,
    graph: *const c_void,
    out: *mut Outcome,
) {
    let out = unsafe { &mut *out };
    if let (Some(index), Some(raw)) =
        (unsafe { index.cast::<Index<'_>>().as_ref() }, unsafe {
            cstr(raw)
        })
        && let Some(Some(doc)) = index.run_paths.get(run_file as usize)
    {
        index.resolve(Graph(graph, PhantomData), doc, syntax, raw, out);
    } else {
        out.unresolved(Reason::Unparseable);
    }
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_doclink_md_segment(
    index: *const c_void,
    path: *const c_char,
    first: u32,
    last: u32,
    member: *const c_char,
) -> *const Node {
    let (Some(index), Some(path)) =
        (unsafe { index.cast::<Index<'_>>().as_ref() }, unsafe {
            cstr(path)
        })
    else {
        return ptr::null();
    };
    let member = unsafe { cstr(member) }.map(CStr::to_bytes);
    index
        .segment(path.to_bytes(), first, last, member)
        .ok()
        .flatten()
        .map_or(ptr::null(), |n| n.0)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_doclink_md_region(
    index: *const c_void,
    path: *const c_char,
    text: *const c_char,
    len: usize,
    first: u32,
    last: u32,
) -> *const Node {
    let (Some(index), Some(path)) =
        (unsafe { index.cast::<Index<'_>>().as_ref() }, unsafe {
            cstr(path)
        })
    else {
        return ptr::null();
    };
    if text.is_null() {
        return ptr::null();
    }
    let text = unsafe { slice::from_raw_parts(text.cast::<u8>(), len) };
    index
        .region(path.to_bytes(), text, first, last)
        .map_or(ptr::null(), |n| n.0)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_doclink_md_folder(
    index: *const c_void,
    path: *const c_char,
) -> *const Node {
    let (Some(index), Some(path)) =
        (unsafe { index.cast::<Index<'_>>().as_ref() }, unsafe {
            cstr(path)
        })
    else {
        return ptr::null();
    };
    index.folder(path.to_bytes()).map_or(ptr::null(), |n| n.0)
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn cbm_doclink_md_test_path(
    path: *const c_char,
) -> bool {
    unsafe { cstr(path) }.is_some_and(|path| test_path(path.to_bytes()))
}
