//! Architecture aspects preserve SQLite's encounter order for ties.
pub(super) fn package(qn: &[u8], top: bool) -> &[u8] {
    let mut parts = qn.split(|b| *b == b'.').skip(1);
    let first = parts.next().filter(|p| p.len() < 256).unwrap_or_default();
    if !top
        && let Some(pkg) = parts.next()
        && parts.next().is_some()
        && !pkg.is_empty()
        && pkg.len() < 256
    {
        return pkg;
    }
    first
}

fn language(path: &[u8]) -> Option<&'static [u8]> {
    let dot = path.iter().rposition(|&c| c == b'.')?;
    let ext = &path[dot..];
    if ext.len() >= 16 {
        return None;
    }
    match ext.to_ascii_lowercase().as_slice() {
        b".py" => Some(b"Python"),
        b".go" => Some(b"Go"),
        b".js" | b".jsx" => Some(b"JavaScript"),
        b".ts" | b".tsx" => Some(b"TypeScript"),
        b".rs" => Some(b"Rust"),
        b".java" => Some(b"Java"),
        b".cpp" | b".cc" | b".cxx" => Some(b"C++"),
        b".c" | b".h" => Some(b"C"),
        b".cs" => Some(b"C#"),
        b".php" => Some(b"PHP"),
        b".lua" => Some(b"Lua"),
        b".scala" => Some(b"Scala"),
        b".kt" => Some(b"Kotlin"),
        b".rb" => Some(b"Ruby"),
        b".sh" | b".bash" => Some(b"Bash"),
        b".zig" => Some(b"Zig"),
        b".ex" | b".exs" => Some(b"Elixir"),
        b".hs" => Some(b"Haskell"),
        b".ml" | b".mli" => Some(b"OCaml"),
        b".html" => Some(b"HTML"),
        b".css" => Some(b"CSS"),
        b".yaml" | b".yml" => Some(b"YAML"),
        b".toml" => Some(b"TOML"),
        b".hcl" | b".tf" => Some(b"HCL"),
        b".sql" => Some(b"SQL"),
        b".erl" => Some(b"Erlang"),
        b".swift" => Some(b"Swift"),
        b".dart" => Some(b"Dart"),
        b".groovy" => Some(b"Groovy"),
        b".pl" => Some(b"Perl"),
        b".r" => Some(b"R"),
        b".scss" => Some(b"SCSS"),
        b".vue" => Some(b"Vue"),
        b".svelte" => Some(b"Svelte"),
        _ => None,
    }
}

use super::store_param::Param;
use super::store_schema::Scope;
use rusqlite::{Connection, Row, params_from_iter};
use std::{cmp::Reverse, ffi::CStr};

type Text = Vec<u8>;
type Pair = (Text, Text, i32);
type Result<T> = std::result::Result<T, &'static CStr>;

#[derive(Default)]
pub(super) struct Info {
    pub clusters: Vec<Cluster>,
    pub languages: Vec<(Text, i32)>,
    pub packages: Vec<(Text, i32, i32, i32)>,
    pub entries: Vec<[Option<Text>; 3]>,
    pub routes: Vec<[Option<Text>; 3]>,
    pub hotspots: Vec<Pair>,
    pub boundaries: Vec<Pair>,
    pub layers: Vec<[Option<Text>; 3]>,
    pub tree: Vec<Pair>,
}

pub(super) struct Source<'a> {
    pub db: &'a Connection,
    pub project: Param<'a>,
    pub scope: Option<Scope>,
}

fn bytes<'a>(r: &'a Row<'_>, i: usize) -> Option<&'a [u8]> {
    let raw = r.get_ref(i).ok()?.as_bytes_or_null().ok()??;
    raw.split(|&b| b == 0).next()
}

fn field(r: &Row<'_>, i: usize) -> Option<Text> {
    bytes(r, i).map(<[u8]>::to_vec)
}

