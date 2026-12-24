//! Semantic graph edges, persisted vectors, and documentation candidates.

mod diagnostics;
mod docs;
mod native;
mod score;
mod tokens;

use self::{
    diagnostics::{dump_corpus, hash_tokens},
    native::{
        Buffer, Corpus, DIM, Function, Graph, c_pointer, c_string,
        cbm_gbuf_store_token_vector, cbm_log, cbm_log_int, cbm_mem_budget,
        cbm_mem_charged, cbm_mem_phases_enabled, cbm_mem_release_to_os,
        cbm_pipeline_doc_candidates_enabled, cbm_pipeline_project_name,
        cbm_sem_ensure_ready, cbm_sem_get_config, cbm_semantic_mem_mb,
        cbm_semantic_profile_end, cbm_semantic_profile_start, env_value,
        run_chunks,
    },
    tokens::{
        PackedTokens, TokenPool, build_function_terms, build_function_vectors,
        collect_signals, quantize,
    },
};
use crate::ffi_output;
use std::{
    ffi::{CStr, CString, c_int, c_long, c_void},
    sync::Mutex,
};

const MIB: usize = 1024 * 1024;
const INFO: c_int = 1;

fn decimal(value: usize) -> CString {
    CString::new(value.to_string()).expect("decimal count")
}

fn log_count(
    message: &CStr,
    key: &CStr,
    value: usize,
    extra: &[(&CStr, usize)],
) {
    // SAFETY: each variadic key has a value, and the last argument terminates the list.
    unsafe {
        match extra {
            [] => {
                cbm_log_int(INFO, message.as_ptr(), key.as_ptr(), value as i64)
            }
            [(key2, value2)] => cbm_log(
                INFO,
                message.as_ptr(),
                key.as_ptr(),
                ffi_output::c_str(&decimal(value)),
                key2.as_ptr(),
                ffi_output::c_str(&decimal(*value2)),
                c_pointer(None),
            ),
            [(key2, value2), (key3, value3)] => cbm_log(
                INFO,
                message.as_ptr(),
                key.as_ptr(),
                ffi_output::c_str(&decimal(value)),
                key2.as_ptr(),
                ffi_output::c_str(&decimal(*value2)),
                key3.as_ptr(),
                ffi_output::c_str(&decimal(*value3)),
                c_pointer(None),
            ),
            _ => unreachable!("semantic logs have at most three fields"),
        }
    }
}

fn log_done(count: usize) {
    unsafe {
        cbm_log(
            INFO,
            c"pass.done".as_ptr(),
            c"pass".as_ptr(),
            c"semantic_edges".as_ptr(),
            c"edges".as_ptr(),
            ffi_output::c_str(&decimal(count)),
            c_pointer(None),
        );
    }
}

fn profile_start() -> u64 {
    unsafe { cbm_semantic_profile_start() }
}

fn profile_end(phase: &CStr, tick: u64, count: usize) {
    unsafe { cbm_semantic_profile_end(phase.as_ptr(), tick, count as c_long) };
}

fn mem_mark(step: &CStr) {
    unsafe {
        if cbm_mem_phases_enabled() {
            cbm_log(
                INFO,
                c"mem.semantic.step".as_ptr(),
                c"step".as_ptr(),
                step.as_ptr(),
                c"sem_live_mb".as_ptr(),
                ffi_output::c_str(&decimal(cbm_semantic_mem_mb(false))),
                c"sem_peak_mb".as_ptr(),
                ffi_output::c_str(&decimal(cbm_semantic_mem_mb(true))),
                c"charged_mb".as_ptr(),
                ffi_output::c_str(&decimal(cbm_mem_charged() / MIB)),
                c_pointer(None),
            );
        }
    }
}

