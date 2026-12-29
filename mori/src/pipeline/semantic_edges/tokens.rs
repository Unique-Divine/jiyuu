//! Token order is part of the corpus: co-occurrence uses positions and windows.

use super::native::{
    Buffer, Corpus, DIM, Dense, Function, Graph, MINHASH_WORDS, NodeRef,
    OwnedToken, PROFILE_DIM, TokenPtr, cbm_ast_profile_from_str,
    cbm_ast_profile_to_vector, cbm_gbuf_store_vector, cbm_minhash_from_hex,
    cbm_rsq_encode, cbm_sem_normalize, cbm_sem_random_index,
    cbm_sem_vec_add_scaled, duplicate_token, json_string, run_chunks, tokenize,
};
use crate::ffi_output;
use std::{
    borrow::Borrow,
    collections::HashSet,
    ffi::{CStr, CString, c_int},
    hash::{Hash, Hasher},
    sync::Mutex,
};

const MAX_TOKENS: usize = 512;
const MAX_CALLEES: usize = 64;
const ARRAY_ITEMS: usize = 16;

fn call_names<'a>(
    graph: &'a Graph,
    node: NodeRef<'_>,
    outbound: bool,
) -> Vec<&'a CStr> {
    let mut names: Vec<_> = graph
        .neighbors(node.id(), c"CALLS", outbound)
        .filter_map(|id| graph.node(id)?.name())
        .collect();
    names.sort_unstable();
    names
}

fn array_strings<'a>(
    json: Option<&'a CStr>,
    key: &str,
) -> impl Iterator<Item = CString> + 'a {
    let search = format!("\"{key}\":[");
    let mut rest = json
        .and_then(|s| {
            let bytes = s.to_bytes();
            let start = bytes
                .windows(search.len())
                .position(|w| w == search.as_bytes())?;
            Some(&bytes[start + search.len()..])
        })
        .unwrap_or_default();
    // Items keep their escapes. String fields use a different decoder.
    std::iter::from_fn(move || {
        let start = rest.iter().position(|&b| b == b'"' || b == b']')?;
        if rest[start] == b']' {
            return None;
        }
        let tail = &rest[start + 1..];
        let mut end = 0;
        while *tail.get(end)? != b'"' {
            end += if tail[end] == b'\\' { 2 } else { 1 };
        }
        rest = &tail[end + 1..];
        CString::new(&tail[..end]).ok()
    })
    .take(ARRAY_ITEMS)
}

fn add_vector_term(vector: &mut Dense, token: &CStr) {
    let mut ri = [0.0; DIM];
    // SAFETY: the C routines read a valid C string and fixed-size dense arrays.
    unsafe {
        cbm_sem_random_index(ffi_output::c_str(token), &mut ri);
        cbm_sem_vec_add_scaled(vector, &ri, 1.0);
    }
}

pub(super) fn collect_signals(
    graph: &Graph,
    node: NodeRef<'_>,
    function: &mut Function<'_>,
) {
    let props = node.props();
    if let Some(bytes) = props.map(CStr::to_bytes) {
        let prefix = b"\"fp\":\"";
        if let Some(start) =
            bytes.windows(prefix.len()).position(|w| w == prefix)
        {
            let hex = &bytes[start + prefix.len()..];
            if let Some(end) = hex.iter().position(|&byte| byte == b'"')
                && end == MINHASH_WORDS * 8
                && let Ok(hex) = CString::new(&hex[..end])
            {
                // SAFETY: the decoder fills exactly MINHASH_WORDS words.
                function.has_minhash = unsafe {
                    cbm_minhash_from_hex(
                        ffi_output::c_str(&hex),
                        &mut function.minhash,
                    )
                };
            }
        }
    }
    let mut profile_text = [0; 200];
    let mut profile = [0; PROFILE_DIM];
    if let Some(value) = json_string(props, c"sp", &mut profile_text) {
        // SAFETY: profile and function.profile match the native fixed-size arrays.
        unsafe {
            if cbm_ast_profile_from_str(value.as_ptr(), &mut profile) {
                cbm_ast_profile_to_vector(
                    &profile,
                    function.profile.as_mut_ptr(),
                );
            }
        }
    }

    let mut api = [0.0; DIM];
    ffi_output::rows(&api);
    for name in call_names(graph, node, true).into_iter().take(MAX_CALLEES) {
        add_vector_term(&mut api, name);
    }
    let mut types = [0.0; DIM];
    ffi_output::rows(&types);
    let mut return_type = [0; 128];
    if let Some(value) = json_string(props, c"return_type", &mut return_type) {
        add_vector_term(&mut types, value);
    }
    for value in array_strings(props, "param_types") {
        add_vector_term(&mut types, &value);
    }
    let mut decorators = [0.0; DIM];
    ffi_output::rows(&decorators);
    for value in array_strings(props, "decorators") {
        add_vector_term(&mut decorators, &value);
    }
    // SAFETY: all inputs and codes have the sizes required by the native engine.
    unsafe {
        cbm_sem_normalize(&mut api);
        cbm_rsq_encode(api.as_ptr(), &mut function.api);
        cbm_sem_normalize(&mut types);
        cbm_rsq_encode(types.as_ptr(), &mut function.types);
        cbm_sem_normalize(&mut decorators);
        cbm_rsq_encode(decorators.as_ptr(), &mut function.decorators);
    }
}

