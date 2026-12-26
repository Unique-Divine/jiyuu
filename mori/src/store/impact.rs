//! A walk expands each level by edge rank, then parent qualified name.
//! The first visit therefore chooses the canonical parent even for cycles.

use rusqlite::{Connection, OptionalExtension, Statement, types::ValueRef};
use std::ffi::{CStr, CString};

const NODE: &str =
    "SELECT qualified_name, label FROM nodes WHERE id = ?1 AND project = ?2";
const IN: &str =
    "SELECT source_id FROM edges WHERE target_id = ?1 AND type = ?2";
const OUT: &str =
    "SELECT target_id FROM edges WHERE source_id = ?1 AND type = ?2";
const VARIANTS: &str = r#"SELECT k, id FROM (SELECT id, CASE WHEN json_valid(properties) THEN json_extract(properties, '$.variant_key') END AS k FROM nodes WHERE project = ?1 AND instr(properties, '"variant_key"') > 0) WHERE typeof(k) = 'text' ORDER BY k, id"#;

pub(super) type Result<T> = std::result::Result<T, ()>;
type Check<'a> = &'a dyn Fn() -> Result<()>;

pub(super) struct Policy {
    pub project: CString,
    pub edges: Vec<CString>,
    pub routes: bool,
    pub variants: bool,
    pub limit: i32,
}

impl Policy {
    pub fn edge(&self, rank: usize) -> &CStr {
        self.edges
            .get(rank)
            .map(CString::as_c_str)
            .unwrap_or_else(|| {
                [
                    c"HANDLES",
                    c"HTTP_CALLS",
                    c"ASYNC_CALLS",
                    c"GRPC_CALLS",
                    c"variant_key",
                ][rank - self.edges.len()]
            })
    }
}

pub(super) struct Visit {
    pub id: i64,
    pub hop: i32,
    pub parent: i64,
    pub edge: Option<usize>,
    pub name: CString,
    pub label: CString,
}

#[derive(Default, Clone)]
struct Slot {
    index: u32,
    sink: bool,
}

pub(super) struct Walk {
    db: Connection,
    pub policy: Policy,
    slots: Vec<Slot>,
    groups: Vec<Vec<i64>>,
    group_of: Vec<u32>,
    pub visits: Vec<Visit>,
}

fn text(value: ValueRef<'_>) -> Result<CString> {
    let bytes = value
        .as_bytes_or_null()
        .map_err(|_| ())?
        .unwrap_or_default();
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len() + 1).map_err(|_| ())?;
    copy.extend_from_slice(bytes.split(|b| *b == 0).next().unwrap_or_default());
    CString::new(copy).map_err(|_| ())
}

fn bind(value: &CStr) -> rusqlite::types::ToSqlOutput<'_> {
    rusqlite::types::ToSqlOutput::Borrowed(ValueRef::Text(value.to_bytes()))
}

fn push<T>(items: &mut Vec<T>, item: T) -> Result<()> {
    items.try_reserve(1).map_err(|_| ())?;
    items.push(item);
    Ok(())
}

// A fallible heap sort can stop between swaps, even inside a long
// common prefix. All visits remain owned by the walk on cancellation.
fn order<T>(
    items: &mut [T],
    visits: &[Visit],
    key: impl for<'a> Fn(&'a T, &'a [Visit]) -> &'a Visit,
    check: Check<'_>,
) -> Result<()> {
    let less = |a: &T, b: &T| -> Result<bool> {
        check()?;
        let (x, y) = (key(a, visits), key(b, visits));
        let (ha, hb) = (x.hop, y.hop);
        let (a, b) = (x.name.as_bytes(), y.name.as_bytes());
        if ha != hb {
            return Ok(ha < hb);
        }

        for (x, y) in a.chunks(256).zip(b.chunks(256)) {
            if x != y {
                return Ok(x < y);
            }
            check()?;
        }
        Ok(a.len() < b.len())
    };
    let len = items.len();
    let mut sift = |mut root: usize, end: usize, extract: bool| -> Result<()> {
        if extract {
            items.swap(0, end);
        }
        while root < end / 2 {
            let mut child = root * 2 + 1;
            if child + 1 < end && less(&items[child], &items[child + 1])? {
                child += 1;
            }
            if !less(&items[root], &items[child])? {
                break;
            }
            items.swap(root, child);
            root = child;
        }
        Ok(())
    };
    for root in (0..len / 2).rev() {
        sift(root, len, false)?;
    }
    for end in (1..len).rev() {
        sift(0, end, true)?;
    }
    check()
}

