//! The linked C semantic engine and the pass's native graph access.

use crate::ffi_output;
use crate::native_graph_buffer::{
    Edge, Node, cbm_gbuf_find_by_id, cbm_gbuf_find_by_label,
    cbm_gbuf_find_edges_by_source_type, cbm_gbuf_find_edges_by_target_type,
};
use std::{
    ffi::{CStr, c_char, c_int, c_long, c_void},
    marker::PhantomData,
    mem::{MaybeUninit, size_of},
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
    slice,
    sync::Mutex,
};

pub(super) const DIM: usize = 768;
pub(super) const ROTATED_DIM: usize = 1024;
pub(super) const PROFILE_DIM: usize = 25;
pub(super) const MINHASH_WORDS: usize = 64;

pub(super) type Dense = [f32; DIM];

#[repr(C)]
pub(super) struct Code {
    pub packed: [u8; ROTATED_DIM / 2],
    pub scale: f32,
    pub offset: f32,
    pub sum: i32,
}

impl Code {
    const ZERO: Self = Self {
        packed: [0; ROTATED_DIM / 2],
        scale: 0.0,
        offset: 0.0,
        sum: 0,
    };
}

// cbm_sem_func_t in semantic.h. C borrows the path and the owned TF-IDF arrays.
#[repr(C)]
pub(super) struct Function<'graph> {
    pub id: i64,
    path: *const c_char,
    ext: *const c_char,
    indices: *mut c_int,
    weights: *mut f32,
    len: c_int,
    pub ri: Code,
    pub api: Code,
    pub types: Code,
    pub decorators: Code,
    pub profile: [f32; PROFILE_DIM],
    pub has_minhash: bool,
    pub minhash: [u32; MINHASH_WORDS],
    graph: PhantomData<&'graph CStr>,
}

// The graph strings are immutable. The pass writes a function only with exclusive access.
unsafe impl Send for Function<'_> {}
unsafe impl Sync for Function<'_> {}

impl<'graph> Function<'graph> {
    pub fn new(node: NodeRef<'graph>) -> Self {
        let path = node.path();
        let ext = path
            .and_then(|path| {
                path.to_bytes()
                    .iter()
                    .rposition(|&byte| byte == b'.')
                    .map(|dot| &path.to_bytes_with_nul()[dot..])
            })
            .and_then(|ext| CStr::from_bytes_with_nul(ext).ok())
            .unwrap_or(c"");
        Self {
            id: node.id(),
            path: c_pointer(path),
            ext: ext.as_ptr(),
            indices: ptr::null_mut(),
            weights: ptr::null_mut(),
            len: 0,
            ri: Code::ZERO,
            api: Code::ZERO,
            types: Code::ZERO,
            decorators: Code::ZERO,
            profile: [0.0; PROFILE_DIM],
            has_minhash: false,
            minhash: [0; MINHASH_WORDS],
            graph: PhantomData,
        }
    }

    pub fn path(&self) -> Option<&'graph CStr> {
        // SAFETY: the graph owns this path throughout the pass.
        unsafe { c_string(self.path) }
    }

    pub fn extension(&self) -> &CStr {
        // SAFETY: ext is a suffix of the path or the static empty string.
        unsafe { CStr::from_ptr(self.ext) }
    }

    pub fn terms(&self) -> Terms<'_> {
        Terms {
            // SAFETY: vectorization initializes exactly len elements of both arrays.
            indices: unsafe { array(self.indices, self.len) },
            weights: unsafe { array(self.weights, self.len) },
        }
    }

    pub fn build_terms(
        &mut self,
        corpus: &Corpus,
        tokens: &[TokenPtr],
        indices: &[c_int],
    ) {
        let Some(mut terms) = TermsBuffer::new(tokens.len()) else {
            return;
        };
        ffi_output::rows(indices);
        let len = corpus.fill_terms(tokens, indices.as_ptr(), &mut terms);
        self.indices = terms.indices.into_raw();
        self.weights = terms.weights.into_raw();
        self.len = len as c_int;
    }
}

