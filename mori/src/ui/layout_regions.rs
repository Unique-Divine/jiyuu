//! The coarsest graph level: one body per region instead of one per node.
//!
//! A region is a set of files. Leiden communities over the call graph vote per
//! file and the largest become regions. Remaining files group by folder, and
//! the rest go to "misc". The last result is cached by project and index time.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_int};
use std::sync::{Mutex, PoisonError};

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::leiden;
use crate::ui_layout::{
    self as layout, Body, Layout, NODE_COLUMNS, NodeRow, Raw, read_rows, text,
    to_json,
};

/// Above this many callables, regions come from folders only.
const LEIDEN_NODE_CAP: usize = 200_000;
const MAX_LEIDEN_REGIONS: usize = 24;
const MAX_REGIONS: usize = 40;
const MIN_COMMUNITY_FILES: usize = 2;
const MIN_FOLDER_FILES: usize = 3;
const TOP_NODES: usize = 5;
/// Most copies of one region pair in the layout's edge list.
const MAX_EDGE_PULL: u32 = 6;
const SEED_RADIUS: f32 = 600.0;
const GOLDEN_ANGLE: f32 = 2.399_963_2;
const FILES_PER_QUERY: usize = 200;
const DEFAULT_SCOPE_NODES: usize = 5000;
const MISC: &[u8] = b"misc";

// ── Files ────────────────────────────────────────────────────────

/// File paths in order of first sight, each with its region.
#[derive(Default)]
struct Files {
    index: HashMap<CString, usize>,
    paths: Vec<CString>,
    regions: Vec<Option<usize>>,
}

impl Files {
    fn intern(&mut self, path: CString) -> usize {
        *self.index.entry(path).or_insert_with_key(|path| {
            self.paths.push(path.clone());
            self.regions.push(None);
            self.paths.len() - 1
        })
    }

    /// Files without a region, by folder in order of first sight.
    fn unassigned_folders(&self) -> Vec<(&[u8], Vec<usize>)> {
        group_by_folder(
            (0..self.paths.len()).filter(|&file| self.regions[file].is_none()),
            &self.paths,
        )
    }
}

fn group_by_folder(
    files: impl Iterator<Item = usize>,
    paths: &[CString],
) -> Vec<(&[u8], Vec<usize>)> {
    let mut slots = HashMap::new();
    let mut folders: Vec<(&[u8], Vec<usize>)> = Vec::new();
    for file in files {
        let key = folder_key(paths[file].to_bytes());
        let slot = *slots.entry(key).or_insert_with(|| {
            folders.push((key, Vec::new()));
            folders.len() - 1
        });
        folders[slot].1.push(file);
    }
    folders
}

/// The first two path components, one for a top-level directory, or "." for
/// files at the root. At most 255 bytes.
fn folder_key(path: &[u8]) -> &[u8] {
    let mut slashes = path
        .iter()
        .enumerate()
        .filter(|&(_, &byte)| byte == b'/')
        .map(|(index, _)| index);
    let Some(first) = slashes.next() else {
        return b".";
    };
    &path[..slashes.next().unwrap_or(first).min(255)]
}

// ── Region build ─────────────────────────────────────────────────

struct Region {
    name: Vec<u8>,
    why: Vec<u8>,
    is_folder: bool,
    files: usize,
    members: i64,
    internal_edges: i64,
    boundary_edges: i64,
    top_nodes: Vec<CString>,
}

impl Region {
    fn new(name: &[u8], why: Vec<u8>, files: usize) -> Self {
        Self {
            name: name.to_vec(),
            why,
            is_folder: false,
            files,
            members: 0,
            internal_edges: 0,
            boundary_edges: 0,
            top_nodes: Vec::new(),
        }
    }
}

struct Callable {
    id: i64,
    name: Option<CString>,
    file: usize,
    degree: usize,
}

struct Build {
    files: Files,
    regions: Vec<Region>,
    /// Edge counts from region to region, row by source.
    weights: Vec<i64>,
    total_nodes: i64,
    unmapped_nodes: i64,
    method: &'static str,
}

/// Mirrors `CBM_SQL_CALLABLE_OR_TYPE_LABELS` in foundation/constants.h.
const CALLABLES: &str = "
    SELECT id, name, file_path FROM nodes WHERE project = ?1 AND label IN
    ('Function','Method','Class','Struct','Interface','Enum','Type','Trait')
    AND file_path IS NOT NULL ORDER BY id LIMIT ?2";

