//! Link config keys to symbols and manifest dependencies to importers.

use std::collections::HashMap;
use std::ffi::{CString, c_int, c_void};
use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering},
};

use crate::config_graph::{Graph, count_string, log_info, log_strategy};
use crate::configures::{
    basename, c_bytes, contains, extension, has_config_extension,
    normalize_config_key,
};
use crate::native_graph_buffer::Node;

struct Entry<'a> {
    id: i64,
    path: &'a [u8],
    name: &'a [u8],
    normalized: Vec<u8>,
    infra: bool,
}

fn sorted_nodes<'a>(nodes: impl Iterator<Item = &'a Node>) -> Vec<&'a Node> {
    let mut nodes: Vec<_> = nodes.collect();
    // Canonical order is independent of IDs assigned during worker merges.
    nodes.sort_unstable_by_key(|node| unsafe {
        (
            c_bytes(node.qualified_name).unwrap_or_default(),
            c_bytes(node.file_path).unwrap_or_default(),
            node.start_line,
            c_bytes(node.name).unwrap_or_default(),
        )
    });
    nodes
}

fn is_hcl(path: &[u8]) -> bool {
    matches!(extension(path), b".tf" | b".hcl" | b".tofu" | b".tfvars")
}

fn entry(node: &Node, config: bool) -> Option<Entry<'_>> {
    // Node strings remain live during the pass, including while it adds edges.
    let path = unsafe { c_bytes(node.file_path) }.unwrap_or_default();
    if has_config_extension(path) != config {
        return None;
    }
    let name = unsafe { c_bytes(node.name) }?;
    let match_name = if !config && is_hcl(path) {
        if unsafe { c_bytes(node.label) } != Some(b"Class") {
            return None;
        }
        name.strip_prefix(b"variable.")?
    } else {
        name
    };
    let mut normalized = [0; 256];
    let (words, len) = normalize_config_key(match_name, &mut normalized);
    let normalized = &normalized[..len];
    if config {
        // A trailing separator at the byte limit does not make another word.
        let text = normalized.strip_suffix(b"_").unwrap_or(normalized);
        if words < 2 || text.split(|&b| b == b'_').any(|word| word.len() < 3) {
            return None;
        }
    } else if words == 0 || len == 0 {
        return None;
    }
    let infra = matches!(
        extension(basename(path)),
        b".yaml"
            | b".yml"
            | b".json"
            | b".tf"
            | b".hcl"
            | b".tofu"
            | b".tfvars"
            | b".toml"
            | b".ini"
            | b".cfg"
            | b".conf"
    );
    Some(Entry {
        id: node.id,
        path,
        name,
        normalized: normalized.to_vec(),
        infra,
    })
}

fn component(path: &[u8]) -> &[u8] {
    let dir = parent(path);
    if matches!(
        basename(dir),
        b"config" | b"configs" | b"conf" | b"settings" | b"etc"
    ) {
        parent(dir)
    } else {
        dir
    }
}

fn parent(path: &[u8]) -> &[u8] {
    path.iter()
        .rposition(|&b| b == b'/')
        .map_or(b"", |slash| &path[..slash])
}

fn in_component(component: &[u8], path: &[u8]) -> bool {
    component.is_empty()
        || path
            .strip_prefix(component)
            .is_some_and(|rest| rest.starts_with(b"/"))
}

const TRIGRAM: usize = 3;

#[derive(Default)]
struct Indexes<'a> {
    exact: HashMap<&'a [u8], Vec<usize>>,
    trigrams: HashMap<&'a [u8], Vec<usize>>,
}

impl<'a> Indexes<'a> {
    fn new(code: &'a [Entry<'_>]) -> Self {
        let mut index = Self::default();
        for (position, symbol) in code.iter().enumerate() {
            index
                .exact
                .entry(&symbol.normalized)
                .or_default()
                .push(position);
            if symbol.infra {
                continue;
            }
            for trigram in symbol.normalized.windows(TRIGRAM) {
                let posting = index.trigrams.entry(trigram).or_default();
                if posting.last() != Some(&position) {
                    posting.push(position);
                }
            }
        }
        index
    }

    fn rarest_posting(&self, key: &[u8]) -> Option<&[usize]> {
        let mut rarest: Option<&[usize]> = None;
        for trigram in key.windows(TRIGRAM) {
            let posting = self.trigrams.get(trigram)?;
            if rarest.is_none_or(|best| posting.len() < best.len()) {
                rarest = Some(posting);
            }
        }
        rarest
    }
}

