//! Link a container's environment variable setters to readers in its image.
//!
//! Each run writes the complete join. Incremental repair provides the image
//! sets, image references, and readers from unchanged files alongside the
//! live graph. The caller replaces the stored join edges after the pass.

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::ffi::{CStr, CString, c_char, c_int, c_void};

use crate::config_graph::{Graph, count_string, log_info};
use crate::configures::{c_bytes, contains};
use crate::pkgmap::json::Document;
use crate::test_edges::is_test_path;

fn class(mut pattern: &[u8], byte: u8) -> Option<&[u8]> {
    let negated = matches!(pattern.first(), Some(b'^' | b'!'));
    pattern = &pattern[usize::from(negated)..];
    let mut hit = false;
    let mut first = true;
    let byte = byte as c_char;
    while let Some(&head) = pattern.first() {
        if !first && head == b']' {
            return (hit != negated).then_some(&pattern[1..]);
        }
        let (low, rest) = class_byte(pattern)?;
        let (high, rest) = if matches!(rest, [b'-', end, ..] if *end != b']') {
            class_byte(&rest[1..])?
        } else {
            (low, rest)
        };
        hit |= (low..=high).contains(&byte);
        first = false;
        pattern = rest;
    }
    None
}

fn class_byte(pattern: &[u8]) -> Option<(c_char, &[u8])> {
    let (head, rest) = match pattern {
        [b'\\', escaped, rest @ ..] => (escaped, rest),
        [head, rest @ ..] => (head, rest),
        [] => return None,
    };
    Some((*head as c_char, rest))
}

/// Docker patterns match bytes. A globstar followed by slash only advances
/// over full segments. A single star can never consume a slash.
fn matches_path(mut pattern: &[u8], mut path: &[u8]) -> bool {
    while let Some((&head, rest)) = pattern.split_first() {
        if let Some(globstar) = pattern.strip_prefix(b"**") {
            if let Some(segments) = globstar.strip_prefix(b"/") {
                return matches_path(segments, path)
                    || path.iter().enumerate().any(|(i, &b)| {
                        b == b'/' && matches_path(segments, &path[i + 1..])
                    });
            }
            return (0..=path.len()).any(|i| matches_path(globstar, &path[i..]));
        }
        if head == b'*' {
            let end = path.iter().position(|&b| b == b'/').unwrap_or(path.len());
            return (0..=end).any(|i| matches_path(rest, &path[i..]));
        }
        let Some((&byte, tail)) = path.split_first() else {
            return false;
        };
        if byte == b'/' && matches!(head, b'?' | b'[') {
            return false;
        }
        if head == b'[' {
            let Some(after_class) = class(rest, byte) else {
                return false;
            };
            pattern = after_class;
        } else {
            let (literal, after_literal) = match (head, rest) {
                (b'\\', [literal, rest @ ..]) => (*literal, rest),
                _ => (head, rest),
            };
            if literal != b'?' && literal != byte {
                return false;
            }
            pattern = after_literal;
        }
        path = tail;
    }
    path.is_empty()
}

const PATH_CAP: usize = 4096;

fn matches_path_or_parent(pattern: &[u8], path: &[u8]) -> bool {
    matches_path(pattern, path)
        || path
            .iter()
            .enumerate()
            .take(PATH_CAP)
            .any(|(i, &b)| b == b'/' && matches_path(pattern, &path[..i]))
}

struct ImageSet<'a> {
    dockerfile: &'a [u8],
    files: Vec<Vec<u8>>,
    ignore: Vec<Vec<u8>>,
}

impl<'a> ImageSet<'a> {
    fn parse(dockerfile: &'a [u8], props: &[u8]) -> Option<Self> {
        if !contains(props, br#""image_files""#) {
            return None;
        }
        let doc = Document::read(props)?;
        let root = doc.root();
        let strings = |key: &CStr| {
            root.get(key)
                .array()
                .into_iter()
                .flatten()
                .filter_map(|item| item.string().map(<[u8]>::to_vec))
                .collect::<Vec<_>>()
        };
        let files = strings(c"image_files");
        if files.is_empty() {
            return None;
        }
        Some(Self {
            dockerfile,
            files,
            ignore: strings(c"image_ignore"),
        })
    }

    fn copies(&self, path: &[u8]) -> bool {
        self.files.iter().any(|pattern| {
            if pattern.iter().any(|b| matches!(b, b'*' | b'?' | b'[')) {
                return matches_path_or_parent(pattern, path);
            }
            pattern.is_empty()
                || path.strip_prefix(pattern.as_slice()).is_some_and(|suffix| {
                    suffix.is_empty() || suffix.starts_with(b"/")
                })
        })
    }