fn callables(
    db: &Connection,
    project: &CStr,
    files: &mut Files,
) -> rusqlite::Result<Vec<Callable>> {
    let mut statement = db.prepare(CALLABLES)?;
    let limit = LEIDEN_NODE_CAP as i64 + 1;
    let rows =
        read_rows(statement.query(params![Raw(project), limit])?, |row| {
            Ok((row.get(0)?, text(row, 1), text(row, 2)))
        });
    Ok(rows
        .into_iter()
        .filter_map(|(id, name, path)| {
            let path = path.filter(|path| !path.is_empty())?;
            Some(Callable {
                id,
                name,
                file: files.intern(path),
                degree: 0,
            })
        })
        .collect())
}

/// The community of each callable over CALLS edges. Also counts degrees.
fn communities(
    db: &Connection,
    project: &CStr,
    callables: &mut [Callable],
) -> Vec<usize> {
    let ids: Vec<i64> = callables.iter().map(|callable| callable.id).collect();
    let index: HashMap<i64, usize> = ids
        .iter()
        .enumerate()
        .map(|(index, &id)| (id, index))
        .collect();
    let calls = db
        .prepare(
            "SELECT source_id, target_id FROM edges
             WHERE project = ?1 AND type = 'CALLS'",
        )
        .and_then(|mut statement| {
            Ok(read_rows(statement.query([Raw(project)])?, |row| {
                Ok((row.get(0)?, row.get(1)?))
            }))
        })
        .unwrap_or_default();
    let mut edges = Vec::new();
    for (source, target) in calls {
        if let (Some(&from), Some(&to)) =
            (index.get(&source), index.get(&target))
            && from != to
        {
            callables[from].degree += 1;
            callables[to].degree += 1;
            edges.push(leiden::Edge { source, target });
        }
    }
    // Without a partition every callable is its own community.
    leiden::partition(&ids, &edges, 1.0)
        .unwrap_or_else(|| (0..ids.len()).collect())
}

/// The files each community wins by majority. Ties go to the lower community.
fn files_by_community(
    callables: &[Callable],
    communities: &[usize],
) -> Vec<Vec<usize>> {
    let count = communities.iter().max().map_or(0, |last| last + 1);
    let mut won = vec![Vec::new(); count];
    let mut votes: Vec<(usize, usize)> = callables
        .iter()
        .zip(communities)
        .map(|(callable, &community)| (callable.file, community))
        .collect();
    votes.sort_unstable();
    for file_votes in votes.chunk_by(|a, b| a.0 == b.0) {
        let (mut winner, mut most) = (0, 0);
        for run in file_votes.chunk_by(|a, b| a == b) {
            if run.len() > most {
                (winner, most) = (run[0].1, run.len());
            }
        }
        won[winner].push(file_votes[0].0);
    }
    won
}

fn community_region(files: &[usize], paths: &[CString]) -> Region {
    // The folder that first reaches the highest count names the region.
    let mut counts = HashMap::new();
    let (mut name, mut most): (&[u8], usize) = (b"(cross-cutting)", 0);
    for &file in files {
        let key = folder_key(paths[file].to_bytes());
        let count = counts.entry(key).or_insert(0);
        *count += 1;
        if *count > most {
            (name, most) = (key, *count);
        }
    }
    let mut why = format!(
        "call community: {} files, {}% under ",
        files.len(),
        most * 100 / files.len()
    )
    .into_bytes();
    why.extend_from_slice(name);
    Region::new(name, why, files.len())
}

/// Largest groups first. The sort is stable, so ties keep their order.
fn largest_first<T>(groups: &mut [T], files: impl Fn(&T) -> usize) {
    groups.sort_by_key(|group| std::cmp::Reverse(files(group)));
}

