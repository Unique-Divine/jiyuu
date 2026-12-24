//! Rank and publish documentation candidates without adding graph edges.

use super::{
    diagnostics::{Output, doc_signal, location},
    log_count,
    native::{
        Buffer, Corpus, DocRow, Function, Graph, NodeRef, Terms, TermsBuffer,
        c_pointer, cbm_log, cbm_pipeline_doc_candidates_enabled,
        cbm_pipeline_set_doc_candidates, cbm_sem_diag_family,
        cbm_sem_doc_folder_p, cbm_sem_doc_format, cbm_sem_doc_section_p,
        cbm_sem_p_2dp, cbm_semantic_dense_dot, cbm_semantic_doc_rows_alloc,
        cbm_semantic_doc_strdup, cbm_semantic_section_dot,
        cbm_store_doc_candidates_free, json_string, run_chunks, tokenize,
    },
    profile_end, profile_start,
};
use crate::ffi_output;
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    ffi::{CStr, CString, c_char, c_int, c_void},
};

const SIGNAL_TOP_K: usize = 10;
const TOP_K: usize = 5;
const LOCAL_K: usize = 2;
const FILE_K: usize = 3;
const FLOOR: f32 = 0.20;
const NAME_TOKENS: usize = 16;
const SECTION_TOKENS: usize = 1024;
const FILE_TERMS: usize = 64;

const SKIP_HEADINGS: &[&[u8]] = &[
    b"changelog",
    b"change log",
    b"release note*",
    b"what's new",
    b"license",
    b"licence",
    b"contribut*",
    b"acknowledg*",
    b"credits",
    b"sponsor*",
    b"author*",
    b"code of conduct",
    b"security policy",
    b"links",
    b"references",
    b"resources",
    b"further reading",
    b"table of contents",
    b"contents",
    b"toc",
    b"installation",
    b"install",
    b"getting started",
    b"support",
    b"community",
    b"faq",
    b"roadmap",
    b"todo",
];
const TEST_DIRS: &[&[u8]] = &[
    b"test",
    b"tests",
    b"__tests__",
    b"testing",
    b"spec",
    b"specs",
    b"testdata",
    b"fixture",
    b"fixtures",
];
const TEST_FILES: &[&[u8]] =
    &[b"_test.", b".test.", b".spec.", b"Test.", b"Tests."];
const DEFINITION_LABELS: &[&CStr] = &[
    c"Class",
    c"Struct",
    c"Interface",
    c"Enum",
    c"Type",
    c"Trait",
    c"Field",
    c"Variable",
    c"Constant",
    c"Macro",
];

fn path_bytes(path: Option<&CStr>) -> &[u8] {
    path.map_or(b"", CStr::to_bytes)
}

fn test_path(path: &[u8]) -> bool {
    let mut components = path.rsplit(|&b| b == b'/');
    let base = components.next().unwrap_or_default();
    base.starts_with(b"test_")
        || TEST_FILES
            .iter()
            .any(|needle| base.windows(needle.len()).any(|part| part == *needle))
        || components.any(|dir| TEST_DIRS.contains(&dir))
}

fn test_function(node: NodeRef<'_>) -> bool {
    let name = path_bytes(node.name());
    test_path(path_bytes(node.path()))
        || name.starts_with(b"test_")
        || (name.starts_with(b"Test")
            && name.get(4).is_some_and(|&b| {
                b == b'_' || unsafe { libc::isupper(c_int::from(b)) } != 0
            }))
}

fn heading_word(byte: u8) -> bool {
    byte == b'\'' || unsafe { libc::isalnum(c_int::from(byte)) } != 0
}

fn digit(byte: &u8) -> bool {
    unsafe { libc::isdigit(c_int::from(*byte)) != 0 }
}

fn gated_body<'a>(
    node: NodeRef<'_>,
    body: &'a mut [c_char],
) -> Option<&'a CStr> {
    let mut heading = [0; 255];
    let name = path_bytes(node.name());
    let len = name.len().min(heading.len());
    for (out, &byte) in heading.iter_mut().zip(name) {
        *out = unsafe { libc::tolower(c_int::from(byte)) } as u8;
    }
    let heading = &heading[..len];
    for i in 0..heading.len() {
        if i > 0 && heading_word(heading[i - 1]) {
            continue;
        }
        let tail = &heading[i..];
        let release = tail.strip_prefix(b"v").unwrap_or(tail);
        let digits = release.iter().take_while(|b| digit(b)).count();
        if digits > 0
            && release.get(digits) == Some(&b'.')
            && release.get(digits + 1).is_some_and(digit)
        {
            return None;
        }
        for &word in SKIP_HEADINGS {
            let stem = word.strip_suffix(b"*").unwrap_or(word);
            if tail.starts_with(stem)
                && (stem != word
                    || !tail.get(stem.len()).copied().is_some_and(heading_word))
            {
                return None;
            }
        }
    }
    let text = json_string(node.props(), c"docstring", body)?;
    let (mut words, mut letters, mut links) = (0, 0, 0);
    let bytes = text.to_bytes_with_nul();
    for (i, &byte) in bytes.iter().enumerate() {
        if unsafe { libc::isalpha(c_int::from(byte)) } != 0 {
            letters += 1;
            continue;
        }
        words += usize::from(letters >= 3);
        letters = 0;
        if [b"http://".as_slice(), b"https://", b"]("]
            .iter()
            .any(|prefix| bytes[i..].starts_with(prefix))
        {
            links += 1;
        }
    }
    (words >= 20 && links * 100 < 20 * words).then_some(text)
}