    fn includes(&self, path: &[u8]) -> bool {
        if !self.copies(path) {
            return false;
        }
        let mut ignored = false;
        for pattern in &self.ignore {
            let exception = pattern.strip_prefix(b"!");
            if matches_path_or_parent(exception.unwrap_or(pattern), path) {
                ignored = exception.is_none();
            }
        }
        !ignored
    }
}

struct Reader<'a> {
    id: i64,
    file: &'a [u8],
}

struct Image<'a> {
    id: i64,
    container: Option<&'a [u8]>,
}

#[derive(Default)]
struct Join<'a> {
    sets: HashMap<i64, ImageSet<'a>>,
    image_build: HashMap<i64, Option<i64>>,
    owner_build: HashMap<i64, Option<i64>>,
    readers: HashMap<&'a [u8], Vec<Reader<'a>>>,
    images: HashMap<i64, Vec<Image<'a>>>,
}

impl<'a> Join<'a> {
    fn add_set(
        &mut self,
        id: i64,
        file: Option<&'a [u8]>,
        props: Option<&[u8]>,
    ) {
        if let Entry::Vacant(entry) = self.sets.entry(id)
            && let Some(set) = props.and_then(|props| {
                ImageSet::parse(file.unwrap_or_default(), props)
            })
        {
            entry.insert(set);
        }
    }

    fn add_image(&mut self, owner: i64, id: i64, props: Option<&'a [u8]>) {
        let prefix = br#""container":""#;
        let container = props.and_then(|props| {
            let start = props
                .windows(prefix.len())
                .position(|word| word == prefix)?
                + prefix.len();
            let tail = &props[start..];
            let end = tail.iter().position(|&b| b == b'"')?;
            Some(&tail[..end])
        });
        self.images
            .entry(owner)
            .or_default()
            .push(Image { id, container });
    }

    fn add_reader(
        &mut self,
        id: i64,
        key: Option<&'a [u8]>,
        file: Option<&'a [u8]>,
    ) {
        if let (Some(key), Some(file)) = (key, file)
            && !file.is_empty()
            && !is_test_path(file)
        {
            self.readers
                .entry(key)
                .or_default()
                .push(Reader { id, file });
        }
    }