impl PartialEq for OwnedToken {
    fn eq(&self, other: &Self) -> bool {
        self.bytes() == other.bytes()
    }
}
impl Eq for OwnedToken {}
impl Hash for OwnedToken {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.bytes().hash(state);
    }
}
impl Borrow<[u8]> for OwnedToken {
    fn borrow(&self) -> &[u8] {
        self.bytes()
    }
}

#[derive(Default)]
pub(super) struct TokenPool {
    strings: HashSet<OwnedToken>,
    packed: Vec<TokenPtr>,
}

impl TokenPool {
    fn push(&mut self, token: OwnedToken) {
        let ptr = match self.strings.get(token.bytes()) {
            Some(canon) => canon.ptr(),
            None => {
                let ptr = token.ptr();
                self.strings.insert(token);
                ptr
            }
        };
        self.packed.push(ptr);
    }

    fn text(&mut self, text: Option<&CStr>, base: usize) {
        tokenize(text, (base + MAX_TOKENS) - self.packed.len(), |token| {
            self.push(token)
        });
    }

    fn patterns(
        &mut self,
        text: Option<&CStr>,
        base: usize,
        rules: &[(&[&[u8]], &[&CStr])],
    ) {
        let Some(text) = text else { return };
        let bytes = text.to_bytes();
        for (needles, words) in rules {
            if needles.iter().any(|&needle| {
                bytes.windows(needle.len()).any(|part| part == needle)
            }) {
                for word in *words {
                    if self.packed.len() == base + MAX_TOKENS {
                        return;
                    }
                    if let Some(token) = duplicate_token(word) {
                        self.push(token);
                    }
                }
            }
        }
    }

    fn node(
        &mut self,
        graph: &Graph,
        node: NodeRef<'_>,
        project: Option<&CStr>,
    ) -> (usize, c_int) {
        let base = self.packed.len();
        let props = node.props();
        let mut value = [0; 512];
        let calls = call_names(graph, node, true);

        self.text(node.name(), base);
        self.text(node.relative_qn(project), base);
        self.text(node.path(), base);
        for key in [c"signature", c"return_type", c"docstring"] {
            self.text(json_string(props, key, &mut value), base);
        }
        for key in ["param_names", "param_types", "decorators"] {
            for item in array_strings(props, key) {
                self.text(Some(&item), base);
            }
        }
        self.text(json_string(props, c"bt", &mut value), base);
        for &name in calls.iter().take(MAX_CALLEES) {
            self.text(Some(name), base);
        }
        for name in call_names(graph, node, false).into_iter().take(MAX_CALLEES)
        {
            self.text(Some(name), base);
        }

        self.patterns(
            json_string(props, c"bt", &mut value),
            base,
            &[
                (
                    &[b"except", b"catch", b"rescue"],
                    &[c"error", c"handling", c"exception"],
                ),
                (&[b"raise", b"throw"], &[c"error", c"exception", c"throw"]),
                (&[b"logger", b"logging", b"log_"], &[c"logging", c"log"]),
            ],
        );
        for name in calls {
            if self.packed.len() == base + MAX_TOKENS {
                break;
            }
            self.patterns(
                Some(name),
                base,
                &[
                    (
                        &[b"log", b"Log", b"warn", b"debug", b"info"],
                        &[c"logging", c"log"],
                    ),
                    (
                        &[b"Error", b"error", b"Errorf", b"panic"],
                        &[c"error", c"handling"],
                    ),
                    (
                        &[
                            b"open", b"read", b"write", b"close", b"Open",
                            b"Read",
                        ],
                        &[c"io", c"file"],
                    ),
                ],
            );
        }
        self.patterns(
            json_string(props, c"decorators", &mut value[..256]),
            base,
            &[
                (
                    &[b"route", b"Route", b"app."],
                    &[c"routing", c"endpoint", c"handler"],
                ),
                (&[b"middleware", b"Middleware"], &[c"middleware"]),
                (&[b"test", b"Test", b"pytest"], &[c"test", c"testing"]),
            ],
        );
        self.patterns(
            node.name(),
            base,
            &[
                (&[b"test_", b"Test"], &[c"test", c"testing"]),
                (&[b"middleware", b"Middleware"], &[c"middleware"]),
                (&[b"handler", b"Handler"], &[c"handler"]),
                (
                    &[b"validator", b"Validator", b"validate", b"Validate"],
                    &[c"validation"],
                ),
            ],
        );
        (base, (self.packed.len() - base) as c_int)
    }
}

