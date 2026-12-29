//! Registry state is locked only for lookup, reservation and publication.
//! A store pins an immutable layer until release, even if a new generation
//! has already detached that layer from the lookup set.
use crate::store_graph_mem::Graph;
use std::{
    ptr,
    sync::{Arc, Mutex, MutexGuard},
};

struct Layer {
    path: Vec<u8>,
    version: Vec<u8>,
    detached: bool,
    refs: usize,
    last_use: u64,
    idle_since: u64,
    reservation: usize,
    graph: Option<Arc<Graph>>,
}
impl Layer {
    fn bytes(&self) -> usize {
        self.graph.as_ref().map_or(self.reservation, |g| g.bytes)
    }
    fn matches(&self, path: &[u8], version: &[u8]) -> bool {
        !self.detached && self.path == path && self.version == version
    }
}

pub struct Registry {
    layers: Vec<Layer>,
    clock: u64,
    pub builds: u64,
}
static CACHE: Mutex<Registry> = Mutex::new(Registry {
    layers: Vec::new(),
    clock: 0,
    builds: 0,
});
pub fn cache() -> MutexGuard<'static, Registry> {
    CACHE.lock().unwrap_or_else(|p| p.into_inner())
}

impl Registry {
    pub fn count(&self) -> i32 {
        self.layers.iter().filter(|l| !l.detached).count() as i32
    }
    pub fn bytes(&self) -> usize {
        self.layers.iter().map(Layer::bytes).sum()
    }
    pub fn evict(&mut self, now: Option<u64>) -> usize {
        let before = self.bytes();
        self.layers.retain(|l| {
            l.refs != 0
                || now.is_some_and(|t| t.saturating_sub(l.idle_since) < 600_000)
        });
        before - self.bytes()
    }
    // A null hit is a reservation owned by a concurrent builder.
    pub fn lookup(
        &mut self,
        path: &[u8],
        version: &[u8],
    ) -> Option<*const Graph> {
        let layer = self.layers.iter_mut().find(|l| l.matches(path, version))?;
        let Some(graph) = &layer.graph else {
            return Some(ptr::null());
        };
        self.clock += 1;
        layer.refs += 1;
        layer.last_use = self.clock;
        Some(Arc::as_ptr(graph))
    }
    pub fn reserve(
        &mut self,
        path: &[u8],
        version: &[u8],
        bytes: usize,
        budget: usize,
        charged: impl FnOnce() -> usize,
    ) -> Option<u64> {
        for layer in &mut self.layers {
            if layer.path == path && layer.version != version {
                layer.detached = true;
            }
        }
        self.layers.retain(|l| !l.detached || l.refs != 0);
        let room = (budget / 4).checked_sub(bytes)?;
        while self.bytes() > room {
            let (i, _) = self
                .layers
                .iter()
                .enumerate()
                .filter(|(_, l)| l.refs == 0)
                .min_by_key(|(_, l)| l.last_use)?;
            self.layers.swap_remove(i);
        }
        if charged() > budget - bytes {
            return None;
        }
        self.clock += 1;
        self.layers.push(Layer {
            path: path.to_vec(),
            version: version.to_vec(),
            detached: false,
            refs: 1,
            last_use: self.clock,
            idle_since: 0,
            reservation: bytes,
            graph: None,
        });
        Some(self.clock)
    }
    pub fn publish(
        &mut self,
        ticket: u64,
        graph: Option<Graph>,
    ) -> *const Graph {
        // A later acquire can detach a build before it completes. Its original
        // caller still gets the matching snapshot, never a newer generation.
        let Some(i) = self
            .layers
            .iter()
            .position(|l| l.graph.is_none() && l.last_use == ticket)
        else {
            return ptr::null();
        };
        let Some(graph) = graph else {
            self.layers.swap_remove(i);
            return ptr::null();
        };
        let graph = Arc::new(graph);
        let p = Arc::as_ptr(&graph);
        self.clock += 1;
        self.builds += 1;
        self.layers[i].last_use = self.clock;
        self.layers[i].graph = Some(graph);
        p
    }
    pub fn release(&mut self, p: *const Graph, now: u64) {
        if let Some(i) = self
            .layers
            .iter()
            .position(|l| l.graph.as_ref().is_some_and(|g| Arc::as_ptr(g) == p))
        {
            let layer = &mut self.layers[i];
            layer.refs -= 1;
            if layer.refs == 0 {
                layer.idle_since = now;
                if layer.detached {
                    self.layers.swap_remove(i);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn retired_build_cannot_publish_over_a_new_reservation() {
        let mut registry = Registry {
            layers: Vec::new(),
            clock: 0,
            builds: 0,
        };
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE edges(source_id,target_id,type);")
            .unwrap();
        let build = || Graph::build(&db, (0, 0), 1);
        let mut reserve = |version: &[u8]| {
            registry.reserve(b"p", version, 16, 4096, || 0).unwrap()
        };
        let old = reserve(b"first");
        let middle = reserve(b"second");
        let latest = reserve(b"first");
        assert_eq!(registry.lookup(b"p", b"first"), Some(ptr::null()));
        let new = registry.publish(latest, build());
        assert!(!new.is_null());
        assert!(registry.publish(middle, None).is_null());
        let stale = registry.publish(old, build());
        assert_ne!(stale, new);
        assert_eq!(registry.lookup(b"p", b"first"), Some(new));
        assert_eq!(registry.count(), 1);
        let total = registry.bytes();
        registry.release(stale, 1);
        assert_eq!(registry.bytes(), total / 2);
        registry.release(new, 1);
        registry.release(new, 2);
        assert_eq!(registry.evict(Some(600_001)), 0);
        assert_eq!(registry.evict(Some(600_002)), total / 2);
        assert_eq!(registry.count(), 0);
    }
}