fn norm(weights: &[f32]) -> f32 {
    ffi_output::rows(weights);
    // SAFETY: both pointers have weights.len() readable floats.
    unsafe {
        cbm_semantic_dense_dot(weights.as_ptr(), weights.as_ptr(), weights.len())
    }
    .sqrt()
}

struct Postings {
    offsets: Buffer<u32>,
    items: Buffer<u32>,
    /// The weight of the term in each item.
    weights: Buffer<f32>,
    /// A term that more items hold than this does not find candidates.
    key_df: usize,
    /// The norm of each item over such common terms alone.
    common: Vec<f32>,
}

impl Postings {
    fn new<'a>(
        count: usize,
        terms: impl Iterator<Item = Terms<'a>> + Clone,
    ) -> Option<Self> {
        let mut offsets = Buffer::filled(count.checked_add(1)?, 0_u32)?;
        for terms in terms.clone() {
            for &term in terms.indices {
                let offset = &mut offsets[term as usize + 1];
                *offset = offset.checked_add(1)?;
            }
        }
        for i in 0..count {
            offsets[i + 1] = offsets[i + 1].checked_add(offsets[i])?;
        }
        let mut items = Buffer::filled(offsets[count] as usize, 0)?;
        let mut weights = Buffer::filled(offsets[count] as usize, 0.0)?;
        let key_df = key_df(terms.clone().count());
        let mut common = Vec::new();
        let mut cursor = Buffer::from_fn(count, |i| offsets[i])?;
        for (file, terms) in terms.enumerate() {
            let file = u32::try_from(file).ok()?;
            let mut square = 0.0;
            for (term, weight) in terms.iter() {
                let term = term as usize;
                let cursor = &mut cursor[term];
                items[*cursor as usize] = file;
                weights[*cursor as usize] = weight;
                *cursor += 1;
                if (offsets[term + 1] - offsets[term]) as usize > key_df {
                    square += weight * weight;
                }
            }
            common.push(square.sqrt());
        }
        Some(Self {
            offsets,
            items,
            weights,
            key_df,
            common,
        })
    }

    /// The items that hold a term, and its weight in each. `None` for a
    /// common term.
    fn for_key(&self, term: c_int) -> Option<(&[u32], &[f32])> {
        let t = term as usize;
        let range = self.offsets[t] as usize..self.offsets[t + 1] as usize;
        (range.len() <= self.key_df)
            .then(|| (&self.items[range.clone()], &self.weights[range]))
    }
}

struct File<'a> {
    node: NodeRef<'a>,
    indices: Vec<c_int>,
    weights: Vec<f32>,
    norm: f32,
}

