# Working on Mori Itself

Mori's source is `mori/` in the Jiyuu repository. The Rust binary links the
C graph engine. The graph UI is written in TypeScript. Run `just grammars`
in `mori/` to fetch the pinned Tree-sitter grammars. `mori/README.md` covers
the build, tests, and releases. https://github.com/Unique-Divine/jiyuu

## Understand It With Itself

Index the checkout as its own project, excluding the grammars:

```sh
cd ~/jiyuu/mori   # your Jiyuu checkout
echo "/internal/cbm/vendored/" >> .cbmignore
echo /mori/.cbmignore >> "$(git rev-parse --git-path info/exclude)"
mori cli --quiet index_repository --repo_path "$PWD"
```

Then ask the graph: "who calls `find_route_handler`", "trace
`emit_graphql_edge`".

See [Where GraphQL Support Lives](../references/tool-source.md#where-graphql-support-lives)
for the source file map.

## Build and Test

Run these from the Jiyuu root:

```sh
just --justfile mori/justfile grammars
just mori-rs-build                    # target/release/mori
just mori-rs-check-linked             # Rust tests with the C engine linked
just --justfile mori/justfile test-graphql-rust
```

- GraphQL client edges in tests need a fixture of more than 50 files to
  exercise the parallel path, and a smaller one for the sequential path.
- Test a dev binary against real repos with a separate cache, so the live
  index and daemon are untouched:
  `MORI_CACHE_DIR=/tmp/mori-dev MORI_RUNTIME_DIR=/tmp/mori-dev-rt target/release/mori cli ...`
