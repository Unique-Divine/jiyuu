//! The possible runtime callees of argument `include_overrides`, and the
//! possible callers of a method that implements a contract.
//!
//! A callee is a contract when an implementation overrides it. The indexer
//! links an override to its nearest declaring ancestor only, so the search
//! follows inbound OVERRIDE edges transitively: a call of `A.m` lists `C.m`
//! when `C : B : A`.

use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::ops::Range;

use super::graph::{Edge, Graph, OwnedNode};
use super::{Row, edge_text};
use crate::request::Arguments;
use crate::snippet_window::response::native::Node;

pub(super) struct Possible {
    /// The contract's index in the outbound rows.
    pub(super) contract: usize,
    pub(super) implementation: OwnedNode,
}

/// A call of a contract that can run one of its implementations.
pub(super) struct PossibleCaller {
    pub(super) caller: OwnedNode,
    pub(super) contract: CString,
    pub(super) implementation: CString,
}

pub(super) struct Possibles<T> {
    pub(super) items: Vec<T>,
    /// The search reached its ceiling.
    pub(super) truncated: bool,
    /// A store lookup failed, so the list can be incomplete.
    pub(super) failed: bool,
}

impl<T> Possibles<T> {
    const fn new() -> Self {
        Self {
            items: Vec::new(),
            truncated: false,
            failed: false,
        }
    }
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
    found: Possibles<Possible>,
}

/// The possible callees of `page` in the outbound `rows`.
pub(super) fn find(
    graph: Graph<'_>,
    roots: &[Node],
    rows: &[Row<'_>],
    page: Range<usize>,
    include_tests: bool,
) -> Possibles<Possible> {
    let mut search = Search {
        graph,
        traced: roots
            .iter()
            .chain(rows.iter().map(|row| row.node))
            .map(|node| node.id)
            .collect(),
        include_tests,
        budget: super::MAX_ROWS as usize,
        found: Possibles::new(),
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
                if seen.contains(&edge.source) {
                    continue;
                }
                if self.budget == 0 {
                    self.found.truncated = true;
                    return;
                }
                self.budget -= 1;
                seen.insert(edge.source);
                self.visit(contract, edge.source, &mut frontier);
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
            self.traced.contains(&call.source) && can_run_override(call)
        })
    }
}

fn can_run_override(call: &Edge) -> bool {
    let properties = Arguments::parse(call.properties()).unwrap_or_default();
    // A Go variable can look like a type: `DefaultRegistry.Enable()`.
    properties.string("strategy").as_deref() == Some(c"lsp_interface_dispatch")
        || edge_text::dispatches(
            properties.string("callee").unwrap_or_default().to_bytes(),
        )
}

/// The callers that reach one of `implementations` through a method that it
/// overrides, such as the method of an interface.
pub(super) fn callers<'a>(
    graph: Graph<'_>,
    implementations: impl Iterator<Item = &'a Node>,
    include_tests: bool,
) -> Possibles<PossibleCaller> {
    let mut found = Possibles::new();
    for implementation in implementations.filter(|node| node.is_callable()) {
        add_callers(graph, implementation, include_tests, &mut found);
        if found.truncated {
            break;
        }
    }
    found.items.sort_by(|a, b| {
        let [a, b] = [a, b].map(|item| {
            let caller = display_name(&item.caller);
            (&item.implementation, &item.contract, caller, item.caller.id)
        });
        a.cmp(&b)
    });
    found
}

fn add_callers(
    graph: Graph<'_>,
    implementation: &Node,
    include_tests: bool,
    found: &mut Possibles<PossibleCaller>,
) {
    let mut seen = HashSet::from([implementation.id]);
    let mut frontier = vec![implementation.id];
    while let Some(id) = frontier.pop() {
        let overrides = graph.edges_from(id, c"OVERRIDE");
        found.failed |= !overrides.complete;
        for edge in overrides.iter().filter(|edge| seen.insert(edge.target)) {
            let Some(contract) = graph.node_by_id(edge.target) else {
                found.failed = true;
                continue;
            };
            if !contract.is_callable() {
                continue;
            }
            frontier.push(contract.id);
            let calls = graph.edges_to(contract.id, c"CALLS");
            found.failed |= !calls.complete;
            // A wrapper that passes the call on is no caller of its own.
            for call in calls.iter().filter(|call| {
                call.source != implementation.id && can_run_override(call)
            }) {
                let Some(caller) = graph.node_by_id(call.source) else {
                    found.failed = true;
                    continue;
                };
                if !include_tests && edge_text::is_test_file(caller.path()) {
                    continue;
                }
                if found.items.len() == super::MAX_ROWS as usize {
                    found.truncated = true;
                    return;
                }
                found.items.push(PossibleCaller {
                    caller,
                    contract: display_name(&contract).to_owned(),
                    implementation: display_name(implementation).to_owned(),
                });
            }
        }
    }
}