impl File<'_> {
    fn terms(&self) -> Terms<'_> {
        Terms {
            indices: &self.indices,
            weights: &self.weights,
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct WeightedTerm {
    index: c_int,
    weight: f32,
}

fn reduce_file_terms(terms: &mut Vec<WeightedTerm>) {
    if terms.is_empty() {
        return;
    }
    unsafe extern "C" fn cmp(a: *const c_void, b: *const c_void) -> c_int {
        // SAFETY: qsort passes two initialized elements of this array.
        let (a, b) =
            unsafe { (&*a.cast::<WeightedTerm>(), &*b.cast::<WeightedTerm>()) };
        a.index.cmp(&b.index) as c_int
    }
    // Preserve the native sort's order among equal indices before adding their floats.
    unsafe {
        libc::qsort(
            terms.as_mut_ptr().cast(),
            terms.len(),
            size_of::<WeightedTerm>(),
            Some(cmp),
        )
    };
    let mut len = 0;
    for read in 0..terms.len() {
        let term = terms[read];
        if len > 0 && terms[len - 1].index == term.index {
            terms[len - 1].weight += term.weight;
        } else {
            terms[len] = term;
            len += 1;
        }
    }
    terms.truncate(len);
    if len > FILE_TERMS {
        terms.sort_unstable_by(|a, b| {
            score_order(a.weight, b.weight).then(a.index.cmp(&b.index))
        });
        terms.truncate(FILE_TERMS);
        terms.sort_unstable_by_key(|term| term.index);
    }
}

fn build_files<'a>(
    graph: &'a Graph,
    functions: &[Function<'a>],
    nodes: &[NodeRef<'a>],
    is_test: &[bool],
    corpus: &Corpus,
) -> Option<Vec<File<'a>>> {
    let mut files = Vec::new();
    let mut by_path = HashMap::new();
    // The index breaks a tie of two scores, so it must not follow the node ids.
    let mut file_nodes: Vec<_> = graph.nodes(c"File").collect();
    file_nodes
        .sort_unstable_by(|a, b| path_bytes(a.path()).cmp(path_bytes(b.path())));
    for node in file_nodes {
        let path = path_bytes(node.path());
        if path.is_empty() || test_path(path) || by_path.contains_key(path) {
            continue;
        }
        by_path.insert(path, files.len());
        files.push(node);
    }
    let mut by_func = vec![Vec::new(); files.len()];
    let mut by_def = vec![Vec::new(); files.len()];
    for (f, node) in nodes.iter().enumerate() {
        if !is_test[f]
            && let Some(&file) = by_path.get(path_bytes(node.path()))
        {
            by_func[file].push(f);
        }
    }
    for &label in DEFINITION_LABELS {
        for node in graph.nodes(label) {
            if let Some(name) = node.name()
                && let Some(&file) = by_path.get(path_bytes(node.path()))
            {
                by_def[file].push(name);
            }
        }
    }
    let mut scratch = Vec::new();
    let mut name_terms = TermsBuffer::new(NAME_TOKENS)?;
    Some(
        files
            .into_iter()
            .enumerate()
            .map(|(file, node)| {
                scratch.clear();
                for &f in &by_func[file] {
                    scratch.extend(
                        functions[f].terms().iter().map(|(index, weight)| {
                            WeightedTerm { index, weight }
                        }),
                    );
                }
                for &name in &by_def[file] {
                    let mut owned = Vec::new();
                    tokenize(Some(name), NAME_TOKENS, |token| owned.push(token));
                    let tokens: Vec<_> =
                        owned.iter().map(|token| token.ptr()).collect();
                    scratch.extend(
                        corpus.terms(&tokens, &mut name_terms).iter().map(
                            |(index, weight)| WeightedTerm { index, weight },
                        ),
                    );
                }
                reduce_file_terms(&mut scratch);
                let (indices, weights): (Vec<_>, Vec<_>) =
                    scratch.iter().map(|term| (term.index, term.weight)).unzip();
                ffi_output::rows(&indices);
                let norm = norm(&weights);
                File {
                    node,
                    indices,
                    weights,
                    norm,
                }
            })
            .collect(),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub(super) enum Position {
    Global = 0,
    Local = 1,
    Outside = 2,
}

impl Position {
    pub fn name(self) -> &'static CStr {
        match self {
            Self::Global => c"global",
            Self::Local => c"local",
            Self::Outside => c"outside",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub(super) enum Kind {
    Function = 0,
    Local = 1,
    File = 2,
    Folder = 3,
}

impl Kind {
    pub fn name(self) -> &'static CStr {
        match self {
            Self::Function => c"function",
            Self::Local => c"local",
            Self::File => c"file",
            Self::Folder => c"folder",
        }
    }
}

fn position(home: &[u8], target: Option<&CStr>) -> Position {
    if home.is_empty() {
        Position::Global
    } else if path_bytes(target)
        .strip_prefix(home)
        .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
    {
        Position::Local
    } else {
        Position::Outside
    }
}

fn parent(path: &[u8]) -> &[u8] {
    path.iter()
        .rposition(|&b| b == b'/')
        .map_or(b"", |slash| &path[..slash])
}

fn home<'a>(path: &'a [u8], code_dirs: &HashSet<&[u8]>) -> &'a [u8] {
    let mut dir = parent(path);
    let mut offset = 0usize;
    let mut cut = None;
    for part in dir.split(|&b| b == b'/') {
        if [b"doc".as_slice(), b"docs", b"documentation"]
            .iter()
            .any(|name| part.eq_ignore_ascii_case(name))
        {
            cut = Some(offset.saturating_sub(1));
        }
        offset += part.len() + 1;
    }
    if let Some(cut) = cut {
        dir = &dir[..cut];
    }
    while !dir.is_empty() && !code_dirs.contains(dir) {
        dir = parent(dir);
    }
    dir
}

#[derive(Clone, Copy, Default)]
pub(super) struct Hit {
    pub index: usize,
    pub score: f32,
    pub rank: c_int,
    pub shared: c_int,
    pub name_shared: c_int,
    pub name_idf: f32,
}

#[derive(Default)]
struct Results {
    hits: Vec<Hit>,
    local: Vec<Hit>,
    files: Vec<Hit>,
}

struct Section<'a> {
    node: NodeRef<'a>,
    home: &'a [u8],
    folder: Option<NodeRef<'a>>,
    results: Results,
}

fn sections<'a>(
    graph: &'a Graph,
    nodes: Vec<NodeRef<'a>>,
    files: &[File<'a>],
) -> Vec<Section<'a>> {
    let mut code_dirs = HashSet::new();
    for file in files.iter().filter(|f| !f.indices.is_empty()) {
        let path = path_bytes(file.node.path());
        for (i, _) in path.iter().enumerate().filter(|(_, b)| **b == b'/') {
            code_dirs.insert(&path[..i]);
        }
    }
    let mut first = HashMap::<_, usize>::new();
    for (i, &node) in nodes.iter().enumerate() {
        if let Some(path) = node.path() {
            let current = first.entry(path).or_insert(i);
            if node.start() < nodes[*current].start() {
                *current = i;
            }
        }
    }
    let mut folders = HashMap::new();
    for node in graph.nodes(c"Folder") {
        let path = path_bytes(node.path());
        if !path.is_empty() {
            folders.insert(path, node);
        }
    }
    nodes
        .into_iter()
        .enumerate()
        .map(|(i, node)| {
            let home = home(path_bytes(node.path()), &code_dirs);
            let folder = node.path().and_then(|path| {
                if first.get(path) == Some(&i) {
                    folders.get(home).copied()
                } else {
                    None
                }
            });
            Section {
                node,
                home,
                folder,
                results: Results::default(),
            }
        })
        .collect()
}