fn batch_size(count: usize) -> usize {
    const MIN_BATCH: usize = 4096;
    const BYTES_PER_FUNCTION: usize = 4096;
    if let Some(forced) = env_value(c"CBM_SEM_BATCH", &mut [0; 16]) {
        let forced = unsafe { libc::atoi(forced.as_ptr()) };
        if forced > 0 && (forced as usize) < count {
            unsafe {
                cbm_log(
                    INFO,
                    c"mem.semantic.batches".as_ptr(),
                    c"functions".as_ptr(),
                    ffi_output::c_str(&decimal(count)),
                    c"batch".as_ptr(),
                    ffi_output::c_str(&decimal(forced as usize)),
                    c"reason".as_ptr(),
                    c"env".as_ptr(),
                    c_pointer(None),
                );
            }
            return forced as usize;
        }
    }
    let budget = unsafe { cbm_mem_budget() };
    if budget == 0 || count <= MIN_BATCH {
        return count;
    }
    let headroom = budget.saturating_sub(unsafe { cbm_mem_charged() });
    let transient = count * BYTES_PER_FUNCTION;
    let share = headroom / 2;
    if transient <= share {
        return count;
    }
    let batch = (share / BYTES_PER_FUNCTION).clamp(MIN_BATCH, count);
    unsafe {
        cbm_log(
            INFO,
            c"mem.semantic.batches".as_ptr(),
            c"functions".as_ptr(),
            ffi_output::c_str(&decimal(count)),
            c"batch".as_ptr(),
            ffi_output::c_str(&decimal(batch)),
            c"headroom_mb".as_ptr(),
            ffi_output::c_str(&decimal(headroom / MIB)),
            c"transient_mb".as_ptr(),
            ffi_output::c_str(&decimal(transient / MIB)),
            c_pointer(None),
        );
    }
    batch
}

fn finalize_corpus(graph: &Graph, corpus: &mut Corpus) {
    let start = profile_start();
    corpus.finalize(); // the word vectors
    dump_corpus(corpus);
    let count = corpus.count();
    profile_end(c"3b_corpus_finalize_seq", start, count as usize);
    let start = profile_start();
    for i in 0..count {
        if let Some((token, vector, idf)) = corpus.token(i)
            && idf > 0.01
        {
            let bytes = quantize(vector);
            ffi_output::rows(&bytes);
            // SAFETY: C copies the string and the fixed-size row.
            unsafe {
                cbm_gbuf_store_token_vector(
                    graph.0,
                    token.as_ptr(),
                    bytes.as_ptr(),
                    DIM as c_int,
                    idf,
                );
            }
        }
    }
    log_count(
        c"pass.semantic.token_vectors",
        c"count",
        count as usize,
        &[],
    );
    profile_end(c"3c_token_vec_export_seq", start, count as usize);
}