fn property(json: &[u8], key: &[u8]) -> Option<Text> {
    let offset = json.windows(key.len()).position(|s| s == key)? + key.len();
    let mut parts = json[offset..].split(|&c| c == b'"');
    parts.next()?;
    let value = parts.next()?;
    parts.next()?;
    (value.len() < 256).then(|| value.to_vec())
}

pub(super) fn test_file(path: &[u8]) -> bool {
    path.windows(4).any(|s| s == b"test")
}

impl Source<'_> {
    fn scan(
        &self,
        base: &str,
        condition: &str,
        tail: &str,
        op: &'static CStr,
        read: impl FnMut(&Row<'_>),
    ) -> Result<()> {
        self.scan_first(base, condition, tail, op, usize::MAX, read)
    }

    fn scan_first(
        &self,
        base: &str,
        condition: &str,
        tail: &str,
        op: &'static CStr,
        mut limit: usize,
        mut read: impl FnMut(&Row<'_>),
    ) -> Result<()> {
        let mut sql = base.to_owned();
        let mut params = vec![self.project];
        if let Some(s) = &self.scope {
            sql.push_str(condition);
            params.extend([Param::Text(&s.path), Param::Text(&s.pattern)]);
        }
        sql.push_str(tail);
        let mut stmt = self.db.prepare(&sql).map_err(|_| op)?;
        let mut rows = stmt.query(params_from_iter(params)).map_err(|_| op)?;
        while let Some(row) = rows.next().map_err(|_| c"row scan aborted")? {
            // The native loop steps before checking its remaining budget.
            if limit == 0 {
                break;
            }
            read(row);
            limit -= 1;
        }
        Ok(())
    }

    fn languages(&self, out: &mut Info) -> Result<()> {
        self.scan(FILES, SCOPE, "", c"arch_languages", |r| {
            if let Some(lang) = bytes(r, 0).and_then(language) {
                if let Some((_, n)) =
                    out.languages.iter_mut().find(|(v, _)| v == lang)
                {
                    *n += 1;
                } else {
                    out.languages.push((lang.to_vec(), 1));
                }
            }
        })?;
        out.languages.sort_by_key(|(_, n)| Reverse(*n));
        out.languages.truncate(10);
        Ok(())
    }
    fn entries(&self, out: &mut Info) -> Result<()> {
        self.scan(ENTRIES, SCOPE, " LIMIT 20", c"arch_entry_points", |r| {
            out.entries.push([field(r, 0), field(r, 1), field(r, 2)])
        })
    }
    fn routes(&self, out: &mut Info) -> Result<()> {
        self.scan(ROUTES, SCOPE, " LIMIT 20", c"arch_routes", |r| {
            if bytes(r, 2).is_some_and(test_file) {
                return;
            }
            let json = bytes(r, 1).unwrap_or_default();
            out.routes.push([
                Some(property(json, br#""method""#).unwrap_or_default()),
                property(json, br#""path""#).or_else(|| field(r, 0)),
                Some(property(json, br#""handler""#).unwrap_or_default()),
            ]);
        })
    }
    fn hotspots(&self, out: &mut Info) -> Result<()> {
        self.scan(
            HOTSPOTS,
            " AND (n.file_path = ?2 OR n.file_path LIKE ?3)",
            " GROUP BY n.id ORDER BY fan_in DESC LIMIT 10",
            c"arch_hotspots",
            |r| {
                out.hotspots.push((
                    field(r, 0).unwrap_or_default(),
                    field(r, 1).unwrap_or_default(),
                    r.get(2).unwrap_or_default(),
                ))
            },
        )
    }
}

const SCOPE: &str = " AND (file_path = ? OR file_path LIKE ?)";
const FILES: &str =
    "SELECT file_path FROM nodes WHERE project=?1 AND label='File'";
const ENTRIES: &str = "SELECT name, qualified_name, file_path FROM nodes WHERE project=?1 AND json_extract(properties, '$.is_entry_point') = 1 AND (json_extract(properties, '$.is_test') IS NULL OR json_extract(properties, '$.is_test') != 1) AND file_path NOT LIKE '%test%'";
const ROUTES: &str = "SELECT name, properties, COALESCE(file_path, '') FROM nodes WHERE project=?1 AND label='Route' AND (json_extract(properties, '$.is_test') IS NULL OR json_extract(properties, '$.is_test') != 1)";
const HOTSPOTS: &str = "SELECT n.name, n.qualified_name, COUNT(*) as fan_in FROM nodes n JOIN edges e ON e.target_id = n.id AND e.type = 'CALLS' WHERE n.project=?1 AND n.label IN ('Function', 'Method') AND (json_extract(n.properties, '$.is_test') IS NULL OR json_extract(n.properties, '$.is_test') != 1) AND n.file_path NOT LIKE '%test%'";

const LABELS: &str = "('Function','Method','Class','Struct','Interface','Enum','Type','Trait','Table','View','Model')";
impl Source<'_> {
    fn packages(&self, out: &mut Info) -> Result<()> {
        self.scan(
            "SELECT n.name, COUNT(*) as cnt FROM nodes n WHERE n.project=?1 AND n.label='Package'",
            " AND (n.file_path = ?2 OR n.file_path LIKE ?3)",
            " GROUP BY +n.name ORDER BY cnt DESC, +n.name LIMIT 15",
            c"arch_packages",
            |r| {
                out.packages.push((field(r, 0).unwrap_or_default(), r.get(1).unwrap_or_default(), 0, 0));
            },
        )?;
        if !out.packages.is_empty() {
            return Ok(());
        }
        self.scan(&format!("SELECT qualified_name FROM nodes WHERE project=?1 AND label IN {LABELS}"), SCOPE, "", c"arch_packages_qn", |r| {
            let pkg = package(bytes(r, 0).unwrap_or_default(), false);
            if pkg.is_empty() {
                return;
            }
            if let Some(item) = out.packages.iter_mut().find(|x| x.0 == pkg) {
                item.1 += 1;
            } else if out.packages.len() < 64 {
                out.packages.push((pkg.to_vec(), 1, 0, 0));
            }
        })?;
        out.packages.sort_by_key(|v| Reverse(v.1));
        out.packages.truncate(15);
        Ok(())
    }

    fn boundaries(&self) -> Result<Vec<Pair>> {
        let mut names = Vec::new();
        self.scan(
            &format!("SELECT id, qualified_name, file_path FROM nodes WHERE project=?1 AND label IN {LABELS}"),
            SCOPE,
            " ORDER BY id",
            c"arch_boundaries_nodes",
            |r| {
                names.push((r.get::<_, i64>(0).unwrap_or_default(), package(bytes(r, 1).unwrap_or_default(), false).to_vec()));
            },
        )?;
        let lookup = |id| {
            names
                .binary_search_by_key(&id, |v| v.0)
                .ok()
                .map(|i| &names[i].1)
        };
        let mut result: Vec<Pair> = Vec::new();
        let mut stmt = self.db.prepare("SELECT source_id, target_id FROM edges WHERE project=?1 AND type='CALLS'").map_err(|_| c"arch_boundaries_edges")?;
        let mut rows = stmt
            .query([self.project])
            .map_err(|_| c"arch_boundaries_edges")?;
        while let Some(row) = rows.next().map_err(|_| c"row scan aborted")? {
            let (Some(from), Some(to)) = (
                lookup(row.get(0).unwrap_or_default()),
                lookup(row.get(1).unwrap_or_default()),
            ) else {
                continue;
            };
            if from.is_empty() || to.is_empty() || from == to {
                continue;
            }
            if let Some(pair) =
                result.iter_mut().find(|(a, b, _)| a == from && b == to)
            {
                pair.2 += 1;
            } else if result.len() < 32 {
                result.push((from.clone(), to.clone(), 1));
            }
        }
        result.sort_by_key(|v| Reverse(v.2));
        result.truncate(10);
        Ok(result)
    }

    fn package_names(&self, sql: &str) -> Vec<Text> {
        let mut names = Vec::new();
        // The legacy layer hints use the first 32 rows, including duplicates.
        let _ = self.scan_first(sql, SCOPE, "", c"arch_layers", 32, |r| {
            names.push(package(bytes(r, 0).unwrap_or_default(), false).to_vec());
        });
        names
    }
    fn layers(&self, out: &mut Info) -> Result<()> {
        let pairs = self.boundaries()?;
        let routes = self.package_names("SELECT qualified_name FROM nodes WHERE project=?1 AND label='Route'");
        let entries = self.package_names("SELECT qualified_name FROM nodes WHERE project=?1 AND json_extract(properties, '$.is_entry_point') = 1");
        let mut packages = std::collections::BTreeMap::<Text, (i32, i32)>::new();
        let mut add = |pkg: &Text, incoming: i32, outgoing: i32| {
            if packages.len() < 64 || packages.contains_key(pkg) {
                let v = packages.entry(pkg.clone()).or_default();
                v.0 += incoming;
                v.1 += outgoing;
            }
        };
        for (from, to, n) in pairs {
            add(&from, 0, n);
            add(&to, n, 0);
        }
        for name in routes.iter().chain(&entries) {
            add(name, 0, 0);
        }
        for (name, (i, o)) in packages {
            let (layer, reason) = if entries.contains(&name) && o > 0 && i == 0 {
                ("entry", "has entry points, only outbound calls".to_owned())
            } else if routes.contains(&name) {
                ("api", "has HTTP route definitions".to_owned())
            } else if i > o && i > 3 {
                ("core", format!("high fan-in ({i} in, {o} out)"))
            } else if o == 0 && i > 0 {
                ("leaf", "only inbound calls, no outbound".to_owned())
            } else if i == 0 && o > 0 {
                ("entry", "only outbound calls".to_owned())
            } else {
                ("internal", format!("fan-in={i}, fan-out={o}"))
            };
            out.layers.push([
                Some(name),
                Some(layer.as_bytes().to_vec()),
                Some(reason.into_bytes()),
            ]);
        }
        Ok(())
    }
}

impl Source<'_> {
    fn file_tree(&self, out: &mut Info) -> Result<()> {
        use std::collections::{BTreeMap, BTreeSet};
        let mut files = BTreeSet::<Text>::new();
        let mut dirs = BTreeMap::<Text, BTreeSet<Text>>::new();
        self.scan(FILES, SCOPE, "", c"arch_file_tree", |r| {
            let Some(file) = field(r, 0) else { return };
            let mut path = Vec::new();
            for (i, part) in file[..file.len().min(511)]
                .split(|&b| b == b'/')
                .take(4)
                .enumerate()
            {
                if dirs.len() < 64 || dirs.contains_key(&path) {
                    dirs.entry(path.clone()).or_default().insert(part.to_vec());
                }
                if i > 0 {
                    path.push(b'/');
                }
                path.extend_from_slice(part);
            }
            files.insert(file);
        })?;
        for (dir, children) in &dirs {
            for child in children {
                let mut path = dir.clone();
                if !dir.is_empty() {
                    path.push(b'/');
                }
                path.extend_from_slice(child);
                let kind = if files.contains(&path) {
                    b"file".as_slice()
                } else {
                    b"dir"
                };
                let n = dirs.get(&path).map_or(0, BTreeSet::len);
                out.tree.push((path, kind.to_vec(), n as i32));
            }
        }
        out.tree.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(())
    }
}

pub(super) struct Cluster {
    pub id: i32,
    pub label: Text,
    pub members: i32,
    pub cohesion: f64,
    pub top: Vec<Text>,
    pub packages: Vec<Text>,
}

impl Source<'_> {
    fn clusters(
        &self,
        out: &mut Info,
        report: impl FnOnce(&'static CStr),
    ) -> Result<()> {
        let mut sql = format!(
            "SELECT id, name, qualified_name, file_path FROM nodes WHERE project=?1 AND label IN {LABELS}"
        );
        let mut args = vec![self.project];
        if let Some(scope) = &self.scope {
            sql.push_str(SCOPE);
            sql.push_str(" ORDER BY id LIMIT ?4");
            args.extend([Param::Text(&scope.path), Param::Text(&scope.pattern)]);
        } else {
            sql.push_str(" ORDER BY id LIMIT ?2");
        }
        args.push(Param::Integer(8000));
        let Ok(mut stmt) = self.db.prepare(&sql) else {
            return Ok(());
        };
        let mut rows = stmt
            .query(params_from_iter(args))
            .map_err(|_| c"row scan aborted")?;
        let mut ids = Vec::new();
        let mut names = Vec::new();
        let mut packages = Vec::new();
        while let Some(r) = rows.next().map_err(|_| c"row scan aborted")? {
            ids.push(r.get::<_, i64>(0).unwrap_or_default());
            names.push(field(r, 1).unwrap_or_default());
            packages
                .push(package(bytes(r, 2).unwrap_or_default(), true).to_vec());
        }
        drop(rows);
        drop(stmt);
        if ids.len() < 2 {
            return Ok(());
        }
        let Ok(mut stmt) = self.db.prepare("SELECT source_id, target_id FROM edges WHERE project=?1 AND type='CALLS'") else {
            return Ok(());
        };
        let mut rows = stmt
            .query([self.project])
            .map_err(|_| c"cluster edge scan aborted")?;
        let mut edges = Vec::new();
        let mut endpoints = Vec::new();
        let mut degree = vec![0usize; ids.len()];
        loop {
            let r = match rows.next() {
                Ok(Some(r)) => r,
                Ok(None) => break,
                Err(_) => {
                    // Clusters are enrichment. Keep the partial adjacency
                    // and report the failed step before dropping the cursor.
                    report(c"cluster edge scan aborted");
                    break;
                }
            };
            let source = r.get(0).unwrap_or_default();
            let target = r.get(1).unwrap_or_default();
            let (Ok(i), Ok(j)) =
                (ids.binary_search(&source), ids.binary_search(&target))
            else {
                continue;
            };
            if i == j {
                continue;
            }
            edges.push(crate::leiden::Edge { source, target });
            endpoints.push((i, j));
            degree[i] += 1;
            degree[j] += 1;
        }
        let Some(groups) = crate::leiden::partition(&ids, &edges, 1.0) else {
            return Ok(());
        };
        let mut members = vec![Vec::new(); ids.len()];
        let mut internal = vec![0; ids.len()];
        let mut boundary = vec![0; ids.len()];
        for (i, &group) in groups.iter().enumerate() {
            members[group].push(i);
        }
        for (i, j) in endpoints {
            let (a, b) = (groups[i], groups[j]);
            if a == b {
                internal[a] += 1;
            } else {
                boundary[a] += 1;
                boundary[b] += 1;
            }
        }
        let mut rank: Vec<_> = members
            .into_iter()
            .enumerate()
            .filter(|(_, m)| m.len() >= 2)
            .collect();
        rank.sort_by_key(|(_, m)| Reverse(m.len()));
        for (id, mut indices) in rank.into_iter().take(12) {
            let mut counts: Vec<(Text, usize)> = Vec::new();
            for &i in &indices {
                let name = &packages[i];
                if name.is_empty() {
                    continue;
                }
                if let Some((_, n)) = counts.iter_mut().find(|(s, _)| s == name)
                {
                    *n += 1;
                } else if counts.len() < 5 {
                    counts.push((name.clone(), 1));
                }
            }
            indices.sort_by_key(|&i| Reverse(degree[i]));
            let label = counts
                .iter()
                .min_by_key(|v| Reverse(v.1))
                .map_or_else(|| names[indices[0]].clone(), |v| v.0.clone());
            let denom = internal[id] + boundary[id];
            out.clusters.push(Cluster {
                id: id as i32,
                label,
                members: indices.len() as i32,
                cohesion: if denom > 0 {
                    f64::from(internal[id]) / f64::from(denom)
                } else {
                    0.0
                },
                top: indices
                    .into_iter()
                    .take(5)
                    .map(|i| names[i].clone())
                    .collect(),
                packages: counts.into_iter().map(|(name, _)| name).collect(),
            });
        }
        Ok(())
    }

    pub fn read(
        &self,
        aspects: &[&[u8]],
        out: &mut Info,
        report: impl FnOnce(&'static CStr),
    ) -> Result<()> {
        let wants = |name: &[u8]| {
            aspects.is_empty()
                || aspects.contains(&b"all".as_slice())
                || aspects.contains(&name)
                || (name != b"file_tree"
                    && aspects.contains(&b"overview".as_slice()))
        };
        if wants(b"languages") {
            self.languages(out)?;
        }
        if wants(b"packages") {
            self.packages(out)?;
        }
        if wants(b"entry_points") {
            self.entries(out)?;
        }
        if wants(b"routes") {
            self.routes(out)?;
        }
        if wants(b"hotspots") {
            self.hotspots(out)?;
        }
        if wants(b"boundaries") {
            out.boundaries = self.boundaries()?;
        }
        if wants(b"layers") {
            self.layers(out)?;
        }
        if wants(b"file_tree") {
            self.file_tree(out)?;
        }
        if wants(b"clusters") {
            self.clusters(out, report)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn package_fallback_and_path_cases() {
        assert_eq!(package(b"p.service.api.run", false), b"api");
        assert_eq!(package(b"p.service.api.run", true), b"service");
        assert_eq!(package(b"p.service..run", false), b"service");
        assert_eq!(language(b"pkg/Worker.TSX"), Some(b"TypeScript".as_slice()));
        assert!(test_file(b"contest.go"));
        assert!(!test_file(b"Test.go"));
    }

    #[test]
    fn layer_hints_bound_the_scan_even_when_packages_repeat() {
        use rusqlite::ffi::sqlite3_progress_handler;
        use std::{
            ffi::c_void,
            sync::atomic::{AtomicUsize, Ordering},
        };

        unsafe extern "C" fn tick(ctx: *mut c_void) -> i32 {
            // SAFETY: The counter lives until the handler is cleared below.
            unsafe { &*ctx.cast::<AtomicUsize>() }
                .fetch_add(1, Ordering::Relaxed);
            0
        }

        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE nodes(project, qualified_name, properties);
             WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<10000)
             INSERT INTO nodes SELECT 'p','p.service.fn',
                 json_object('is_entry_point',i<=40) FROM n;"
        ).unwrap();
        let source = Source {
            db: &db,
            project: Param::Text(b"p"),
            scope: None,
        };
        let ticks = AtomicUsize::new(0);
        // SAFETY: The connection and counter are local to this test and
        // no statement can invoke the handler after it is cleared.
        let names = unsafe {
            sqlite3_progress_handler(
                db.handle(),
                1000,
                Some(tick),
                std::ptr::from_ref(&ticks).cast_mut().cast(),
            );
            let names = source.package_names("SELECT qualified_name FROM nodes WHERE project=?1 AND json_extract(properties, '$.is_entry_point') = 1");
            sqlite3_progress_handler(db.handle(), 0, None, std::ptr::null_mut());
            names
        };
        assert_eq!(names, vec![b"service".to_vec(); 32]);
        assert_eq!(ticks.load(Ordering::Relaxed), 0);
    }
}
