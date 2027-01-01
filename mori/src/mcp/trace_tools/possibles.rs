//! The possible runtime callees of argument `include_overrides`, and the
//! possible callers of a method that implements a contract.
//!
//! A callee is a contract when an implementation overrides it. The indexer
//! links an override to its nearest declaring ancestor only, so the search
//! follows inbound OVERRIDE edges transitively: a call of `A.m` lists `C.m`
//! when `C : B : A`.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::ops::Range;
use std::rc::Rc;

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
    /// The caller's node.
    id: i64,
    pub(super) caller: CString,
    pub(super) contract: CString,
    pub(super) implementation: CString,
}

pub(super) struct Possibles<T> {
    pub(super) items: Vec<T>,
    /// The search reached its ceiling.
    pub(super) truncated: bool,
    /// The list can be incomplete: a store lookup failed, or the text of a
    /// call does not tell whether it can run an override.
    pub(super) incomplete: bool,
}

impl<T> Possibles<T> {
    const fn new() -> Self {
        Self {
            items: Vec::new(),
            truncated: false,
            incomplete: false,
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
                self.found.incomplete = true;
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
            self.found.incomplete = true;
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
            self.found.incomplete = true;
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

fn is_unclear(call: &Edge) -> bool {
    let properties = Arguments::parse(call.properties()).unwrap_or_default();
    properties.string("strategy").as_deref() != Some(c"lsp_static_call")
        && edge_text::is_unclear(
            properties.string("callee").unwrap_or_default().to_bytes(),
        )
}

/// A method that others override, with what it overrides itself.
struct Contract {
    name: CString,
    overrides: Vec<i64>,
    /// The callers whose calls can run an override.
    callers: Vec<(i64, CString)>,
}

struct CallerSearch<'a> {
    graph: Graph<'a>,
    include_tests: bool,
    /// Many rows can share one contract, so each is read once. A node that
    /// is no function or method has none.
    contracts: HashMap<i64, Option<Rc<Contract>>>,
    found: Possibles<PossibleCaller>,
}

/// The callers that reach one of `implementations` through a method that it
/// overrides, such as the method of an interface.
pub(super) fn callers<'a>(
    graph: Graph<'_>,
    implementations: impl Iterator<Item = &'a Node>,
    include_tests: bool,
) -> Possibles<PossibleCaller> {
    let mut search = CallerSearch {
        graph,
        include_tests,
        contracts: HashMap::new(),
        found: Possibles::new(),
    };
    for implementation in implementations.filter(|node| node.is_callable()) {
        search.add(implementation);
        if search.found.truncated {
            break;
        }
    }
    let mut found = search.found;
    found.items.sort_by(|a, b| {
        let [a, b] = [a, b].map(|item| {
            (&item.implementation, &item.contract, &item.caller, item.id)
        });
        a.cmp(&b)
    });
    found
}

impl CallerSearch<'_> {
    fn add(&mut self, implementation: &Node) {
        let mut seen = HashSet::from([implementation.id]);
        let mut frontier = self.overrides(implementation.id);
        while let Some(id) = frontier.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(contract) = self.contract(id) else {
                continue;
            };
            frontier.extend(&contract.overrides);
            for (caller_id, caller) in &contract.callers {
                // A wrapper that passes the call on is no caller of its own.
                if *caller_id == implementation.id {
                    continue;
                }
                if self.found.items.len() == super::MAX_ROWS as usize {
                    self.found.truncated = true;
                    return;
                }
                self.found.items.push(PossibleCaller {
                    id: *caller_id,
                    caller: caller.clone(),
                    contract: contract.name.clone(),
                    implementation: display_name(implementation).to_owned(),
                });
            }
        }
    }

    fn overrides(&mut self, id: i64) -> Vec<i64> {
        let edges = self.graph.edges_from(id, c"OVERRIDE");
        self.found.incomplete |= !edges.complete;
        edges.iter().map(|edge| edge.target).collect()
    }

    fn contract(&mut self, id: i64) -> Option<Rc<Contract>> {
        if let Some(known) = self.contracts.get(&id) {
            return known.clone();
        }
        let contract = self.read(id).map(Rc::new);
        self.contracts.insert(id, contract.clone());
        contract
    }

    fn read(&mut self, id: i64) -> Option<Contract> {
        let Some(node) = self.graph.node_by_id(id) else {
            self.found.incomplete = true;
            return None;
        };
        if !node.is_callable() {
            return None;
        }
        let calls = self.graph.edges_to(id, c"CALLS");
        self.found.incomplete |= !calls.complete;
        let mut callers = Vec::new();
        for call in calls.iter() {
            let runs_override = can_run_override(call);
            if !runs_override && !is_unclear(call) {
                continue;
            }
            let Some(caller) = self.graph.node_by_id(call.source) else {
                self.found.incomplete = true;
                continue;
            };
            if self.include_tests || !edge_text::is_test_file(caller.path()) {
                if runs_override {
                    callers.push((caller.id, display_name(&caller).to_owned()));
                } else {
                    self.found.incomplete = true;
                }
            }
        }
        Some(Contract {
            name: display_name(&node).to_owned(),
            overrides: self.overrides(id),
            callers,
        })
    }
}