/// Assign a region to every file that holds a callable.
fn assign_regions(db: &Connection, project: &CStr) -> rusqlite::Result<Build> {
    let mut files = Files::default();
    let mut callables = callables(db, project, &mut files)?;
    let mut regions = Vec::new();

    let use_leiden = (1..=LEIDEN_NODE_CAP).contains(&callables.len());
    if use_leiden {
        let communities = communities(db, project, &mut callables);
        let mut won = files_by_community(&callables, &communities);
        largest_first(&mut won, Vec::len);
        for members in won
            .iter()
            .take(MAX_LEIDEN_REGIONS)
            .take_while(|members| members.len() >= MIN_COMMUNITY_FILES)
        {
            for &file in members {
                files.regions[file] = Some(regions.len());
            }
            regions.push(community_region(members, &files.paths));
        }
    }

    let mut folders = files.unassigned_folders();
    largest_first(&mut folders, |(_, members)| members.len());
    let mut assigned = Vec::new();
    for (key, members) in folders
        .into_iter()
        .take_while(|(_, members)| members.len() >= MIN_FOLDER_FILES)
        .take(MAX_REGIONS - 1 - regions.len())
    {
        let why = b"folder group (not explained by a kept call community)";
        let mut region = Region::new(key, why.to_vec(), members.len());
        region.is_folder = true;
        assigned.extend(members.into_iter().map(|file| (file, regions.len())));
        regions.push(region);
    }
    for (file, region) in assigned {
        files.regions[file] = Some(region);
    }

    let misc = regions.len();
    let mut misc_files = 0;
    for region in files.regions.iter_mut().filter(|region| region.is_none()) {
        *region = Some(misc);
        misc_files += 1;
    }
    if misc_files > 0 {
        let why = b"files outside every kept community and folder group";
        regions.push(Region::new(MISC, why.to_vec(), misc_files));
    }

    // Stable, so equal degrees keep id order.
    callables.sort_by_key(|callable| std::cmp::Reverse(callable.degree));
    let mut taken = vec![0; regions.len()];
    for callable in callables {
        let Some(region) = files.regions[callable.file] else {
            continue;
        };
        if taken[region] < TOP_NODES {
            taken[region] += 1;
            regions[region].top_nodes.extend(callable.name);
        }
    }

    Ok(Build {
        files,
        weights: vec![0; regions.len() * regions.len()],
        regions,
        total_nodes: 0,
        unmapped_nodes: 0,
        method: if use_leiden {
            "leiden+folders"
        } else {
            "folders"
        },
    })
}

impl Build {
    fn new(db: &Connection, project: &CStr) -> rusqlite::Result<Self> {
        let mut build = assign_regions(db, project)?;
        let nodes = build.map_nodes(db, project)?;
        build.count_edges(db, project, &nodes)?;
        Ok(build)
    }

    /// The region of every node, through its file. A file without callables
    /// joins its folder's region, or misc when there is one.
    fn map_nodes(
        &mut self,
        db: &Connection,
        project: &CStr,
    ) -> rusqlite::Result<HashMap<i64, usize>> {
        let folders: HashMap<Vec<u8>, usize> = self
            .regions
            .iter()
            .enumerate()
            .filter(|(_, region)| region.is_folder)
            .map(|(index, region)| (region.name.clone(), index))
            .collect();
        let misc = self.regions.iter().rposition(|region| region.name == MISC);
        let mut statement =
            db.prepare("SELECT id, file_path FROM nodes WHERE project = ?1")?;
        let rows = read_rows(statement.query([Raw(project)])?, |row| {
            Ok((row.get(0)?, text(row, 1)))
        });
        self.total_nodes = rows.len() as i64;
        let mut nodes = HashMap::new();
        for (id, path) in rows {
            let region = path.filter(|path| !path.is_empty()).and_then(|path| {
                let known = self.files.paths.len();
                let file = self.files.intern(path);
                if file == known {
                    let key = folder_key(self.files.paths[file].to_bytes());
                    let region = folders.get(key).copied().or(misc);
                    self.files.regions[file] = region;
                    if let Some(region) = region {
                        self.regions[region].files += 1;
                    }
                }
                self.files.regions[file]
            });
            match region {
                Some(region) => {
                    self.regions[region].members += 1;
                    nodes.insert(id, region);
                }
                None => self.unmapped_nodes += 1,
            }
        }
        Ok(nodes)
    }

    /// Edges of every type, within and between regions.
    fn count_edges(
        &mut self,
        db: &Connection,
        project: &CStr,
        nodes: &HashMap<i64, usize>,
    ) -> rusqlite::Result<()> {
        let mut statement = db.prepare(
            "SELECT source_id, target_id FROM edges WHERE project = ?1",
        )?;
        let rows = read_rows(statement.query([Raw(project)])?, |row| {
            Ok((row.get(0)?, row.get(1)?))
        });
        for (source, target) in rows {
            let (Some(&source), Some(&target)) =
                (nodes.get(&source), nodes.get(&target))
            else {
                continue;
            };
            if source == target {
                self.regions[source].internal_edges += 1;
            } else {
                self.regions[source].boundary_edges += 1;
                self.regions[target].boundary_edges += 1;
                self.weights[source * self.regions.len() + target] += 1;
            }
        }
        Ok(())
    }

    /// Connected region pairs with their edge counts, by source then target.
    fn links(&self) -> impl Iterator<Item = (usize, usize, i64)> {
        let count = self.regions.len();
        self.weights
            .iter()
            .enumerate()
            .filter(|&(_, &weight)| weight > 0)
            .map(move |(slot, &weight)| (slot / count, slot % count, weight))
    }