struct Scores<'a, F> {
    postings: &'a Postings,
    terms: F,
}

#[derive(Clone, Copy)]
struct Candidate {
    index: usize,
    score: f32,
    shared: c_int,
}

fn score_order(a: f32, b: f32) -> Ordering {
    b.partial_cmp(&a).unwrap_or(Ordering::Equal)
}

/// More than the rounding error of a score, which is between 0 and 1.
const ROUNDING: f32 = 1e-3;

/// The `k`th best of these scores.
fn kth_best(scores: impl Iterator<Item = f32>, k: usize) -> f32 {
    let mut top = [f32::NEG_INFINITY; SIGNAL_TOP_K];
    for score in scores {
        if score <= top[k - 1] {
            continue;
        }
        let at = top[..k].partition_point(|&best| best >= score);
        top.copy_within(at..k - 1, at + 1);
        top[at] = score;
    }
    top[k - 1]
}

struct CandidateScratch {
    visited: Buffer<c_int>,
    /// The part of the dot product that the key terms make.
    partial: Buffer<f32>,
    found: Vec<usize>,
    candidates: Vec<Candidate>,
}

impl CandidateScratch {
    fn new(count: usize) -> Option<Self> {
        Some(Self {
            visited: Buffer::filled(count, -1)?,
            partial: Buffer::filled(count, 0.0)?,
            found: Vec::new(),
            candidates: Vec::new(),
        })
    }
}

struct SectionVector {
    weights: Buffer<f32>,
    marks: Buffer<c_int>,
    stamp: c_int,
    norm: f32,
}

impl SectionVector {
    fn dot(&self, terms: Terms<'_>) -> (f32, c_int) {
        let mut shared = 0;
        // SAFETY: each corpus term index is in the dense section arrays.
        let dot = unsafe {
            cbm_semantic_section_dot(
                self.weights.as_ptr(),
                self.marks.as_ptr(),
                self.stamp,
                terms.indices.as_ptr(),
                terms.weights.as_ptr(),
                terms.indices.len() as c_int,
                &mut shared,
            )
        };
        (dot, shared)
    }
}

struct SectionScratch {
    functions: CandidateScratch,
    files: CandidateScratch,
    vector: SectionVector,
    terms: TermsBuffer,
    body: [c_char; 8192],
}

impl SectionScratch {
    fn new(functions: usize, files: usize, terms: usize) -> Option<Self> {
        let weights = Buffer::filled(terms, 0.0)?;
        let marks = Buffer::filled(terms, -1)?;
        ffi_output::rows(&weights);
        ffi_output::rows(&marks);
        Some(Self {
            functions: CandidateScratch::new(functions)?,
            files: CandidateScratch::new(files)?,
            vector: SectionVector {
                weights,
                marks,
                stamp: -1,
                norm: 0.0,
            },
            terms: TermsBuffer::new(SECTION_TOKENS)?,
            body: [0; 8192],
        })
    }
}