impl Drop for Function<'_> {
    fn drop(&mut self) {
        // SAFETY: these are the two allocations transferred by build_terms, or null.
        unsafe {
            cbm_semantic_free(self.indices.cast());
            cbm_semantic_free(self.weights.cast());
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Terms<'a> {
    pub indices: &'a [c_int],
    pub weights: &'a [f32],
}

impl<'a> Terms<'a> {
    pub fn iter(self) -> impl Iterator<Item = (c_int, f32)> + 'a {
        self.indices
            .iter()
            .copied()
            .zip(self.weights.iter().copied())
    }
}

pub(super) struct TermsBuffer {
    indices: Buffer<c_int>,
    weights: Buffer<f32>,
}

impl TermsBuffer {
    pub fn new(count: usize) -> Option<Self> {
        Some(Self {
            indices: Buffer::filled(count, 0)?,
            weights: Buffer::filled(count, 0.0)?,
        })
    }

    pub fn terms(&self, len: usize) -> Terms<'_> {
        Terms {
            indices: &self.indices[..len],
            weights: &self.weights[..len],
        }
    }
}

#[repr(C)]
pub(super) struct Config {
    weights: [f32; 8],
    pub threshold: f32,
    pub max_edges: c_int,
}

#[repr(C)]
pub(super) struct Signals {
    pub tfidf: f32,
    pub ri: f32,
    pub minhash: f32,
    pub api: f32,
    pub types: f32,
    pub decorator: f32,
    pub profile: f32,
    pub proximity: f32,
    pub near_copy: bool,
}

#[repr(C)]
pub(super) struct DocRow {
    pub section: *const c_char,
    pub target: *const c_char,
    pub rank: c_int,
    pub score: f64,
    pub p: f64,
    pub evidence: *const c_char,
}

