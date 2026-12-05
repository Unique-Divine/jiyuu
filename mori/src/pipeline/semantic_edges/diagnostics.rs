//! Preserve the semantic pass's optional TSV and checksum dumps.

use super::{
    docs::{Hit, Kind, Position},
    native::{
        Code, Corpus, Function, Graph, NodeRef, Signals, TokenPtr, cbm_fopen,
        cbm_sem_signal_values, env_value,
    },
};
use crate::semantic_admission::Pair;
use std::{
    ffi::{CStr, CString, c_char, c_int},
    mem::MaybeUninit,
    ptr::NonNull,
    sync::Mutex,
};

pub(super) struct Output(NonNull<libc::FILE>);

impl Output {
    pub fn open(path: &CStr) -> Option<Self> {
        // SAFETY: C copies the path as part of opening the stream.
        NonNull::new(unsafe { cbm_fopen(path.as_ptr(), c"w".as_ptr()) })
            .map(Self)
    }

    pub fn env(key: &CStr) -> Option<Self> {
        Self::open(env_value(key, &mut [0; 1024])?)
    }

    pub fn print(
        &self,
        format: &CStr,
        write: impl FnOnce(*mut libc::FILE, *const c_char),
    ) {
        write(self.0.as_ptr(), format.as_ptr());
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: this stream is exclusively owned and only closed here.
        unsafe { libc::fclose(self.0.as_ptr()) };
    }
}

pub(super) fn location(node: Option<NodeRef<'_>>) -> (&CStr, c_int, c_int) {
    node.map_or((c"?", 0, 0), |node| {
        (node.path().unwrap_or(c"?"), node.start(), node.end())
    })
}

pub(super) fn dump_pair(file: &Output, pair: &Pair) {
    unsafe {
        file.print(c"%d %d %.9g\n", |file, format| {
            libc::fprintf(file, format, pair.i, pair.j, f64::from(pair.score));
        });
    }
}

pub(super) fn dump_signals(
    file: &Output,
    graph: &Graph,
    functions: &[Function<'_>],
    pair: &Pair,
    admitted: bool,
) {
    let mut signals = MaybeUninit::<Signals>::uninit();
    let a = graph.node(pair.source_id);
    let b = graph.node(pair.target_id);
    let (ap, a_start, a_end) = location(a);
    let (bp, b_start, b_end) = location(b);
    // SAFETY: the native scorer initializes the output and each format argument matches C.
    unsafe {
        cbm_sem_signal_values(
            &functions[pair.i as usize],
            &functions[pair.j as usize],
            signals.as_mut_ptr(),
        );
        let s = signals.assume_init();
        file.print(c"%s\t%s\t%.6f\t%.6f\t%.6f\t%.6f\t%.6f\t%.6f\t%.6f\t%.6f\t%.4f\t%d\t%d\t%s:%d-%d\t%s:%d-%d\n", |file, format| {
            libc::fprintf(file, format,
                a.and_then(NodeRef::qn).unwrap_or(c"?").as_ptr(),
                b.and_then(NodeRef::qn).unwrap_or(c"?").as_ptr(),
                f64::from(pair.score), f64::from(s.tfidf), f64::from(s.ri), f64::from(s.minhash),
                f64::from(s.api), f64::from(s.types), f64::from(s.decorator), f64::from(s.profile),
                f64::from(s.proximity), c_int::from(pair.same_file), c_int::from(admitted),
                ap.as_ptr(), a_start, a_end, bp.as_ptr(), b_start, b_end,
            );
        });
    }
}

pub(super) fn doc_signal(
    out: &Output,
    section: NodeRef<'_>,
    target: NodeRef<'_>,
    hit: Hit,
    kind: Kind,
    pos: Position,
    home: &CStr,
) {
    let (sp, s_start, s_end) = location(Some(section));
    let (tp, t_start, t_end) = location(Some(target));
    let home = if home.is_empty() { c"." } else { home };
    unsafe {
        out.print(
            c"%s\t%s\t%.6f\t%d\t%d\t%s:%d-%d\t%s:%d-%d\t%d\t%.6f\t%s\t%s\t%s\n",
            |file, format| {
                libc::fprintf(
                    file,
                    format,
                    section.qn().unwrap_or(c"?").as_ptr(),
                    target.qn().unwrap_or(c"?").as_ptr(),
                    f64::from(hit.score),
                    hit.rank,
                    hit.shared,
                    sp.as_ptr(),
                    s_start,
                    s_end,
                    tp.as_ptr(),
                    t_start,
                    t_end,
                    hit.name_shared,
                    f64::from(hit.name_idf),
                    kind.name().as_ptr(),
                    pos.name().as_ptr(),
                    home.as_ptr(),
                );
            },
        );
    }
}

#[derive(Clone, Copy)]
struct Hash(u64);

impl Hash {
    const INITIAL: Self = Self(1469598103934665603);

    fn word(&mut self, val: u64) {
        self.0 = (self.0 ^ val).wrapping_mul(1099511628211);
    }

    fn bytes(&mut self, val: impl IntoIterator<Item = u8>) {
        for b in val {
            self.word(u64::from(b));
        }
    }

    fn floats(&mut self, val: &[f32]) {
        self.bytes(val.iter().flat_map(|v| v.to_ne_bytes()));
    }

    fn code(&mut self, code: &Code) {
        self.bytes(code.packed);
        self.bytes(code.scale.to_ne_bytes());
        self.bytes(code.offset.to_ne_bytes());
        self.bytes(code.sum.to_ne_bytes());
    }
}

// This digest was cumulative across pass invocations in the C implementation.
static TOKEN_HASH: Mutex<Hash> = Mutex::new(Hash::INITIAL);

pub(super) fn hash_tokens<'a>(documents: impl Iterator<Item = &'a [TokenPtr]>) {
    if env_value(c"CBM_SEM_STATE_DUMP", &mut [0; 1024]).is_none() {
        return;
    }
    let mut hash = TOKEN_HASH.lock().expect("semantic token hash");
    for tokens in documents {
        for token in tokens {
            // SAFETY: this document borrows live tokens from the worker pools.
            hash.bytes(
                unsafe { CStr::from_ptr(token.as_ptr()) }
                    .to_bytes()
                    .iter()
                    .copied(),
            );
            hash.word(0xff);
        }
        hash.word(0xfe);
    }
}