impl Walk {
    pub fn open(
        db: Connection,
        policy: Policy,
        check: Check<'_>,
    ) -> Result<Self> {
        check()?;
        let max: i64 = db
            .query_row("SELECT COALESCE(MAX(id), 0) FROM nodes", [], |r| {
                r.get(0)
            })
            .map_err(|_| ())?;
        if !(0..i32::MAX as i64).contains(&max) {
            return Err(());
        }
        let size = max as usize + 1;
        let mut slots = Vec::new();
        slots.try_reserve_exact(size).map_err(|_| ())?;
        slots.resize(size, Slot::default());
        for sql in [NODE, IN, OUT] {
            check()?;
            db.prepare(sql).map_err(|_| ())?;
        }
        let mut walk = Self {
            db,
            policy,
            slots,
            groups: Vec::new(),
            group_of: Vec::new(),
            visits: Vec::new(),
        };
        if walk.policy.variants {
            walk.load_groups(check)?;
        }
        check()?;
        Ok(walk)
    }

    fn load_groups(&mut self, check: Check<'_>) -> Result<()> {
        let mut stmt = self.db.prepare(VARIANTS).map_err(|_| ())?;
        let mut rows =
            stmt.query([bind(&self.policy.project)]).map_err(|_| ())?;
        let mut previous = None;
        let mut group = Vec::new();
        while let Some(row) = rows.next().map_err(|_| ())? {
            check()?;
            let id: i64 = row.get(1).map_err(|_| ())?;
            if !self.known(id) {
                continue;
            }
            let key = text(row.get_ref(0).map_err(|_| ())?)?;
            if previous.as_ref() != Some(&key) {
                if group.len() > 1 {
                    push(&mut self.groups, std::mem::take(&mut group))?;
                }
                group.clear();
                previous = Some(key);
            }
            push(&mut group, id)?;
        }
        if group.len() > 1 {
            push(&mut self.groups, group)?;
        }
        if !self.groups.is_empty() {
            self.group_of
                .try_reserve_exact(self.slots.len())
                .map_err(|_| ())?;
            self.group_of.resize(self.slots.len(), 0);
            for (i, g) in self.groups.iter().enumerate() {
                for &id in g {
                    self.group_of[id as usize] = i as u32 + 1;
                }
            }
        }
        Ok(())
    }

    fn known(&self, id: i64) -> bool {
        id > 0 && id < self.slots.len() as i64
    }

    pub fn index(&self, id: i64) -> Option<usize> {
        if !self.known(id) {
            return None;
        }
        self.slots[id as usize]
            .index
            .checked_sub(1)
            .map(|i| i as usize)
    }

    pub fn sinks(&mut self, ids: &[i64], check: Check<'_>) -> Result<()> {
        let mut stmt = self.db.prepare(NODE).map_err(|_| ())?;
        for &id in ids {
            check()?;
            if !self.known(id)
                || !stmt
                    .exists((id, bind(&self.policy.project)))
                    .map_err(|_| ())?
            {
                return Err(());
            }
        }
        for &id in ids {
            check()?;
            self.slots[id as usize].sink = true;
        }
        check()
    }

    pub fn run(&mut self, seeds: &[i64], check: Check<'_>) -> Result<()> {
        let mut hop = match self.visits.last() {
            Some(v) => v.hop.checked_add(1).ok_or(())?,
            None => 0,
        };
        let mut node = self.db.prepare(NODE).map_err(|_| ())?;
        let mut inbound = self.db.prepare(IN).map_err(|_| ())?;
        let mut outbound = self.db.prepare(OUT).map_err(|_| ())?;
        let mut frontier = Vec::new();
        for &id in seeds {
            check()?;
            if !self.known(id) {
                return Err(());
            }
            if self.index(id).is_none() {
                let visit =
                    lookup(&mut node, &self.policy.project, id, hop, 0, None)?
                        .ok_or(())?;
                self.slots[id as usize].index = self.visits.len() as u32 + 1;
                push(&mut frontier, self.visits.len())?;
                push(&mut self.visits, visit)?;
            }
        }
        let mut next = Vec::new();
        let mut level = 0;
        let routes = self.policy.edges.len();
        while !frontier.is_empty()
            && (self.policy.limit <= 0 || level < self.policy.limit)
        {
            order(&mut frontier, &self.visits, |&i, v| &v[i], check)?;
            level += 1;
            hop = hop.checked_add(1).ok_or(())?;
            for rank in 0..=routes + 4 {
                if rank >= routes && rank < routes + 4 && !self.policy.routes {
                    continue;
                }
                if rank == routes + 4 && self.groups.is_empty() {
                    continue;
                }
                for &index in &frontier {
                    check()?;
                    let from = self.visits[index].id;
                    if self.slots[from as usize].sink {
                        continue;
                    }
                    if rank > routes
                        && rank < routes + 4
                        && self.visits[index].label.as_c_str() != c"Route"
                    {
                        continue;
                    }
                    let mut add = |id: i64| -> Result<()> {
                        check()?;
                        if id <= 0
                            || id >= self.slots.len() as i64
                            || self.slots[id as usize].index != 0
                        {
                            return Ok(());
                        }
                        if let Some(v) = lookup(
                            &mut node,
                            &self.policy.project,
                            id,
                            hop,
                            from,
                            Some(rank),
                        )? {
                            self.slots[id as usize].index =
                                self.visits.len() as u32 + 1;
                            push(&mut next, self.visits.len())?;
                            push(&mut self.visits, v)?;
                        }
                        Ok(())
                    };
                    if rank == routes + 4 {
                        let group = self.group_of[from as usize];
                        if group != 0 {
                            for &id in &self.groups[group as usize - 1] {
                                add(id)?;
                            }
                        }
                    } else {
                        let stmt = if rank == routes {
                            &mut outbound
                        } else {
                            &mut inbound
                        };
                        let edge = self.policy.edge(rank);
                        let mut rows =
                            stmt.query((from, bind(edge))).map_err(|_| ())?;
                        while let Some(row) = rows.next().map_err(|_| ())? {
                            add(row.get(0).map_err(|_| ())?)?;
                        }
                    }
                }
            }
            frontier.clear();
            std::mem::swap(&mut frontier, &mut next);
        }
        order(&mut self.visits, &[], |v, _| v, check)?;
        for (i, v) in self.visits.iter().enumerate() {
            check()?;
            self.slots[v.id as usize].index = i as u32 + 1;
        }
        check()
    }
}