unsafe extern "C" {
    fn cbm_semantic_alloc(bytes: usize) -> *mut c_void;
    pub fn cbm_semantic_free(value: *mut c_void);
    pub fn cbm_semantic_doc_rows_alloc(count: usize) -> *mut DocRow;
    pub fn cbm_semantic_doc_strdup(value: *const c_char) -> *const c_char;
    pub fn cbm_semantic_edge_properties(
        score: f32,
        same_file: bool,
        out: *mut c_char,
        cap: usize,
    );
    pub fn cbm_semantic_dense_dot(
        a: *const f32,
        b: *const f32,
        count: usize,
    ) -> f32;
    pub fn cbm_semantic_section_dot(
        weights: *const f32,
        marks: *const c_int,
        stamp: c_int,
        indices: *const c_int,
        terms: *const f32,
        count: c_int,
        shared: *mut c_int,
    ) -> f32;
    pub fn cbm_semantic_seed(value: u32, seed: u64) -> u64;
    fn cbm_semantic_run_workers(
        workers: c_int,
        run: unsafe extern "C" fn(c_int, *mut c_void),
        data: *mut c_void,
    );
    pub fn cbm_semantic_mem_mb(peak: bool) -> usize;
    pub fn cbm_semantic_profile_start() -> u64;
    pub fn cbm_semantic_profile_end(
        phase: *const c_char,
        tick: u64,
        count: c_long,
    );
    pub fn cbm_mem_budget() -> usize;
    pub fn cbm_mem_charged() -> usize;
    pub fn cbm_mem_phases_enabled() -> bool;
    pub fn cbm_mem_release_to_os();
    pub fn cbm_log(level: c_int, message: *const c_char, ...);
    pub fn cbm_log_int(
        level: c_int,
        message: *const c_char,
        key: *const c_char,
        value: i64,
    );
    fn cbm_safe_getenv(
        key: *const c_char,
        buf: *mut c_char,
        capacity: usize,
        fallback: *const c_char,
    ) -> *const c_char;
    pub fn cbm_fopen(
        path: *const c_char,
        mode: *const c_char,
    ) -> *mut libc::FILE;

    pub fn cbm_gbuf_store_vector(
        graph: *mut c_void,
        id: i64,
        data: *const u8,
        len: c_int,
    ) -> c_int;
    pub fn cbm_gbuf_store_token_vector(
        graph: *mut c_void,
        token: *const c_char,
        data: *const u8,
        len: c_int,
        idf: f32,
    ) -> c_int;
    pub fn cbm_pipeline_project_name(pipeline: *const c_void) -> *const c_char;
    pub fn cbm_pipeline_doc_candidates_enabled(pipeline: *const c_void) -> bool;
    pub fn cbm_pipeline_set_doc_candidates(
        pipeline: *mut c_void,
        rows: *mut DocRow,
        count: c_int,
    );
    pub fn cbm_store_doc_candidates_free(rows: *mut DocRow, count: c_int);

    pub fn cbm_sem_ensure_ready();
    pub fn cbm_sem_get_config() -> Config;
    fn cbm_sem_tokenize(
        text: *const c_char,
        out: *mut *mut c_char,
        capacity: c_int,
    ) -> c_int;
    pub fn cbm_sem_random_index(token: *const c_char, out: *mut Dense);
    pub fn cbm_sem_normalize(vector: *mut Dense);
    pub fn cbm_sem_vec_add_scaled(
        out: *mut Dense,
        vector: *const Dense,
        factor: f32,
    );
    pub fn cbm_rsq_encode(vector: *const f32, code: *mut Code);
    pub fn cbm_rsq_decode(code: *const Code, vector: *mut f32);
    pub fn cbm_minhash_from_hex(
        hex: *const c_char,
        out: *mut [u32; MINHASH_WORDS],
    ) -> bool;
    pub fn cbm_ast_profile_from_str(
        text: *const c_char,
        profile: *mut [u16; PROFILE_DIM],
    ) -> bool;
    pub fn cbm_ast_profile_to_vector(
        profile: *const [u16; PROFILE_DIM],
        out: *mut f32,
    );
    fn cbm_sem_json_str(
        json: *const c_char,
        key: *const c_char,
        buf: *mut c_char,
        capacity: c_int,
    ) -> *const c_char;
    pub fn cbm_sem_combined_score(
        a: *const Function<'_>,
        b: *const Function<'_>,
        config: *const Config,
    ) -> f32;
    pub fn cbm_sem_signal_values(
        a: *const Function<'_>,
        b: *const Function<'_>,
        out: *mut Signals,
    );
    pub fn cbm_sem_doc_format(path: *const c_char) -> c_int;
    pub fn cbm_sem_diag_family(
        format: *const c_char,
        kind: *const c_char,
    ) -> c_int;
    pub fn cbm_sem_doc_section_p(
        format: c_int,
        family: c_int,
        kind: c_int,
        position: c_int,
        score: f32,
    ) -> f32;
    pub fn cbm_sem_doc_folder_p(format: c_int, path: *const c_char) -> f32;
    pub fn cbm_sem_p_2dp(p: f32) -> f64;

    fn cbm_sem_corpus_new() -> *mut c_void;
    fn cbm_sem_corpus_free(corpus: *mut c_void);
    fn cbm_sem_corpus_add_docs_batch(
        corpus: *mut c_void,
        tokens: *const TokenPtr,
        offsets: *const usize,
        counts: *const c_int,
        count: c_int,
    );
    fn cbm_sem_corpus_finalize(corpus: *mut c_void);
    fn cbm_sem_corpus_token_count(corpus: *const c_void) -> c_int;
    fn cbm_sem_corpus_token_index(
        corpus: *const c_void,
        token: *const c_char,
    ) -> c_int;
    fn cbm_sem_corpus_idf_at(corpus: *const c_void, index: c_int) -> f32;
    fn cbm_sem_corpus_ri_vec_at(
        corpus: *const c_void,
        index: c_int,
    ) -> *const Dense;
    fn cbm_sem_corpus_token_at(
        corpus: *const c_void,
        index: c_int,
        vec: *mut *const Dense,
        idf: *mut f32,
    ) -> *const c_char;
    fn cbm_sem_tfidf_terms(
        corpus: *const c_void,
        tokens: *const TokenPtr,
        token_indices: *const c_int,
        count: c_int,
        indices: *mut c_int,
        weights: *mut f32,
    ) -> c_int;
}

pub(super) fn c_pointer(value: Option<&CStr>) -> *const c_char {
    value.map_or(ptr::null(), ffi_output::c_str)
}

pub(super) unsafe fn c_string<'a>(value: *const c_char) -> Option<&'a CStr> {
    // SAFETY: callers supply a null pointer or a string valid for the returned borrow.
    (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) })
}

unsafe fn array<'a, T>(data: *const T, count: c_int) -> &'a [T] {
    if count <= 0 {
        return &[];
    }
    // SAFETY: a positive count from the native APIs means this many readable items.
    unsafe { slice::from_raw_parts(data, count as usize) }
}