    /// Region positions: a golden-angle sphere refined by the node optimizer.
    /// Heavier links pull harder, by the logarithm of their weight.
    fn bodies(&self) -> Vec<Body> {
        let count = self.regions.len();
        let mut bodies: Vec<Body> = self
            .regions
            .iter()
            .enumerate()
            .map(|(index, region)| {
                let along = if count > 1 {
                    index as f32 / (count - 1) as f32
                } else {
                    0.5
                };
                let inclination = libm::acosf(1.0 - 2.0 * along);
                let azimuth = GOLDEN_ANGLE * index as f32;
                let at = [
                    SEED_RADIUS * libm::sinf(inclination) * libm::cosf(azimuth),
                    SEED_RADIUS * libm::sinf(inclination) * libm::sinf(azimuth),
                    SEED_RADIUS * libm::cosf(inclination),
                ];
                Body::new(at, (1.0 + (region.members as f64).sqrt()) as f32)
            })
            .collect();
        let edges: Vec<(usize, usize)> = self
            .links()
            .flat_map(|(source, target, weight)| {
                let copies = (1..MAX_EDGE_PULL)
                    .find(|&copies| 1 << copies >= weight)
                    .unwrap_or(MAX_EDGE_PULL);
                std::iter::repeat_n((source, target), copies as usize)
            })
            .collect();
        if !edges.is_empty() {
            layout::optimize(&mut bodies, &edges);
        }
        bodies
    }