fn lookup(
    stmt: &mut Statement<'_>,
    project: &CStr,
    id: i64,
    hop: i32,
    parent: i64,
    edge: Option<usize>,
) -> Result<Option<Visit>> {
    stmt.query_row((id, bind(project)), |r| {
        Ok((text(r.get_ref(0)?), text(r.get_ref(1)?)))
    })
    .optional()
    .map_err(|_| ())?
    .map(|(name, label)| {
        Ok(Visit {
            id,
            hop,
            parent,
            edge,
            name: name?,
            label: label?,
        })
    })
    .transpose()
}

use super::store_rows::Hop;

#[unsafe(no_mangle)]
pub(super) extern "C" fn cbm_hop_to_risk(hop: i32) -> i32 {
    match hop {
        1..=3 => hop - 1,
        _ => 3,
    }
}

pub(super) fn risk_label(level: i32) -> &'static CStr {
    match level {
        0 => c"CRITICAL",
        1 => c"HIGH",
        2 => c"MEDIUM",
        _ => c"LOW",
    }
}

pub(super) fn deduplicate(input: &[Hop]) -> Result<Vec<Hop>> {
    let mut unique: Vec<Hop> = Vec::new();
    for &item in input {
        if let Some(previous) =
            unique.iter_mut().find(|r| r.node.id == item.node.id)
        {
            previous.hop = previous.hop.min(item.hop);
        } else {
            push(&mut unique, item)?;
        }
    }
    Ok(unique)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lift_keeps_prior_parents_and_bounds_each_run() {
        let db = Connection::open_in_memory().expect("in-memory graph");
        db.execute_batch("CREATE TABLE nodes(id INTEGER PRIMARY KEY,project,label,qualified_name,properties);
             CREATE TABLE edges(source_id,target_id,type);
             INSERT INTO nodes VALUES (1,'p','Function','z','{}'),(2,'p','Function','a','{}'),
             (3,'p','Function','b','{}'),(4,'p','Function','c','{}'),(5,'other','Function','x','{}');
             INSERT INTO edges VALUES (3,1,'CALLS'),(3,2,'CALLS'),(4,3,'CALLS'),(5,1,'CALLS');").expect("seed graph");
        let policy = Policy {
            project: c"p".into(),
            edges: vec![c"CALLS".into()],
            routes: false,
            variants: false,
            limit: 1,
        };
        let check = || Ok(());
        let mut walk = Walk::open(db, policy, &check).expect("walk");
        walk.run(&[1, 2], &check).expect("first expansion");
        assert_eq!(walk.visits.len(), 3);
        assert_eq!(walk.visits[2].parent, 2);
        walk.run(&[3, 4], &check).expect("lift");
        let hits: Vec<_> = walk
            .visits
            .iter()
            .map(|v| (v.id, v.hop, v.parent))
            .collect();
        assert_eq!(hits, [(2, 0, 0), (1, 0, 0), (3, 1, 2), (4, 2, 0)]);
        assert!(walk.run(&[5], &check).is_err());
    }
}