pub(super) fn json_string<'a>(
    json: Option<&CStr>,
    key: &CStr,
    buf: &'a mut [c_char],
) -> Option<&'a CStr> {
    let json = json?;
    // SAFETY: the bounded decoder either returns null or a string in buf.
    unsafe {
        c_string(cbm_sem_json_str(
            json.as_ptr(),
            key.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as c_int,
        ))
    }
}

pub(super) fn env_value<'a>(
    key: &CStr,
    buf: &'a mut [c_char],
) -> Option<&'a CStr> {
    // SAFETY: without a fallback the returned string must be in buf.
    unsafe {
        c_string(cbm_safe_getenv(
            key.as_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            ptr::null(),
        ))
    }
}

#[derive(Clone, Copy)]
pub(super) struct NodeRef<'a>(&'a Node);

// The semantic pass never mutates the graph's nodes or their strings.
unsafe impl Send for NodeRef<'_> {}
unsafe impl Sync for NodeRef<'_> {}

impl<'a> NodeRef<'a> {
    pub fn id(self) -> i64 {
        self.0.id
    }
    pub fn name(self) -> Option<&'a CStr> {
        unsafe { c_string(self.0.name) }
    }
    pub fn qn(self) -> Option<&'a CStr> {
        unsafe { c_string(self.0.qualified_name) }
    }
    pub fn relative_qn(self, project: Option<&CStr>) -> Option<&'a CStr> {
        let qn = self.qn()?;
        let Some(relative) = project
            .and_then(|project| {
                qn.to_bytes_with_nul().strip_prefix(project.to_bytes())
            })
            .and_then(|suffix| suffix.strip_prefix(b"."))
        else {
            return Some(qn);
        };
        // SAFETY: the suffix retains the qualified name's original NUL terminator.
        Some(unsafe { CStr::from_bytes_with_nul_unchecked(relative) })
    }
    pub fn label(self) -> Option<&'a CStr> {
        unsafe { c_string(self.0.label) }
    }
    pub fn path(self) -> Option<&'a CStr> {
        unsafe { c_string(self.0.file_path) }
    }
    pub fn props(self) -> Option<&'a CStr> {
        unsafe { c_string(self.0.properties_json) }
    }
    pub fn start(self) -> c_int {
        self.0.start_line
    }
    pub fn end(self) -> c_int {
        self.0.end_line
    }
}

pub(super) struct Graph(pub *mut c_void);

// Lookup-only worker phases are joined before Rust does any graph writes.
unsafe impl Sync for Graph {}

impl Graph {
    pub fn nodes(&self, label: &CStr) -> impl Iterator<Item = NodeRef<'_>> {
        let (mut nodes, mut count) = (ptr::null(), 0);
        // SAFETY: C lends a read-only label index for the duration of the pass.
        let rc = unsafe {
            cbm_gbuf_find_by_label(
                self.0,
                label.as_ptr(),
                &mut nodes,
                &mut count,
            )
        };
        if rc != 0 {
            count = 0;
        }
        unsafe { array(nodes, count) }
            .iter()
            .filter_map(|&node| unsafe { node.as_ref().map(NodeRef) })
    }

    pub fn node(&self, id: i64) -> Option<NodeRef<'_>> {
        // SAFETY: the returned node belongs to the graph or is null.
        unsafe { cbm_gbuf_find_by_id(self.0, id).as_ref().map(NodeRef) }
    }

    pub fn neighbors(
        &self,
        id: i64,
        kind: &CStr,
        outbound: bool,
    ) -> impl Iterator<Item = i64> + '_ {
        let (mut edges, mut count) = (ptr::null(), 0);
        let lookup = if outbound {
            cbm_gbuf_find_edges_by_source_type
        } else {
            cbm_gbuf_find_edges_by_target_type
        };
        // SAFETY: the corresponding edge index is immutable during lookup phases.
        let rc =
            unsafe { lookup(self.0, id, kind.as_ptr(), &mut edges, &mut count) };
        if rc != 0 {
            count = 0;
        }
        unsafe { array::<*const Edge>(edges, count) }
            .iter()
            .filter_map(|&edge| unsafe { edge.as_ref() })
            .map(move |edge| {
                if outbound {
                    edge.target_id
                } else {
                    edge.source_id
                }
            })
    }
}