pub(super) struct PackedTokens {
    items: Vec<TokenPtr>,
    offsets: Vec<usize>,
    counts: Vec<c_int>,
}

impl PackedTokens {
    pub fn new(
        graph: &Graph,
        project: Option<&CStr>,
        nodes: &[NodeRef<'_>],
        pools: &mut [Mutex<TokenPool>],
        workers: c_int,
    ) -> Self {
        let mut positions = vec![(0, 0, 0); nodes.len()];
        run_chunks(
            workers,
            &mut positions,
            16,
            |worker| pools[worker].lock().expect("semantic token pool"),
            |worker, pool, i, entry| {
                let (offset, count) = pool.node(graph, nodes[i], project);
                *entry = (worker, offset, count);
            },
        );
        let mut bases = Vec::with_capacity(pools.len());
        let total = pools
            .iter_mut()
            .map(|p| p.get_mut().expect("semantic token pool").packed.len())
            .sum();
        let mut items = Vec::with_capacity(total);
        for pool in pools {
            let pool = pool.get_mut().expect("semantic token pool");
            bases.push(items.len());
            items.append(&mut pool.packed);
            pool.packed = Vec::new();
        }
        let (offsets, counts) = positions
            .into_iter()
            .map(|(worker, offset, count)| (bases[worker] + offset, count))
            .unzip();
        if items.is_empty() {
            items.push(TokenPtr::NULL);
        }
        Self {
            items,
            offsets,
            counts,
        }
    }

    pub fn documents(&self) -> impl Iterator<Item = &[TokenPtr]> {
        self.offsets
            .iter()
            .zip(&self.counts)
            .map(|(&start, &count)| &self.items[start..start + count as usize])
    }

    pub fn add_to(&self, corpus: &mut Corpus) {
        corpus.add(&self.items, &self.offsets, &self.counts);
    }

    pub fn document(&self, index: usize) -> &[TokenPtr] {
        let start = self.offsets[index];
        &self.items[start..start + self.counts[index] as usize]
    }
}

pub(super) fn quantize(vector: &Dense) -> [u8; DIM] {
    vector.map(|v| (v.clamp(-1.0, 1.0) * 127.0) as i8 as u8)
}

fn token_indices(corpus: &Corpus, tokens: &[TokenPtr], indices: &mut [c_int]) {
    for (index, &token) in indices.iter_mut().zip(tokens) {
        *index = corpus.index(token);
    }
}

/// The word counts alone. The corpus does not need to be finalized.
pub(super) fn build_function_terms(
    corpus: &Corpus,
    functions: &mut [Function<'_>],
    tokens: &PackedTokens,
    workers: c_int,
) {
    run_chunks(
        workers,
        functions,
        16,
        |_| [0; MAX_TOKENS],
        |_, indices, i, function| {
            let tokens = tokens.document(i);
            let indices = &mut indices[..tokens.len()];
            token_indices(corpus, tokens, indices);
            function.build_terms(corpus, tokens, indices);
        },
    );
}

pub(super) fn build_function_vectors(
    graph: &Graph,
    corpus: &Corpus,
    functions: &mut [Function<'_>],
    tokens: &PackedTokens,
    workers: c_int,
) {
    // A worker builds a dense RI vector, then retains only its code and int8 row.
    let Some(mut qvecs) = Buffer::filled(functions.len(), [0; DIM]) else {
        return;
    };
    // Each pending item owns its function and output row for the worker call.
    let mut rows: Vec<_> = functions.iter_mut().zip(qvecs.iter_mut()).collect();
    run_chunks(
        workers,
        &mut rows,
        16,
        |_| [0; MAX_TOKENS],
        |_, indices, i, (function, qvec)| {
            let tokens = tokens.document(i);
            let indices = &mut indices[..tokens.len()];
            token_indices(corpus, tokens, indices);
            function.build_terms(corpus, tokens, indices);
            let mut dense = [0.0; DIM];
            ffi_output::rows(&dense);
            // SAFETY: the corpus is finalized, and the accumulator is worker-owned.
            unsafe {
                for &index in indices.iter() {
                    if let Some(ri) = corpus.ri(index) {
                        cbm_sem_vec_add_scaled(
                            &mut dense,
                            ri,
                            corpus.idf(index),
                        );
                    }
                }
                cbm_sem_normalize(&mut dense);
                cbm_rsq_encode(dense.as_ptr(), &mut function.ri);
            }
            **qvec = quantize(&dense);
        },
    );
    for (function, qvec) in functions.iter().zip(qvecs.iter()) {
        ffi_output::rows(qvec);
        // SAFETY: the graph copies each row. All readers have joined.
        unsafe {
            cbm_gbuf_store_vector(
                graph.0,
                function.id,
                qvec.as_ptr(),
                DIM as c_int,
            )
        };
    }
}