pub(super) fn dump_corpus(corpus: &Corpus) {
    let mut state_path = [0; 1024];
    let Some(path) = env_value(c"CBM_SEM_STATE_DUMP", &mut state_path) else {
        return;
    };
    let mut path = path.to_bytes().to_vec();
    path.extend_from_slice(b".corpus");
    if path.len() >= 1024 {
        return;
    }
    let path = CString::new(path).expect("the existing path is a C string");
    let (mut vectors, mut idfs) = (Hash::INITIAL, Hash::INITIAL);
    let n = corpus.count();
    for i in 0..n {
        if let Some(vector) = corpus.ri(i) {
            vectors.floats(vector);
        }
        idfs.word(u64::from(corpus.idf(i).to_bits()));
    }
    if let Some(out) = Output::open(&path) {
        let tokens = TOKEN_HASH.lock().expect("semantic token hash").0;
        unsafe {
            out.print(
                c"vec=%016llx idf=%016llx toks=%016llx tokens=%d\n",
                |file, format| {
                    libc::fprintf(file, format, vectors.0, idfs.0, tokens, n);
                },
            );
        }
    }
}

pub(super) fn dump_state(functions: &[Function<'_>]) {
    let mut path = [0; 1024];
    let Some(path) = env_value(c"CBM_SEM_STATE_DUMP", &mut path) else {
        return;
    };
    let (mut all, mut codes, mut tfidf) =
        (Hash::INITIAL, Hash::INITIAL, Hash::INITIAL);
    for f in functions {
        for code in [&f.ri, &f.api, &f.types, &f.decorators] {
            all.code(code);
            codes.code(code);
        }
        all.floats(&f.profile);
        if f.has_minhash {
            all.bytes(f.minhash.iter().flat_map(|v| v.to_ne_bytes()));
        }
        for (index, weight) in f.terms().iter() {
            for hash in [&mut all, &mut tfidf] {
                hash.word(index as u64);
                hash.word(u64::from(weight.to_bits()));
            }
        }
    }
    if let Some(out) = Output::open(path) {
        unsafe {
            out.print(
                c"all=%016llx codes=%016llx tfidf=%016llx n=%d\n",
                |file, format| {
                    libc::fprintf(
                        file,
                        format,
                        all.0,
                        codes.0,
                        tfidf.0,
                        functions.len() as c_int,
                    );
                },
            );
        }
    }
}