impl<'a, F: Fn(usize) -> (Terms<'a>, f32)> Scores<'_, F> {
    fn rank(
        &self,
        section: &SectionVector,
        indices: &[c_int],
        scratch: &mut CandidateScratch,
        eligible: impl Fn(usize) -> bool,
        k: usize,
        floor: f32,
    ) {
        let CandidateScratch {
            visited,
            partial,
            found,
            candidates,
        } = scratch;
        candidates.clear();
        found.clear();
        if section.norm <= 0.0 {
            return;
        }
        let mut common = 0.0;
        for &term in indices {
            let weight = section.weights[term as usize];
            let Some((items, weights)) = self.postings.for_key(term) else {
                common += weight * weight;
                continue;
            };
            for (&index, &item_weight) in items.iter().zip(weights) {
                let index = index as usize;
                if visited[index] != section.stamp {
                    if !eligible(index) {
                        continue;
                    }
                    visited[index] = section.stamp;
                    partial[index] = 0.0;
                    found.push(index);
                }
                partial[index] += weight * item_weight;
            }
        }
        // Weights are positive, so the key terms alone give the least score.
        // The common terms add at most the product of both norms over them.
        // Only an item that can still pass the cut gets its full score.
        let least = |index: usize| {
            let denom = section.norm * (self.terms)(index).1;
            if denom > 0.0 {
                partial[index] / denom
            } else {
                0.0
            }
        };
        let cut = if found.len() > k {
            kth_best(found.iter().map(|&index| least(index)), k).min(floor)
                - ROUNDING
        } else {
            f32::NEG_INFINITY
        };
        let common = common.sqrt();
        for &index in found.iter() {
            let (terms, norm) = (self.terms)(index);
            let denom = section.norm * norm;
            if denom > 0.0
                && (partial[index] + common * self.postings.common[index])
                    / denom
                    < cut
            {
                continue;
            }
            let (dot, shared) = section.dot(terms);
            let score = if denom > 0.0 { dot / denom } else { 0.0 };
            candidates.push(Candidate {
                index,
                score,
                shared,
            });
        }
        if candidates.len() > k {
            // As in the C pass, sort only the best k and candidates above the floor.
            let cut = kth_best(candidates.iter().map(|c| c.score), k).min(floor);
            candidates.retain(|candidate| candidate.score >= cut);
        }
        candidates.sort_unstable_by(|a, b| {
            score_order(a.score, b.score).then(a.index.cmp(&b.index))
        });
    }
}

impl Candidate {
    fn hit(self, rank: usize) -> Hit {
        Hit {
            index: self.index,
            score: self.score,
            rank: rank as c_int + 1,
            shared: self.shared,
            ..Hit::default()
        }
    }
}

/// The files that a repair read again or removed (`cbm_semantic_docs_t`).
#[repr(C)]
pub(super) struct Changed {
    paths: *const *const c_char,
    stored: *const bool,
    changed: c_int,
    count: c_int,
}

/// The sections to score.
pub(super) enum Scope<'a> {
    All,
    Files(HashSet<&'a [u8]>),
}

impl Scope<'_> {
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Self::Files(paths) if paths.is_empty())
    }
}

impl Changed {
    /// The changed files that hold sections, or all if the number of code
    /// files moves the document frequency at which a word stops to be a key.
    ///
    /// # Safety
    /// The rows hold `count` live C strings and flags.
    pub(super) unsafe fn scope(&self, graph: &Graph) -> Scope<'_> {
        let mut now = HashSet::new();
        for node in graph.nodes(c"File") {
            let path = path_bytes(node.path());
            if !path.is_empty() && !test_path(path) {
                now.insert(path);
            }
        }
        let mut before = now.len();
        let mut paths = HashSet::new();
        for i in 0..self.count as usize {
            // SAFETY: guaranteed by the caller.
            let (path, stored) = unsafe {
                (
                    CStr::from_ptr(*self.paths.add(i)).to_bytes(),
                    *self.stored.add(i),
                )
            };
            let changed = i < self.changed as usize;
            if changed {
                paths.insert(path);
            }
            if !test_path(path) {
                before += usize::from(!changed && stored);
                before -= usize::from(changed && !stored && now.contains(path));
            }
        }
        if key_df(before) != key_df(now.len()) {
            return Scope::All;
        }
        let documents: HashSet<_> = graph
            .nodes(c"Section")
            .map(|node| path_bytes(node.path()))
            .collect();
        paths.retain(|path| documents.contains(path));
        Scope::Files(paths)
    }
}

struct DocIndex<'a, 'graph> {
    corpus: &'a Corpus,
    files: &'a [File<'graph>],
    names: Vec<Vec<c_int>>,
    norms: Vec<f32>,
    is_test: &'a [bool],
    nodes: &'a [NodeRef<'graph>],
    functions: &'a [Function<'graph>],
    function_postings: Postings,
    file_postings: Postings,
}

fn key_df(count: usize) -> usize {
    (count / 20).max(50)
}

impl DocIndex<'_, '_> {
    fn evidence(
        &self,
        candidate: Candidate,
        rank: usize,
        section: &[c_int],
    ) -> Hit {
        let mut hit = candidate.hit(rank);
        for &term in &self.names[hit.index] {
            if section.binary_search(&term).is_ok() {
                hit.name_shared += 1;
                hit.name_idf = hit.name_idf.max(self.corpus.idf(term));
            }
        }
        hit
    }

