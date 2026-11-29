//! LSH scores use the shared candidate collector and best-first admission.

use super::{
    diagnostics::{Output, dump_pair, dump_signals},
    log_count, mem_mark,
    native::{
        Buffer, Config, Function, Graph, ROTATED_DIM, cbm_rsq_decode,
        cbm_sem_combined_score, cbm_semantic_dense_dot,
        cbm_semantic_edge_properties, cbm_semantic_seed, env_value, run_chunks,
        run_workers,
    },
    profile_end, profile_start,
};
use crate::{
    native_graph_buffer::cbm_gbuf_insert_edge,
    semantic_admission::{Pair, mori_semantic_admit_best_first},
    semantic_candidates::{
        BAND_BITS, BAND_COUNT, BAND_VALUES, Bands, Bucket, MAX_CANDIDATES,
        SEEN_CAPACITY, Seen, mori_semantic_collect_candidates,
    },
};
use std::{
    ffi::c_int,
    mem::MaybeUninit,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

const PLANES: usize = 64;

fn signatures(
    functions: &[Function<'_>],
    workers: c_int,
) -> Option<Buffer<u64>> {
    let planes = Buffer::from_fn(PLANES, |plane| {
        std::array::from_fn::<_, ROTATED_DIM, _>(|dim| {
            // SAFETY: the seed operation hashes a native u32 with no borrowed memory.
            let seed = unsafe {
                cbm_semantic_seed(dim as u32, (plane * ROTATED_DIM) as u64)
            };
            (seed as u32 as f32 / u32::MAX as f32) - 0.5
        })
    })?;
    let mut signatures = Buffer::filled(functions.len(), 0)?;
    run_chunks(
        workers,
        &mut signatures,
        16,
        |_| [0.0; ROTATED_DIM],
        |_, decoded, i, sig| {
            // SAFETY: decoded is a full rotated vector, and the RI code belongs to this function.
            unsafe { cbm_rsq_decode(&functions[i].ri, decoded.as_mut_ptr()) };
            for (bit, plane) in planes.iter().enumerate() {
                // SAFETY: both arrays contain ROTATED_DIM floats.
                if unsafe {
                    cbm_semantic_dense_dot(
                        decoded.as_ptr(),
                        plane.as_ptr(),
                        ROTATED_DIM,
                    )
                } > 0.0
                {
                    *sig |= 1 << bit;
                }
            }
        },
    );
    Some(signatures)
}

struct BandView<'a> {
    bands: Bands,
    _items: &'a [[Vec<c_int>; BAND_VALUES]; BAND_COUNT],
}

// Each bucket points into the borrowed, immutable arrays.
unsafe impl Sync for BandView<'_> {}

impl<'a> BandView<'a> {
    fn new(
        items: &'a [[Vec<c_int>; BAND_VALUES]; BAND_COUNT],
        slots: &[[usize; BAND_VALUES]; BAND_COUNT],
    ) -> Self {
        let bands = std::array::from_fn(|band| {
            std::array::from_fn(|value| {
                let items = &items[band][slots[band][value]];
                Bucket {
                    items: items.as_ptr(),
                    count: items.len() as c_int,
                    _capacity: items.capacity() as c_int,
                }
            })
        });
        Self {
            bands,
            _items: items,
        }
    }

    fn candidates(
        &self,
        sig: u64,
        source: c_int,
        seen: &mut Seen,
        out: &mut [MaybeUninit<c_int>; MAX_CANDIDATES],
    ) -> usize {
        // SAFETY: the bucket storage outlives the view, and the caller owns scratch.
        unsafe {
            mori_semantic_collect_candidates(&self.bands, sig, source, seen, out)
                as usize
        }
    }
}

type BandItems = [[Vec<c_int>; BAND_VALUES]; BAND_COUNT];
type BandSlots = [[usize; BAND_VALUES]; BAND_COUNT];

fn populate_bands(inputs: &[u64]) -> (BandItems, BandSlots) {
    // The C buckets were indexed by the low 16 hash bits of the band value.
    // There are only sixteen reachable values, but any hash collisions must share a bucket.
    let slots = std::array::from_fn(|band| {
        let hashes = std::array::from_fn::<_, BAND_VALUES, _>(|value| {
            // SAFETY: this hashes a native u32 value.
            unsafe { cbm_semantic_seed(value as u32, band as u64) as u16 }
        });
        std::array::from_fn(|value| {
            (0..value)
                .find(|&other| hashes[other] == hashes[value])
                .unwrap_or(value)
        })
    });
    let mut items: [[Vec<c_int>; BAND_VALUES]; BAND_COUNT] = Default::default();
    for (source, &signature) in inputs.iter().enumerate() {
        for band in 0..BAND_COUNT {
            let value =
                (signature >> (band * BAND_BITS)) as usize & (BAND_VALUES - 1);
            items[band][slots[band][value]].push(source as c_int);
        }
    }
    (items, slots)
}

fn collect_pairs(
    functions: &[Function<'_>],
    inputs: &[u64],
    (items, slots): &(BandItems, BandSlots),
    config: &Config,
    floor: f32,
    workers: c_int,
) -> Vec<Pair> {
    let bands = BandView::new(items, slots);
    let pending = AtomicUsize::new(0);
    let outputs: Vec<_> = (0..workers).map(|_| OnceLock::new()).collect();
    run_workers(workers, |worker| {
        let Some(mut seen) = Buffer::from_fn(1, |_| Seen {
            ids: [0; SEEN_CAPACITY],
            stamps: [0; SEEN_CAPACITY],
        }) else {
            return;
        };
        let mut pairs = Vec::new();
        let mut candidates = [MaybeUninit::uninit(); MAX_CANDIDATES];
        loop {
            let source = pending.fetch_add(1, Ordering::Relaxed);
            let Some(&signature) = inputs.get(source) else {
                break;
            };
            let left = &functions[source];
            let count = bands.candidates(
                signature,
                source as c_int,
                &mut seen[0],
                &mut candidates,
            );
            for (rank, target) in candidates[..count].iter().enumerate() {
                // SAFETY: the collector initialized this prefix with valid indices.
                let target = unsafe { target.assume_init() };
                let right = &functions[target as usize];
                if left.extension() != right.extension() {
                    continue;
                }
                // SAFETY: the C scorer only borrows the C-compatible function records.
                let score =
                    unsafe { cbm_sem_combined_score(left, right, config) };
                if score < floor {
                    continue;
                }
                pairs.push(Pair {
                    source_id: left.id,
                    target_id: right.id,
                    score,
                    same_file: left.path().is_some()
                        && left.path() == right.path(),
                    below: score < config.threshold,
                    i: source as c_int,
                    j: target,
                    c: rank as c_int,
                });
            }
        }
        let _ = outputs[worker].set(pairs);
    });

    let total = outputs.iter().filter_map(OnceLock::get).map(Vec::len).sum();
    let mut pairs = Vec::with_capacity(total);
    for mut worker in outputs.into_iter().filter_map(OnceLock::into_inner) {
        pairs.append(&mut worker);
    }
    pairs.sort_unstable_by_key(|pair| (pair.i, pair.c));
    pairs
}

fn emit(
    graph: &Graph,
    functions: &[Function<'_>],
    config: &Config,
    pairs: &[Pair],
) -> usize {
    if pairs.is_empty() {
        return 0;
    }
    let mut counts = vec![0; functions.len()];
    let mut order = vec![MaybeUninit::uninit(); pairs.len()];
    let mut admitted = vec![MaybeUninit::uninit(); pairs.len()];
    let pair_dump = Output::env(c"CBM_SEM_PAIR_DUMP");
    let signals = Output::env(c"CBM_SEM_PAIR_SIGNALS");
    // SAFETY: pairs use valid function indices and order/admitted have one slot per pair.
    unsafe {
        mori_semantic_admit_best_first(
            pairs.as_ptr(),
            pairs.len() as c_int,
            config.max_edges,
            counts.as_mut_ptr(),
            counts.len() as c_int,
            order.as_mut_ptr(),
            admitted.as_mut_ptr(),
        );
    }
    let mut count = 0;
    for (pair, admitted) in pairs.iter().zip(admitted) {
        // SAFETY: admission initializes every flag, including pairs below the threshold.
        let admitted = unsafe { admitted.assume_init() };
        if !pair.below
            && let Some(file) = &pair_dump
        {
            dump_pair(file, pair);
        }
        if let Some(file) = &signals {
            dump_signals(file, graph, functions, pair, admitted);
        }
        if admitted {
            let mut properties = [0; 512];
            // SAFETY: format writes within the provided buffer, and insert makes a copy.
            unsafe {
                cbm_semantic_edge_properties(
                    pair.score,
                    pair.same_file,
                    properties.as_mut_ptr(),
                    properties.len(),
                );
                cbm_gbuf_insert_edge(
                    graph.0,
                    pair.source_id,
                    pair.target_id,
                    c"SEMANTICALLY_RELATED".as_ptr(),
                    properties.as_ptr(),
                );
            }
            count += 1;
        }
    }
    count
}

pub(super) fn score(
    graph: &Graph,
    functions: &[Function<'_>],
    config: &Config,
    workers: c_int,
) -> usize {
    let start = profile_start();
    let Some(signatures) = signatures(functions, workers) else {
        return 0;
    };
    // Bucket population is included in the LSH phase in the C pass.
    let bands = populate_bands(&signatures);
    profile_end(c"5_lsh_build", start, functions.len());
    log_count(
        c"pass.semantic.lsh_built",
        c"functions",
        functions.len(),
        &[(c"bands", BAND_COUNT)],
    );
    mem_mark(c"5_lsh");
    let start = profile_start();
    super::diagnostics::dump_state(functions);
    let mut path = [0; 1024];
    let mut floor_value = [0; 64];
    let mut floor = config.threshold;
    if env_value(c"CBM_SEM_PAIR_SIGNALS", &mut path).is_some()
        && let Some(value) =
            env_value(c"CBM_SEM_PAIR_SIGNALS_FLOOR", &mut floor_value)
    {
        // SAFETY: the string is NUL-terminated; we do not use the end pointer.
        let value =
            unsafe { libc::strtof(value.as_ptr(), std::ptr::null_mut()) };
        if value > 0.0 && value < floor {
            floor = value;
        }
    }
    let pairs =
        collect_pairs(functions, &signatures, &bands, config, floor, workers);
    profile_end(c"6a_score_parallel", start, functions.len());
    let start = profile_start();
    let count = emit(graph, functions, config, &pairs);
    profile_end(c"6b_edge_merge_seq", start, count);
    mem_mark(c"6_score");
    count
}