// C owns the allocation policy and accounting, Rust owns the initialized elements.
pub(super) struct Buffer<T> {
    ptr: NonNull<T>,
    len: usize,
}

unsafe impl<T: Send> Send for Buffer<T> {}
unsafe impl<T: Sync> Sync for Buffer<T> {}

impl<T> Buffer<T> {
    pub fn from_fn(
        len: usize,
        mut init: impl FnMut(usize) -> T,
    ) -> Option<Self> {
        let bytes = len.max(1).checked_mul(size_of::<T>())?;
        let ptr =
            NonNull::new(unsafe { cbm_semantic_alloc(bytes) }.cast::<T>())?;
        let mut result = Self { ptr, len: 0 };
        for i in 0..len {
            // SAFETY: the allocation has a slot for every item. Drop sees only the initialized prefix.
            unsafe { ptr.as_ptr().add(i).write(init(i)) };
            result.len += 1;
        }
        Some(result)
    }

    pub fn filled(len: usize, value: T) -> Option<Self>
    where
        T: Copy,
    {
        Self::from_fn(len, |_| value)
    }

    fn into_raw(self) -> *mut T {
        let ptr = self.ptr.as_ptr();
        std::mem::forget(self);
        ptr
    }
}

impl<T> Deref for Buffer<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        unsafe { slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl<T> DerefMut for Buffer<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        unsafe { slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl<T> Drop for Buffer<T> {
    fn drop(&mut self) {
        unsafe {
            ptr::drop_in_place(ptr::slice_from_raw_parts_mut(
                self.ptr.as_ptr(),
                self.len,
            ));
            cbm_semantic_free(self.ptr.as_ptr().cast());
        }
    }
}

pub(super) fn run_workers<F: Fn(usize) + Sync>(workers: c_int, run: F) {
    unsafe extern "C" fn callback<F: Fn(usize) + Sync>(
        id: c_int,
        context: *mut c_void,
    ) {
        // SAFETY: C shares this closure only until all workers have joined.
        let run = unsafe { &*context.cast::<F>() };
        run(id as usize);
    }
    unsafe {
        cbm_semantic_run_workers(
            workers,
            callback::<F>,
            (&raw const run).cast_mut().cast(),
        )
    };
}

pub(super) fn run_chunks<T: Send, S>(
    workers: c_int,
    rows: &mut [T],
    chunk: usize,
    init: impl Fn(usize) -> S + Sync,
    work: impl Fn(usize, &mut S, usize, &mut T) + Sync,
) {
    let pending = Mutex::new(rows.chunks_mut(chunk).enumerate());
    run_workers(workers, |worker| {
        let mut scratch = init(worker);
        loop {
            // Release the lock before processing the claimed, disjoint slice.
            let batch = pending.lock().expect("semantic worker queue").next();
            let Some((batch, rows)) = batch else { break };
            for (offset, row) in rows.iter_mut().enumerate() {
                work(worker, &mut scratch, batch * chunk + offset, row);
            }
        }
    });
}

// A borrowed C-allocated token. The caller holds its owner through FFI reads.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(super) struct TokenPtr(*mut c_char);

unsafe impl Send for TokenPtr {}
unsafe impl Sync for TokenPtr {}

impl TokenPtr {
    pub const NULL: Self = Self(ptr::null_mut());
    pub fn as_ptr(self) -> *const c_char {
        self.0
    }
}

pub(super) struct OwnedToken(TokenPtr);
// A shared OwnedToken exposes only an immutable C string.
unsafe impl Send for OwnedToken {}
unsafe impl Sync for OwnedToken {}

impl OwnedToken {
    pub fn ptr(&self) -> TokenPtr {
        self.0
    }
    pub fn bytes(&self) -> &[u8] {
        unsafe { CStr::from_ptr(self.0.0) }.to_bytes()
    }
}

impl Drop for OwnedToken {
    fn drop(&mut self) {
        unsafe { cbm_semantic_free(self.0.0.cast()) }
    }
}

pub(super) fn tokenize(
    text: Option<&CStr>,
    available: usize,
    mut push: impl FnMut(OwnedToken),
) -> usize {
    let mut items = [MaybeUninit::<*mut c_char>::uninit(); 1024];
    if available == 0 || text.is_none() {
        return 0;
    }
    let cap = available.min(items.len());
    // SAFETY: there is writable space for cap tokens. Each initialized token is owned.
    let len = unsafe {
        cbm_sem_tokenize(
            c_pointer(text),
            items.as_mut_ptr().cast(),
            cap as c_int,
        )
    } as usize;
    let mut pushed = 0;
    for item in &items[..len] {
        // SAFETY: Native tokenization initialized the reported prefix.
        let token = unsafe { item.assume_init() };
        if !token.is_null() {
            push(OwnedToken(TokenPtr(token)));
            pushed += 1;
        }
    }
    pushed
}

#[cfg(feature = "native-engine-test-seams")]
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_sem_test_tokenize_ctx(
    data: *mut c_void,
    push: unsafe extern "C" fn(*mut c_void, *const c_char),
) -> usize {
    tokenize(Some(c"ctx"), 2, |token| {
        // SAFETY: The test owns data, and the token lives through the callback.
        unsafe { push(data, token.ptr().0) }
    })
}

pub(super) fn duplicate_token(text: &CStr) -> Option<OwnedToken> {
    let bytes = text.to_bytes_with_nul();
    let ptr = unsafe { cbm_semantic_alloc(bytes.len()) }.cast::<c_char>();
    if ptr.is_null() {
        return None;
    }
    unsafe {
        ptr::copy_nonoverlapping(text.as_ptr(), ptr, bytes.len());
        ffi_output::written(ptr, bytes.len());
    }
    Some(OwnedToken(TokenPtr(ptr)))
}

pub(super) struct Corpus(*mut c_void);

// Mutating native calls require &mut self, and the C implementation shares reads across workers.
unsafe impl Sync for Corpus {}

impl Corpus {
    pub fn new() -> Self {
        Self(unsafe { cbm_sem_corpus_new() })
    }

