# Which Tool

- Who calls X? Use `trace_path(direction="inbound")`.
- What does X call? Use `trace_path(direction="outbound")`.
- To find a symbol, use `search_graph(name_pattern=".*Name.*")`, then `get_code_snippet`.
- To find the lexicon term that documents a symbol, use `query_graph` on
  `MENTIONS` from `Section` to the symbol. See the "Link Lexicon Terms to Code"
  workflow in agent skill `lexicon-domain-lang`.
- For exact text, use `search_code`.
- For calls between services or repos, use `query_graph` with Cypher on
  `HTTP_CALLS`, `GRAPHQL_CALLS`, or `CROSS_*`. See the
  [Cypher Examples](../cypher-examples.md).
- For the effect of local changes, use `detect_changes()`.
- For dead code, use `search_graph(max_degree=0, exclude_entry_points=true)`.
- For a repo overview, use `get_architecture`.

`trace_path` needs exact names, so find them with `search_graph` first. Use
`direction="both"` when callers may live in another repo.

`search_graph(relationship="HTTP_CALLS")` filters nodes by degree; to see the
edges themselves, use `query_graph`.