/// Native callers keep the graph and pipeline exclusively borrowed until the pass returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_semantic_edges(
    graph: *mut c_void,
    pipeline: *mut c_void,
    doc_only: bool,
    docs: Option<&docs::Changed>,
    workers: c_int,
) -> bool {
    // SAFETY: pipeline is the live pipeline from the entry point's context.
    if doc_only && !unsafe { cbm_pipeline_doc_candidates_enabled(pipeline) } {
        return false;
    }
    // SAFETY: native callers lend the path rows for the duration of this pass.
    let scope = docs.map_or(docs::Scope::All, |docs| unsafe {
        docs.scope(&Graph(graph))
    });
    if scope.is_empty() {
        return true;
    }
    unsafe {
        let doc_only = if doc_only { c"true" } else { c"false" };
        cbm_log(
            INFO,
            c"pass.start".as_ptr(),
            c"pass".as_ptr(),
            c"semantic_edges".as_ptr(),
            c"doc_only".as_ptr(),
            doc_only.as_ptr(),
            c_pointer(None),
        );
    }
    let graph = Graph(graph);
    // Changed documents are scored by word counts. Their repair stores no
    // vectors and no code edges, so it needs neither here.
    let terms_only = matches!(scope, docs::Scope::Files(_));
    // SAFETY: the live pipeline owns its project name for the duration of this pass.
    let project = unsafe { c_string(cbm_pipeline_project_name(pipeline)) };
    let workers = workers.max(1);
    let config = unsafe { cbm_sem_get_config() };
    let start = profile_start();
    let mut nodes: Vec<_> = graph
        .nodes(c"Function")
        .chain(graph.nodes(c"Method"))
        .collect();
    nodes.sort_unstable_by(|a, b| {
        a.relative_qn(project)
            .unwrap_or(c"")
            .cmp(b.relative_qn(project).unwrap_or(c""))
            .then_with(|| a.path().cmp(&b.path()))
            .then_with(|| a.id().cmp(&b.id()))
    });
    let count = nodes.len();
    let Some(mut functions) =
        Buffer::from_fn(count, |i| Function::new(nodes[i]))
    else {
        log_done(0);
        return matches!(scope, docs::Scope::Files(_));
    };
    profile_end(c"1a_scan_seq", start, count);

    // The semantic engine initializes pretrained lookup state before the workers run.
    unsafe { cbm_sem_ensure_ready() };
    let start = profile_start();
    if !terms_only {
        run_chunks(
            workers,
            &mut functions,
            64,
            |_| (),
            |_, _, i, function| {
                collect_signals(&graph, nodes[i], function);
            },
        );
    }
    profile_end(c"1b_decode_build_parallel", start, count);
    log_count(c"pass.semantic.collected", c"functions", count, &[]);
    if count < 2 {
        log_done(0);
        return matches!(scope, docs::Scope::Files(_));
    }
    mem_mark(c"1b_decode_build");

    let mut pools: Vec<_> = (0..workers)
        .map(|_| Mutex::new(TokenPool::default()))
        .collect();
    let batch = batch_size(count);
    let mut corpus = Corpus::new();
    let mut all_tokens = None;
    if batch < count {
        let start = profile_start();
        for batch in nodes.chunks(batch) {
            let tokens =
                PackedTokens::new(&graph, project, batch, &mut pools, workers);
            hash_tokens(tokens.documents());
            tokens.add_to(&mut corpus);
            drop(tokens);
            unsafe { cbm_mem_release_to_os() };
        }
        profile_end(c"2+3a_tokenize_count_batched", start, count);
        mem_mark(c"3a_corpus_batched");
        if !terms_only {
            finalize_corpus(&graph, &mut corpus);
        }
        mem_mark(c"3c_export");
        let start = profile_start();
        for (nodes, functions) in
            nodes.chunks(batch).zip(functions.chunks_mut(batch))
        {
            let tokens =
                PackedTokens::new(&graph, project, nodes, &mut pools, workers);
            if terms_only {
                build_function_terms(&corpus, functions, &tokens, workers);
            } else {
                build_function_vectors(
                    &graph, &corpus, functions, &tokens, workers,
                );
            }
            drop(tokens);
            unsafe { cbm_mem_release_to_os() };
        }
        profile_end(c"2+4_tokenize_vectorize_batched", start, count);
    } else {
        let start = profile_start();
        let tokens =
            PackedTokens::new(&graph, project, &nodes, &mut pools, workers);
        profile_end(c"2_tokenize_parallel", start, count);
        mem_mark(c"2_tokenize");
        let start = profile_start();
        hash_tokens(tokens.documents());
        tokens.add_to(&mut corpus);
        profile_end(c"3a_corpus_batch", start, count);
        if !terms_only {
            finalize_corpus(&graph, &mut corpus);
        }
        mem_mark(c"3_corpus");
        let start = profile_start();
        if terms_only {
            build_function_terms(&corpus, &mut functions, &tokens, workers);
        } else {
            build_function_vectors(
                &graph,
                &corpus,
                &mut functions,
                &tokens,
                workers,
            );
        }
        profile_end(c"4_build_and_store_vec", start, count);
        all_tokens = Some(tokens);
    }
    mem_mark(c"4_vectors");
    log_count(c"pass.semantic.vectors_stored", c"count", count, &[]);
    let edges = if doc_only || terms_only {
        0
    } else {
        score::score(&graph, &functions, &config, workers)
    };

    docs::publish(
        &graph, pipeline, &functions, &nodes, &corpus, &scope, workers,
    );
    let start = profile_start();
    log_done(edges);
    drop(all_tokens);
    drop(functions);
    drop(pools);
    drop(corpus);
    profile_end(c"7_cleanup", start, 0);
    matches!(scope, docs::Scope::Files(_))
}