    fn index_graph(&mut self, graph: &'a Graph) {
        for node in graph.nodes(c"Module") {
            unsafe {
                self.add_set(
                    node.id,
                    c_bytes(node.file_path),
                    c_bytes(node.properties_json),
                );
            }
        }
        for edge in graph.edges(c"USAGE") {
            if let Some(props) = unsafe { c_bytes(edge.properties_json) }
                && contains(props, br#""ref":"image""#)
            {
                self.add_image(edge.source_id, edge.target_id, Some(props));
            }
        }
        for edge in graph.edges(c"CONFIGURES") {
            if unsafe { c_bytes(edge.properties_json) }.is_some_and(|props| {
                contains(props, br#""strategy":"env_access""#)
            }) && let (Some(source), Some(env)) =
                (graph.node(edge.source_id), graph.node(edge.target_id))
            {
                unsafe {
                    self.add_reader(
                        source.id,
                        c_bytes(env.name),
                        c_bytes(source.file_path),
                    );
                }
            }
        }
        for edge in graph.edges(c"DEPENDS_ON") {
            if !unsafe { c_bytes(edge.properties_json) }
                .is_some_and(|props| contains(props, br#""via":"build""#))
            {
                continue;
            }
            let Some(owner) = graph.node(edge.source_id) else {
                continue;
            };
            let builds = match unsafe { c_bytes(owner.label) } {
                Some(b"Image") => &mut self.image_build,
                Some(b"Resource") => &mut self.owner_build,
                _ => continue,
            };
            builds
                .entry(owner.id)
                .and_modify(|previous| {
                    if *previous != Some(edge.target_id) {
                        *previous = None;
                    }
                })
                .or_insert(Some(edge.target_id));
        }
    }

    fn index_base(
        &mut self,
        sets: &'a [SetRow],
        images: &'a [ImageRow],
        readers: &'a [ReaderRow],
    ) {
        for set in sets {
            unsafe {
                self.add_set(set.node, c_bytes(set.path), c_bytes(set.props));
            }
        }
        for image in images {
            unsafe {
                self.add_image(image.owner, image.image, c_bytes(image.props));
            }
        }
        for reader in readers {
            unsafe {
                self.add_reader(
                    reader.reader,
                    c_bytes(reader.key),
                    c_bytes(reader.file),
                );
            }
        }
    }

    fn write_edges(&self, graph: &Graph) -> c_int {
        if self.sets.is_empty() {
            return 0;
        }
        let mut done = HashSet::new();
        let mut count = 0;
        for setter in graph.nodes(c"EnvVar") {
            let Some(qn) = (unsafe { c_bytes(setter.qualified_name) }) else {
                continue;
            };
            let Some(mark) = qn.windows(5).position(|part| part == b"#env/")
            else {
                continue;
            };
            let scope = &qn[mark + 5..];
            let Some(slash) = scope.iter().rposition(|&b| b == b'/') else {
                continue;
            };
            let (container, key) = (&scope[..slash], &scope[slash + 1..]);
            let Some(readers) =
                self.readers.get(key).filter(|_| !key.is_empty())
            else {
                continue;
            };
            let owner_qn = CString::new(&qn[..mark])
                .expect("graph strings have no embedded NUL");
            let Some(owner) = graph.node_by_qn(&owner_qn) else {
                continue;
            };

            let mut join = |dockerfile| {
                let Some(set) = self.sets.get(&dockerfile) else {
                    return;
                };
                for reader in readers {
                    if setter.id == reader.id
                        || !set.includes(reader.file)
                        || !done.insert((setter.id, reader.id))
                    {
                        continue;
                    }
                    let props = reader_properties(set.dockerfile);
                    // The CONFIGURES input scan is finished. The join only
                    // borrows nodes, USAGE properties and base rows here.
                    if unsafe {
                        graph.insert_configures(setter.id, reader.id, &props)
                    } > 0
                    {
                        count += 1;
                    }
                }
            };

            if self.sets.contains_key(&owner.id) {
                join(owner.id);
            } else if let Some(own) = self.owner_build.get(&owner.id) {
                if let Some(dockerfile) = own {
                    join(*dockerfile);
                }
            } else if let Some(images) = self.images.get(&owner.id) {
                for image in images {
                    if image.container.is_none_or(|name| name == container)
                        && let Some(Some(dockerfile)) =
                            self.image_build.get(&image.id)
                    {
                        join(*dockerfile);
                    }
                }
            }
        }
        count
    }
}

unsafe extern "C" {
    fn cbm_json_escape(
        output: *mut c_char,
        size: c_int,
        input: *const c_char,
    ) -> c_int;
}

fn reader_properties(dockerfile: &[u8]) -> CString {
    let dockerfile =
        CString::new(dockerfile).expect("graph paths have no embedded NUL");
    let mut escaped = [0u8; PATH_CAP];
    let len = unsafe {
        cbm_json_escape(
            escaped.as_mut_ptr().cast(),
            PATH_CAP as c_int,
            dockerfile.as_ptr(),
        )
    };
    let props = [
        &br#"{"strategy":"env_read","dockerfile":""#[..],
        &escaped[..len as usize],
        br#""}"#,
    ]
    .concat();
    CString::new(props).expect("JSON escape output has no embedded NUL")
}

// Keep these rows in sync with pipeline_internal.h. C owns the arena and
// passes only the arrays that the join uses.
#[repr(C)]
pub(crate) struct SetRow {
    pub(crate) node: i64,
    pub(crate) path: *const c_char,
    pub(crate) props: *const c_char,
}

#[repr(C)]
pub(crate) struct ImageRow {
    pub(crate) owner: i64,
    pub(crate) image: i64,
    pub(crate) props: *const c_char,
}

#[repr(C)]
pub(crate) struct ReaderRow {
    pub(crate) reader: i64,
    pub(crate) file: *const c_char,
    pub(crate) key: *const c_char,
}

/// # Safety
/// A positive count and non-null pointer describe that many live rows.
unsafe fn rows<'a, T>(ptr: *const T, count: c_int) -> &'a [T] {
    if ptr.is_null() || count <= 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, count as usize) }
    }
}

/// # Safety
/// C keeps the graph exclusively available and the borrowed base rows and
/// their strings live until this pass returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_pipeline_env_join(
    graph: *mut c_void,
    sets: *const SetRow,
    set_count: c_int,
    images: *const ImageRow,
    image_count: c_int,
    readers: *const ReaderRow,
    reader_count: c_int,
) -> c_int {
    let graph = unsafe { Graph::new(graph) };
    let mut join = Join::default();
    join.index_graph(&graph);
    unsafe {
        join.index_base(
            rows(sets, set_count),
            rows(images, image_count),
            rows(readers, reader_count),
        );
    }
    let edges = join.write_edges(&graph);
    if edges > 0 {
        log_info(c"pass.envjoin.edges", c"edges", &count_string(edges));
    }
    edges
}

/// Whether the image files in `props` include `path`.
pub(crate) fn props_hold(props: &[u8], path: &[u8]) -> bool {
    ImageSet::parse(b"", props).is_some_and(|set| set.copies(path))
}

/// # Safety
/// Both inputs are null or NUL-terminated.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_envjoin_props_hold(
    props: *const c_char,
    path: *const c_char,
) -> bool {
    let (Some(props), Some(path)) =
        (unsafe { c_bytes(props) }, unsafe { c_bytes(path) })
    else {
        return false;
    };
    props_hold(props, path)
}