    fn score(
        &self,
        stamp: usize,
        section: &mut Section<'_>,
        scratch: &mut SectionScratch,
    ) {
        let Some(body) = gated_body(section.node, &mut scratch.body) else {
            return;
        };
        let mut owned = Vec::new();
        let count = tokenize(section.node.name(), SECTION_TOKENS, |token| {
            owned.push(token)
        });
        tokenize(Some(body), SECTION_TOKENS - count, |token| {
            owned.push(token)
        });
        let tokens: Vec<_> = owned.iter().map(|token| token.ptr()).collect();
        let terms = self.corpus.terms(&tokens, &mut scratch.terms);
        let vector = &mut scratch.vector;
        vector.stamp = stamp as c_int;
        vector.norm = norm(terms.weights);
        for (term, weight) in terms.iter() {
            vector.weights[term as usize] = weight;
            vector.marks[term as usize] = vector.stamp;
        }

        let scores = Scores {
            postings: &self.function_postings,
            terms: |i: usize| (self.functions[i].terms(), self.norms[i]),
        };
        scores.rank(
            vector,
            terms.indices,
            &mut scratch.functions,
            |i| !self.is_test[i],
            SIGNAL_TOP_K,
            FLOOR,
        );
        let hits = scratch.functions.candidates.iter().copied().enumerate();
        section.results.hits.extend(
            hits.clone()
                .take(SIGNAL_TOP_K)
                .map(|(rank, hit)| self.evidence(hit, rank, terms.indices)),
        );
        if !section.home.is_empty() {
            section.results.local.extend(
                hits.skip(TOP_K)
                    .take_while(|(_, hit)| hit.score >= FLOOR)
                    .filter(|(_, hit)| {
                        position(section.home, self.nodes[hit.index].path())
                            == Position::Local
                    })
                    .take(LOCAL_K)
                    .map(|(rank, hit)| self.evidence(hit, rank, terms.indices)),
            );
        }

        let scores = Scores {
            postings: &self.file_postings,
            terms: |i: usize| (self.files[i].terms(), self.files[i].norm),
        };
        scores.rank(
            vector,
            terms.indices,
            &mut scratch.files,
            |_| true,
            FILE_K,
            f32::MAX,
        );
        section.results.files.extend(
            scratch
                .files
                .candidates
                .iter()
                .copied()
                .take(FILE_K)
                .enumerate()
                .map(|(rank, candidate)| candidate.hit(rank)),
        );
    }
}

fn section_family(graph: &Graph, node: NodeRef<'_>) -> c_int {
    graph
        .neighbors(node.id(), c"DEFINES", true)
        .filter_map(|id| graph.node(id))
        .filter(|target| {
            target.label() == Some(c"Diagram") && target.props().is_some()
        })
        .map(|target| {
            let (mut format, mut kind) = ([0; 32], [0; 32]);
            let f = json_string(target.props(), c"format", &mut format);
            let k = json_string(target.props(), c"diagram_kind", &mut kind);
            unsafe { cbm_sem_diag_family(c_pointer(f), c_pointer(k)) }
        })
        .max()
        .unwrap_or(0)
}

struct Rows {
    pointer: *mut DocRow,
    len: c_int,
    initialized: c_int,
}

impl Rows {
    fn new(capacity: usize) -> Option<Self> {
        // SAFETY: allocation is zeroed and uses the store's memory class.
        let pointer = unsafe { cbm_semantic_doc_rows_alloc(capacity) };
        (!pointer.is_null()).then_some(Self {
            pointer,
            len: 0,
            initialized: 0,
        })
    }

    fn push(
        &mut self,
        section: &CStr,
        target: &CStr,
        hit: Hit,
        p: f32,
        kind: Kind,
        pos: Position,
    ) -> bool {
        let evidence = CString::new(format!(
            "{{\"shared_terms\":{},\"name_tokens\":{},\"kind\":\"{}\",\"position\":\"{}\"}}",
            hit.shared, hit.name_shared, kind.name().to_string_lossy(), pos.name().to_string_lossy(),
        )).expect("numeric and static evidence");
        // SAFETY: capacity counts every possible hit, and the store owns the three copies.
        let row = unsafe {
            DocRow {
                section: cbm_semantic_doc_strdup(section.as_ptr()),
                target: cbm_semantic_doc_strdup(target.as_ptr()),
                rank: hit.rank,
                score: f64::from(hit.score),
                p: cbm_sem_p_2dp(p),
                evidence: cbm_semantic_doc_strdup(ffi_output::c_str(&evidence)),
            }
        };
        let complete = !(row.section.is_null()
            || row.target.is_null()
            || row.evidence.is_null());
        unsafe {
            let destination = self.pointer.add(self.len as usize);
            destination.write(row);
            ffi_output::written(destination, 1);
        }
        self.initialized += 1;
        self.len += c_int::from(complete);
        complete
    }

    fn publish(mut self, pipeline: *mut c_void) -> usize {
        // SAFETY: C takes ownership and frees these rows as store allocations.
        unsafe {
            cbm_pipeline_set_doc_candidates(pipeline, self.pointer, self.len)
        };
        self.pointer = std::ptr::null_mut();
        self.len as usize
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        // SAFETY: initialized includes a partially built row on allocation failure.
        unsafe { cbm_store_doc_candidates_free(self.pointer, self.initialized) };
    }
}