fn match_row(
    config: &Entry<'_>,
    code: &[Entry<'_>],
    indexes: &Indexes<'_>,
) -> Vec<(i64, &'static [u8])> {
    let mut exact = indexes
        .exact
        .get(config.normalized.as_slice())
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .peekable();
    let mut substring = if config.infra {
        &[]
    } else {
        indexes
            .rarest_posting(&config.normalized)
            .unwrap_or_default()
    }
    .iter()
    .peekable();
    let component = component(config.path);
    let mut matches = Vec::new();
    // Merge the two postings in symbol order. Exact candidates also occur
    // in the substring posting, where the strict length check skips them.
    while exact.peek().is_some() || substring.peek().is_some() {
        if exact.peek().is_some_and(|left| {
            substring.peek().is_none_or(|right| left <= right)
        }) {
            let symbol =
                &code[*exact.next().expect("exact posting has a candidate")];
            if !(config.infra || symbol.infra)
                || in_component(component, symbol.path)
            {
                matches.push((symbol.id, &b"0.85"[..]));
            }
        } else {
            let symbol = &code
                [*substring.next().expect("substring posting has a candidate")];
            if symbol.normalized.len() > config.normalized.len()
                && contains(&symbol.normalized, &config.normalized)
            {
                matches.push((symbol.id, &b"0.75"[..]));
            }
        }
    }
    matches
}

type MatchRow = Vec<(i64, &'static [u8])>;

struct MatchJob<'a> {
    config: &'a [Entry<'a>],
    code: &'a [Entry<'a>],
    indexes: Indexes<'a>,
    rows: &'a [OnceLock<MatchRow>],
    next: AtomicUsize,
}

#[repr(C)]
struct ParallelOptions {
    max_workers: c_int,
    force_pthreads: bool,
}

unsafe extern "C" {
    fn cbm_default_worker_count(initial: bool) -> c_int;
    fn cbm_parallel_for(
        count: c_int,
        worker: unsafe extern "C" fn(c_int, *mut c_void),
        data: *mut c_void,
        options: ParallelOptions,
    );
}

