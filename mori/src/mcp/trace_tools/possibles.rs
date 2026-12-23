//! The possible runtime callees of argument `include_overrides`.
//!
//! A callee is a contract when an implementation overrides it. The indexer
//! links an override to its nearest declaring ancestor only, so the search
//! follows inbound OVERRIDE edges transitively: a call of `A.m` lists `C.m`
//! when `C : B : A`.

use std::collections::HashSet;
use std::ffi::CStr;
use std::ops::Range;

use super::graph::{Graph, OwnedNode};
use super::{Row, edge_text};
use crate::request::Arguments;
use crate::snippet_window::response::native::Node;

pub(super) struct Possible {
    /// The contract's index in the outbound rows.
    pub(super) contract: usize,
    pub(super) implementation: OwnedNode,
}

#[derive(Default)]
pub(super) struct Possibles {
    pub(super) items: Vec<Possible>,
    /// The search reached its ceiling.
    pub(super) truncated: bool,
    /// A store lookup failed, so the list can be incomplete.
    pub(super) failed: bool,
}

/// The qualified name of a node, or its name.
pub(super) fn display_name(node: &Node) -> &CStr {
    if node.qualified_name.is_null() {
        node.short_name()
    } else {
        node.qn()
    }
}

struct Search<'a> {
    graph: Graph<'a>,
    /// The traced nodes. Only their calls count.
    traced: HashSet<i64>,
    include_tests: bool,
    budget: usize,
    found: Possibles,
}

/// The possible callees of `page` in the outbound `rows`.
pub(super) fn find(
    graph: Graph<'_>,
    roots: &[Node],
    rows: &[Row<'_>],
    page: Range<usize>,
    include_tests: bool,
) -> Possibles {
    let mut search = Search {
        graph,
        traced: roots
            .iter()
            .chain(rows.iter().map(|row| row.node))
            .map(|node| node.id)
            .collect(),
        include_tests,
        budget: super::MAX_ROWS as usize,
        found: Possibles::default(),
    };
    for contract in page {
        if search.found.truncated {
            break;
        }
        let node = rows[contract].node;
        if node.is_callable() {
            search.walk(contract, node.id);
        }
    }
    let mut found = search.found;
    found.items.sort_by(|a, b| {
        a.contract
            .cmp(&b.contract)
            .then_with(|| {
                display_name(&a.implementation)
                    .cmp(display_name(&b.implementation))
            })
            .then(a.implementation.id.cmp(&b.implementation.id))
    });
    found
}

impl Search<'_> {
    fn walk(&mut self, contract: usize, id: i64) {
        let mut seen = HashSet::from([id]);
        let mut frontier = vec![id];
        let mut head = 0;
        while let Some(&target) = frontier.get(head) {
            let edges = self.graph.edges_to(target, c"OVERRIDE");
            if !edges.complete {
                self.found.failed = true;
                return;
            }
            if head == 0 && !edges.is_empty() && !self.is_dispatched(id) {
                return;
            }
            head += 1;
            for edge in edges.iter() {
                if seen.contains(&edge.source_id) {
                    continue;
                }
                if self.budget == 0 {
                    self.found.truncated = true;
                    return;
                }
                self.budget -= 1;
                seen.insert(edge.source_id);
                self.visit(contract, edge.source_id, &mut frontier);
            }
        }
    }

    fn visit(&mut self, contract: usize, id: i64, frontier: &mut Vec<i64>) {
        let Some(implementation) = self.graph.node_by_id(id) else {
            self.found.failed = true;
            return;
        };
        // An override between infrastructure objects is not a call.
        if !implementation.is_callable() {
            return;
        }
        frontier.push(id);
        if self.include_tests || !edge_text::is_test_file(implementation.path())
        {
            self.found.items.push(Possible {
                contract,
                implementation,
            });
        }
    }

    /// Whether some traced call of the contract goes through an instance.
    fn is_dispatched(&mut self, contract: i64) -> bool {
        let calls = self.graph.edges_to(contract, c"CALLS");
        if !calls.complete {
            self.found.failed = true;
            return false;
        }
        calls.iter().any(|call| {
            self.traced.contains(&call.source_id)
                && edge_text::dispatches(
                    Arguments::parse(call.properties())
                        .unwrap_or_default()
                        .string("callee")
                        .unwrap_or_default()
                        .to_bytes(),
                )
        })
    }
}