impl<'a> Section<'a> {
    fn candidates<'b>(
        &'b self,
        nodes: &'b [NodeRef<'a>],
        files: &'b [File<'a>],
    ) -> impl Iterator<Item = (NodeRef<'a>, Hit, Kind)> + 'b {
        self.results
            .hits
            .iter()
            .map(|&hit| (nodes[hit.index], hit, Kind::Function))
            .chain(
                self.results
                    .local
                    .iter()
                    .map(|&hit| (nodes[hit.index], hit, Kind::Local)),
            )
            .chain(
                self.results
                    .files
                    .iter()
                    .map(|&hit| (files[hit.index].node, hit, Kind::File)),
            )
            .chain(self.folder.map(|folder| {
                (
                    folder,
                    Hit {
                        rank: 1,
                        ..Hit::default()
                    },
                    Kind::Folder,
                )
            }))
    }

    fn publish_rows(
        &self,
        graph: &Graph,
        index: &DocIndex<'_, 'a>,
        rows: &mut Rows,
    ) -> bool {
        let Some(section_qn) = self.node.qn() else {
            return true;
        };
        let format = unsafe { cbm_sem_doc_format(c_pointer(self.node.path())) };
        let family = section_family(graph, self.node);
        for (target, hit, kind) in self.candidates(index.nodes, index.files) {
            let Some(qn) = target.qn() else { continue };
            if kind == Kind::Function
                && (hit.rank as usize > TOP_K || hit.score < FLOOR)
            {
                continue;
            }
            let pos = self.position(target, kind);
            // SAFETY: the enum values and score follow the existing semantic ABI.
            let p = unsafe {
                if kind == Kind::Folder {
                    cbm_sem_doc_folder_p(format, c_pointer(self.node.path()))
                } else {
                    cbm_sem_doc_section_p(
                        format,
                        family,
                        kind as c_int,
                        pos as c_int,
                        hit.score,
                    )
                }
            };
            if p <= 0.0
                || graph
                    .neighbors(self.node.id(), c"MENTIONS", true)
                    .any(|id| id == target.id())
            {
                continue;
            }
            if !rows.push(section_qn, qn, hit, p, kind, pos) {
                return false;
            }
        }
        true
    }

    fn position(&self, target: NodeRef<'_>, kind: Kind) -> Position {
        if kind == Kind::Folder {
            Position::Local
        } else {
            position(self.home, target.path())
        }
    }
}

fn collect_names(corpus: &Corpus, node: NodeRef<'_>) -> Vec<c_int> {
    let mut indices = Vec::new();
    tokenize(node.name(), NAME_TOKENS, |token| {
        let term = corpus.index(token.ptr());
        if term >= 0 && !indices.contains(&term) {
            indices.push(term);
        }
    });
    indices
}