    pub fn add(
        &mut self,
        tokens: &[TokenPtr],
        offsets: &[usize],
        counts: &[c_int],
    ) {
        ffi_output::rows(tokens);
        ffi_output::rows(offsets);
        ffi_output::rows(counts);
        unsafe {
            cbm_sem_corpus_add_docs_batch(
                self.0,
                tokens.as_ptr(),
                offsets.as_ptr(),
                counts.as_ptr(),
                counts.len() as c_int,
            );
        }
    }

    pub fn finalize(&mut self) {
        unsafe { cbm_sem_corpus_finalize(self.0) };
    }

    pub fn count(&self) -> c_int {
        unsafe { cbm_sem_corpus_token_count(self.0) }
    }

    pub fn index(&self, token: TokenPtr) -> c_int {
        unsafe { cbm_sem_corpus_token_index(self.0, token.as_ptr()) }
    }

    pub fn idf(&self, index: c_int) -> f32 {
        unsafe { cbm_sem_corpus_idf_at(self.0, index) }
    }

    pub fn ri(&self, index: c_int) -> Option<&Dense> {
        unsafe { cbm_sem_corpus_ri_vec_at(self.0, index).as_ref() }
    }

    pub fn token(&self, index: c_int) -> Option<(&CStr, &Dense, f32)> {
        let (mut vector, mut idf) = (ptr::null(), 0.0);
        unsafe {
            let token =
                cbm_sem_corpus_token_at(self.0, index, &mut vector, &mut idf);
            Some((c_string(token)?, vector.as_ref()?, idf))
        }
    }

    fn fill_terms(
        &self,
        tokens: &[TokenPtr],
        lookup: *const c_int,
        out: &mut TermsBuffer,
    ) -> usize {
        debug_assert!(out.indices.len() >= tokens.len());
        ffi_output::rows(tokens);
        unsafe {
            cbm_sem_tfidf_terms(
                self.0,
                tokens.as_ptr(),
                lookup,
                tokens.len() as c_int,
                out.indices.as_mut_ptr(),
                out.weights.as_mut_ptr(),
            ) as usize
        }
    }

    pub fn terms<'a>(
        &self,
        tokens: &[TokenPtr],
        out: &'a mut TermsBuffer,
    ) -> Terms<'a> {
        let len = self.fill_terms(tokens, ptr::null(), out);
        out.terms(len)
    }
}

impl Drop for Corpus {
    fn drop(&mut self) {
        unsafe { cbm_sem_corpus_free(self.0) };
    }
}