unsafe extern "C" fn match_worker(_index: c_int, data: *mut c_void) {
    // The dispatch borrows the job until every callback has returned. The
    // counter assigns one worker to each row.
    let job = unsafe { &*data.cast::<MatchJob<'_>>() };
    loop {
        let row = job.next.fetch_add(1, Ordering::Relaxed);
        let Some(config) = job.config.get(row) else {
            return;
        };
        job.rows[row].get_or_init(|| match_row(config, job.code, &job.indexes));
    }
}

fn key_symbols(graph: &Graph) -> c_int {
    let config: Vec<_> = sorted_nodes(graph.nodes(c"Variable"))
        .into_iter()
        .filter_map(|node| entry(node, true))
        .collect();
    if config.is_empty() {
        return 0;
    }
    let code: Vec<_> = [c"Function", c"Variable", c"Class", c"Struct"]
        .into_iter()
        .flat_map(|label| sorted_nodes(graph.nodes(label)))
        .filter_map(|node| entry(node, false))
        .collect();
    let rows: Vec<_> = (0..config.len()).map(|_| OnceLock::new()).collect();
    let job = MatchJob {
        config: &config,
        code: &code,
        indexes: Indexes::new(&code),
        rows: &rows,
        next: AtomicUsize::new(0),
    };
    unsafe {
        let workers = cbm_default_worker_count(false);
        cbm_parallel_for(
            workers,
            match_worker,
            std::ptr::from_ref(&job).cast_mut().cast(),
            ParallelOptions {
                max_workers: workers,
                force_pthreads: false,
            },
        );
    }

    let mut count = 0;
    for (config, row) in config.iter().zip(rows) {
        for (symbol, confidence) in row.into_inner().into_iter().flatten() {
            let props = properties(
                b"key_symbol",
                confidence,
                b"config_key",
                config.name,
            );
            // This pass holds no CONFIGURES edge references.
            unsafe { graph.insert_configures(symbol, config.id, &props) };
            count += 1;
        }
    }
    count
}

const DEP_SECTIONS: [&[u8]; 5] = [
    b"dependencies",
    b"devdependencies",
    b"peerdependencies",
    b"dev-dependencies",
    b"build-dependencies",
];

fn is_manifest_dep(node: &Node) -> bool {
    let path = unsafe { c_bytes(node.file_path) }.unwrap_or_default();
    let name = basename(path);
    if !matches!(
        name,
        b"Cargo.toml"
            | b"package.json"
            | b"go.mod"
            | b"requirements.txt"
            | b"Gemfile"
            | b"build.gradle"
            | b"pom.xml"
            | b"composer.json"
    ) {
        return false;
    }
    let Some(qn) = (unsafe { c_bytes(node.qualified_name) }) else {
        return false;
    };
    if DEP_SECTIONS.iter().any(|section| {
        qn.windows(section.len())
            .any(|part| part.eq_ignore_ascii_case(section))
    }) {
        return true;
    }
    name == b"Cargo.toml"
        && qn[..qn.len().min(511)].split(|&b| b == b'.').any(|part| {
            let part = &part[..part.len().min(127)];
            DEP_SECTIONS
                .iter()
                .any(|section| part.eq_ignore_ascii_case(section))
        })
}

fn dependency_imports(graph: &Graph) -> c_int {
    // Unlike key matching, this strategy keeps graph order and caps the
    // number of dependency variables considered.
    let deps: Vec<_> = graph
        .nodes(c"Variable")
        .filter(|node| is_manifest_dep(node))
        .take(2048)
        .collect();
    if deps.is_empty() {
        return 0;
    }
    let imports: Vec<_> = graph
        .edges(c"IMPORTS")
        .filter_map(|edge| {
            let target = graph.node(edge.target_id)?;
            let source = graph.node(edge.source_id)?;
            let name = unsafe { c_bytes(target.name) }.unwrap_or_default();
            let qn = unsafe { c_bytes(target.qualified_name) }
                .map(|qn| qn[..qn.len().min(511)].to_ascii_lowercase());
            Some((
                source.id,
                name[..name.len().min(255)].to_ascii_lowercase(),
                qn,
            ))
        })
        .collect();

    let mut count = 0;
    for dep in deps {
        let name = unsafe { c_bytes(dep.name) }.unwrap_or_default();
        let name = &name[..name.len().min(255)];
        let lower = name.to_ascii_lowercase();
        for (source, target, qn) in &imports {
            let confidence = if *target == lower {
                &b"0.95"[..]
            } else if qn.as_deref().is_some_and(|qn| contains(qn, &lower)) {
                &b"0.80"[..]
            } else {
                continue;
            };
            let props =
                properties(b"dependency_import", confidence, b"dep_name", name);
            // The graph deduplicates inserts. C counts attempts here.
            unsafe { graph.insert_configures(*source, dep.id, &props) };
            count += 1;
        }
    }
    count
}

fn properties(
    strategy: &[u8],
    confidence: &[u8],
    key: &[u8],
    value: &[u8],
) -> CString {
    // Match snprintf's 512-byte buffer and verbatim interpolation.
    let mut props = [
        &br#"{"strategy":""#[..],
        strategy,
        br#"","confidence":"#,
        confidence,
        br#",""#,
        key,
        br#"":""#,
    ]
    .concat();
    let len = value.len().min(511 - props.len());
    props.extend_from_slice(&value[..len]);
    props.extend_from_slice(br#""}"#);
    props.truncate(511);
    CString::new(props).expect("graph strings have no embedded NUL")
}

/// # Safety
/// `graph` is a live graph buffer exclusively available to this pass.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_pipeline_pass_configlink(graph: *mut c_void) -> c_int {
    let graph = unsafe { Graph::new(graph) };
    let has_config = [c"Variable", c"Module"].into_iter().any(|label| {
        graph.nodes(label).any(|node| {
            unsafe { c_bytes(node.file_path) }.is_some_and(has_config_extension)
        })
    });
    if !has_config {
        log_info(c"configlinker.skip", c"reason", c"no_config_files");
        return 0;
    }

    let keys = key_symbols(&graph);
    log_strategy(c"key_symbol", keys);
    let deps = dependency_imports(&graph);
    log_strategy(c"dep_import", deps);
    // File references are handled during resolution.
    log_strategy(c"file_ref", 0);
    let total = keys + deps;
    log_info(c"configlinker.done", c"total", &count_string(total));
    total
}