pub(super) fn publish(
    graph: &Graph,
    pipeline: *mut c_void,
    functions: &[Function<'_>],
    nodes: &[NodeRef<'_>],
    corpus: &Corpus,
    scope: &Scope,
    workers: c_int,
) {
    if !unsafe { cbm_pipeline_doc_candidates_enabled(pipeline) } {
        unsafe {
            cbm_log(
                1,
                c"pass.semantic.doc_candidates".as_ptr(),
                c"skipped".as_ptr(),
                c"doc_candidates_off".as_ptr(),
                c_pointer(None),
            )
        };
        return;
    }
    let mut docs: Vec<_> = graph.nodes(c"Section").collect();
    if docs.is_empty() {
        return;
    }
    docs.sort_by(|a, b| {
        a.qn()
            .unwrap_or(c"")
            .cmp(b.qn().unwrap_or(c""))
            .then(a.start().cmp(&b.start()))
    });
    let start = profile_start();
    let is_test: Vec<_> = nodes.iter().copied().map(test_function).collect();
    let Some(files) = build_files(graph, functions, nodes, &is_test, corpus)
    else {
        return;
    };
    let mut sections = sections(graph, docs, &files);
    if let Scope::Files(paths) = scope {
        sections
            .retain(|section| paths.contains(path_bytes(section.node.path())));
    }
    profile_end(c"8a_doc_files_seq", start, files.len());
    let start = profile_start();
    let count = corpus.count() as usize;
    let Some(function_postings) =
        Postings::new(count, functions.iter().map(Function::terms))
    else {
        return;
    };
    let Some(file_postings) =
        Postings::new(count, files.iter().map(File::terms))
    else {
        return;
    };
    let index = DocIndex {
        corpus,
        files: &files,
        is_test: &is_test,
        nodes,
        functions,
        names: nodes
            .iter()
            .map(|&node| collect_names(corpus, node))
            .collect(),
        norms: functions.iter().map(|f| norm(f.terms().weights)).collect(),
        function_postings,
        file_postings,
    };
    profile_end(c"8b_doc_postings_seq", start, count);
    let start = profile_start();
    run_chunks(
        workers,
        &mut sections,
        1,
        |_| SectionScratch::new(functions.len(), files.len(), count),
        |_, scratch, stamp, section| {
            if let Some(scratch) = scratch {
                index.score(stamp, section, scratch);
            }
        },
    );
    profile_end(c"8c_doc_score_parallel", start, sections.len());
    let capacity = sections
        .iter()
        .map(|section| {
            let result = &section.results;
            result.hits.len().min(TOP_K)
                + result.local.len()
                + result.files.len()
                + 1
        })
        .sum();
    let rows = Rows::new(capacity).and_then(|mut rows| {
        sections
            .iter()
            .all(|section| section.publish_rows(graph, &index, &mut rows))
            .then_some(rows)
    });
    let count = rows.map_or_else(
        || {
            unsafe {
                cbm_pipeline_set_doc_candidates(
                    pipeline,
                    std::ptr::null_mut(),
                    0,
                )
            };
            0
        },
        |rows| rows.publish(pipeline),
    );
    log_count(
        c"pass.semantic.doc_candidates",
        c"sections",
        sections.len(),
        &[(c"files", files.len()), (c"rows", count)],
    );

    if let Some(out) = Output::env(c"CBM_SEM_DOC_SIGNALS") {
        for section in &sections {
            let home =
                CString::new(section.home).expect("path is from a C string");
            for (target, hit, kind) in section.candidates(nodes, &files) {
                doc_signal(
                    &out,
                    section.node,
                    target,
                    hit,
                    kind,
                    section.position(target, kind),
                    &home,
                );
            }
        }
    }
    if let Some(out) = Output::env(c"CBM_SEM_DOC_FUNCS") {
        for (i, &node) in nodes.iter().enumerate() {
            let (path, start, end) = location(Some(node));
            unsafe {
                out.print(c"%s\t%s:%d-%d\t%d\n", |file, format| {
                    libc::fprintf(
                        file,
                        format,
                        node.qn().unwrap_or(c"?").as_ptr(),
                        path.as_ptr(),
                        start,
                        end,
                        c_int::from(is_test[i]),
                    );
                });
            }
        }
    }
}

#[cfg(all(test, feature = "c-backend"))]
mod tests {
    use super::*;

    /// Skipping items that cannot reach the list must not change the list.
    #[test]
    fn rank_equals_scoring_every_item() {
        const TERMS: usize = 40;
        const ITEMS: usize = 1500;
        let mut seed = 7_u32;
        let mut next = |limit: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) % limit
        };
        let mut row = |odds: u32| -> (Vec<c_int>, Vec<f32>) {
            (0..TERMS as c_int)
                // The first terms are common, the last ones rare.
                .filter(|&term| next(odds + term as u32 * 2) < 3)
                .map(|term| (term, 0.1 + term as f32 / 8.0))
                .unzip()
        };
        let items: Vec<_> = (0..ITEMS).map(|_| row(4)).collect();
        let norms: Vec<_> = items.iter().map(|item| norm(&item.1)).collect();
        let terms = |i: usize| Terms {
            indices: &items[i].0,
            weights: &items[i].1,
        };
        let postings = Postings::new(TERMS, (0..ITEMS).map(terms)).unwrap();
        assert!(postings.common.iter().any(|&norm| norm > 0.0));
        let scores = Scores {
            postings: &postings,
            terms: |i: usize| (terms(i), norms[i]),
        };
        let mut scratch = CandidateScratch::new(ITEMS).unwrap();
        let mut skipped = 0;
        for stamp in 0..60 {
            let (indices, weights) = row(3);
            let mut section = SectionVector {
                weights: Buffer::filled(TERMS, 0.0).unwrap(),
                marks: Buffer::filled(TERMS, -1).unwrap(),
                stamp,
                norm: norm(&weights),
            };
            for (&term, &weight) in indices.iter().zip(&weights) {
                section.weights[term as usize] = weight;
                section.marks[term as usize] = stamp;
            }
            let eligible = |i: usize| !i.is_multiple_of(7);
            let mut all: Vec<_> = (0..ITEMS)
                .filter(|&i| {
                    eligible(i)
                        && items[i].0.iter().any(|term| {
                            indices.contains(term)
                                && postings.for_key(*term).is_some()
                        })
                })
                .map(|i| {
                    let (dot, shared) = section.dot(terms(i));
                    (i, dot / (section.norm * norms[i]), shared)
                })
                .collect();
            all.sort_by(|a, b| score_order(a.1, b.1).then(a.0.cmp(&b.0)));
            for (k, floor) in [(SIGNAL_TOP_K, FLOOR), (FILE_K, f32::MAX)] {
                // Both calls visit the same items under a stamp of their own.
                section.stamp = stamp * 2 + c_int::from(k == FILE_K);
                section.marks.iter_mut().for_each(|mark| {
                    if *mark >= 0 {
                        *mark = section.stamp;
                    }
                });
                scores.rank(
                    &section,
                    &indices,
                    &mut scratch,
                    eligible,
                    k,
                    floor,
                );
                let expected = all.iter().enumerate().filter(|(rank, item)| {
                    *rank < k || item.1 >= floor.min(all[k - 1].1)
                });
                let found = &scratch.candidates;
                assert_eq!(found.len(), expected.clone().count());
                for (candidate, (_, item)) in found.iter().zip(expected) {
                    assert_eq!(
                        (candidate.index, candidate.score, candidate.shared),
                        *item
                    );
                }
                skipped += all.len() - found.len();
            }
        }
        assert!(skipped > 0);
    }
}
