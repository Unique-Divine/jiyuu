---
name: mori-graph
description: Code graph for cross-repo context. Use Mori, a local code graph and code memory served as MCP server mori-graph (Tree-sitter parsing, LSP-style call resolution), for structural and cross-repo questions; install it from Mori releases with mise, index repos and architecture decision records (ADRs), and link GraphQL clients to gqlgen resolvers across repos. Triggers on who calls this, what does X call, trace a call chain, impact analysis, which client uses this API field or resolver, unused or deprecated API fields, cross-repo links, dead code, graph query syntax, Cypher examples, index a repo, .cbmignore, reindex, cross-repo intelligence, installing or upgrading Mori, and working on the Mori source in jiyuu/mori.
---

# Mori Graph

Mori indexes repositories into a local graph (SQLite) and answers structural
questions through MCP tools: who calls a function, what a change affects,
which document section explains a symbol, and how services in different repos
call each other. It parses with Tree-sitter, resolves calls with typed,
LSP-style resolution where the language allows, and keeps the graph between
sessions as code memory. A graph query costs far fewer tokens than reading
files, but it's a lead, not proof: confirm material claims in source.

Mori lives in `mori/` of https://github.com/Unique-Divine/jiyuu and ships as
`mori/v*` releases. It carries GraphQL cross-repo linking (a GraphQL client
operation links to the gqlgen resolver that answers it). The MCP server key
is `mori-graph`, so the tools are `mcp__mori-graph__search_graph` and so on.
Use the `mori` executable from the published archive. Mori 0.13.1 uses
`codebase-memory-mcp` for rollback.

## Which Page to Read

- Install, upgrade, register, index, or link repositories. Read the
  [setup workflow](workflows/setup.md).
- Choose a tool for calls, symbols, exact text, impact, dead code, or a
  repository overview. See [Which Tool](references/tools.md).
- Look up GraphQL Routes, handlers, client edges, and field properties. See
  [GraphQL Across Repos](references/graphql.md).
- Ask which clients use a field or resolver, or look for unused or deprecated
  fields. See [GraphQL Query Examples](graphql-examples.md).
- Query HTTP calls, GraphQL calls, or route handlers. See
  [Cypher Examples](cypher-examples.md).
- Write, update, or verify an architecture decision record with Mori. Follow
  [Architecture Decision Records](workflows/adrs.md).
- Follow the [Mori source workflow](work-on-mori.md). See
  [Where GraphQL Support Lives](references/tool-source.md#where-graphql-support-lives)
  for the source file map.

## Start of a Task

1. `list_projects`: pick the project whose `root_path` contains the working
   directory and pass its `name` as `project`, never a folder name.
2. `index_status` for that project. A stale or missing index answers wrong;
   reindex first (see [setup.md](workflows/setup.md)).
3. Choose an evidence tier (below), then query.

## Evidence Tiers

- **Scout:** a quick positive lookup. Results are provisional; never claim
  absence or completeness from it.
- **Verify (default):** targeted searches, the relevant trace directions,
  snippets for every material claim, all result pages.
- **Audit:** a bounded scope checked completely, both call directions, with
  remaining gaps stated.
- **Every tier:** call `check_index_coverage` with the evidence paths before
  relying on the graph. For a "nothing uses this" claim, also include the
  scope. Partial, skipped, or stale coverage means read the source.

## Results Are Paged

`search_graph` returns 50 per page and `query_graph` stops at an output
budget; both report `has_more`. Page until done before counting or claiming
absence.

## Delegating

Query the graph in the parent first, then pass the child the project name,
index freshness, exact symbols and paths, findings, and open questions. A
child without the MCP tools works from that evidence and reads source; it
must not claim graph results it didn't get.