    /// The level=regions document, or `None` when a name is not UTF-8.
    fn json(&self) -> Option<Vec<u8>> {
        let largest = self
            .regions
            .iter()
            .map(|region| region.members)
            .fold(1, i64::max) as f64;
        let regions = self
            .regions
            .iter()
            .zip(self.bodies())
            .enumerate()
            .map(|(id, (region, body))| {
                let top_nodes = region
                    .top_nodes
                    .iter()
                    .map(|name| name.to_str().ok())
                    .collect::<Option<Vec<_>>>()?;
                let edges =
                    (region.internal_edges + region.boundary_edges) as f64;
                let share = (region.members as f64 / largest).sqrt();
                let [x, y, z] = body.at.map(f64::from);
                Some(RegionJson {
                    id,
                    name: str::from_utf8(&region.name).ok()?,
                    hub: top_nodes.first().copied(),
                    why: str::from_utf8(&region.why).ok()?,
                    files: region.files,
                    members: region.members,
                    cohesion: if edges > 0.0 {
                        region.internal_edges as f64 / edges
                    } else {
                        0.0
                    },
                    top_nodes,
                    x,
                    y,
                    z,
                    size: f64::from(14.0 + (share * 46.0) as f32),
                    color: format!("#{:06x}", color(id)),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let edges = self
            .links()
            .map(|(source, target, weight)| LinkJson {
                source,
                target,
                weight,
            })
            .collect();
        Some(to_json(
            &RegionsJson {
                level: "regions",
                method: self.method,
                total_nodes: self.total_nodes,
                unmapped_nodes: self.unmapped_nodes,
                regions,
                edges,
            },
            false,
        ))
    }
}

#[derive(Serialize)]
struct RegionsJson<'a> {
    level: &'static str,
    method: &'static str,
    total_nodes: i64,
    unmapped_nodes: i64,
    regions: Vec<RegionJson<'a>>,
    edges: Vec<LinkJson>,
}

#[derive(Serialize)]
struct RegionJson<'a> {
    id: usize,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    hub: Option<&'a str>,
    why: &'a str,
    files: usize,
    members: i64,
    cohesion: f64,
    top_nodes: Vec<&'a str>,
    x: f64,
    y: f64,
    z: f64,
    size: f64,
    color: String,
}

#[derive(Serialize)]
struct LinkJson {
    source: usize,
    target: usize,
    weight: i64,
}

/// Okabe-Ito and Tol colors, safe for color-blind readers, go to the largest
/// regions. More than ten hues are hard to tell apart, so the rest are gray.
fn color(region: usize) -> u32 {
    const COLORS: [u32; 10] = [
        0xE69F00, 0x56B4E9, 0x009E73, 0xF0E442, 0x4393C9, 0xD55E00, 0xCC79A7,
        0xEE3377, 0x33BBEE, 0x999999,
    ];
    COLORS.get(region).copied().unwrap_or(0x6E7A87)
}

// ── Cache ────────────────────────────────────────────────────────

/// The last built regions. The daemon serves one UI, so one entry is enough.
struct Cached {
    project: CString,
    indexed_at: Option<CString>,
    json: Vec<u8>,
    names: Vec<CString>,
    /// File paths of each region, in order of first sight.
    files: Vec<Vec<CString>>,
    region_of: HashMap<CString, usize>,
}

static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

impl Cached {
    fn build(
        db: &Connection,
        project: &CStr,
        indexed_at: Option<CString>,
    ) -> Option<Self> {
        let build = Build::new(db, project).ok()?;
        let json = build.json()?;
        let mut files = vec![Vec::new(); build.regions.len()];
        let mut region_of = HashMap::new();
        for (path, region) in
            build.files.paths.into_iter().zip(build.files.regions)
        {
            if let Some(region) = region {
                files[region].push(path.clone());
                region_of.insert(path, region);
            }
        }
        Some(Self {
            project: project.to_owned(),
            indexed_at,
            json,
            names: build
                .regions
                .into_iter()
                .map(|region| CString::new(region.name).ok())
                .collect::<Option<_>>()?,
            files,
            region_of,
        })
    }
}

/// Read the regions of `project`, building them when the index changed.
fn with_regions<T>(
    db: &Connection,
    project: &CStr,
    read: impl FnOnce(&Cached) -> T,
) -> Option<T> {
    let indexed_at = db
        .query_row(
            "SELECT indexed_at FROM projects WHERE name = ?1",
            [Raw(project)],
            |row| Ok(text(row, 0)),
        )
        .ok()
        .flatten();
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let fresh = cache.as_ref().is_some_and(|cached| {
        *cached.project == *project && cached.indexed_at == indexed_at
    });
    if !fresh {
        *cache = Some(Cached::build(db, project, indexed_at)?);
    }
    cache.as_ref().map(read)
}

pub(crate) fn clear_cache() {
    *CACHE.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// The level=regions document. `None` when it could not be built.
pub(crate) fn json(db: &Connection, project: &CStr) -> Option<Vec<u8>> {
    with_regions(db, project, |cached| cached.json.clone())
}

/// The region of a file and its name.
pub(crate) fn region_for_file(
    db: &Connection,
    project: &CStr,
    path: &CStr,
) -> Option<(usize, CString)> {
    with_regions(db, project, |cached| {
        let region = *cached.region_of.get(path)?;
        Some((region, cached.names[region].clone()))
    })?
}

/// Lay out the nodes in one region's files. `total_nodes` counts the region.
pub(crate) fn compute_region(
    db: &Connection,
    project: &CStr,
    region: usize,
    max_nodes: c_int,
) -> Option<Layout> {
    // Copy the paths so the queries run without the cache lock.
    let files =
        with_regions(db, project, |cached| cached.files.get(region).cloned())??;
    let max_nodes = usize::try_from(max_nodes)
        .ok()
        .filter(|&max_nodes| max_nodes > 0)
        .unwrap_or(DEFAULT_SCOPE_NODES);
    let mut nodes = Vec::new();
    let mut total = 0;
    for chunk in files.chunks(FILES_PER_QUERY) {
        let marks = vec!["?"; chunk.len()].join(",");
        let Ok(mut statement) = db.prepare(&format!(
            "SELECT {NODE_COLUMNS} FROM nodes
             WHERE project = ? AND file_path IN ({marks}) ORDER BY id"
        )) else {
            break;
        };
        let values = std::iter::once(project)
            .chain(chunk.iter().map(CString::as_c_str))
            .map(Raw);
        let Ok(rows) = statement.query(rusqlite::params_from_iter(values))
        else {
            break;
        };
        read_rows(rows, |row| {
            total += 1;
            if nodes.len() < max_nodes {
                nodes.push(NodeRow::read(row)?);
            }
            Ok(())
        });
    }
    Some(layout::from_nodes(db, project, nodes, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_key_is_two_components() {
        for (path, expected) in [
            ("main.c", "."),
            ("", "."),
            ("src/main.c", "src"),
            ("src/ui/a/b.c", "src/ui"),
        ] {
            assert_eq!(folder_key(path.as_bytes()), expected.as_bytes());
        }
    }

    #[test]
    fn a_file_vote_tie_goes_to_the_lower_community() {
        let callables = [0, 0, 1, 1, 1].map(|file| Callable {
            id: 0,
            name: None,
            file,
            degree: 0,
        });
        let won = files_by_community(&callables, &[2, 1, 2, 0, 2]);
        assert_eq!(won, [vec![], vec![0], vec![1]]);
    }
}
