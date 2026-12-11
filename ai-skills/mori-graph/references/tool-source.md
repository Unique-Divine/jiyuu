# Working on Mori Itself

Follow the [Mori source workflow](../workflows/tool-source.md).

## Where GraphQL Support Lives

| File | Role |
| --- | --- |
| `src/discover/language.c` | File extensions per language (`.graphqls`) |
| `internal/cbm/extract_defs.c` | Schema types, fields, return types, `@deprecated` |
| `internal/cbm/extract_calls.c` | Operation text from call arguments and constants |
| `internal/cbm/service_patterns.rs` | Client library names, operation parser, and field paths |
| `src/pipeline/pass_route_nodes.c` | Server Route discovery and C graph adapter |
| `src/pipeline/graphql_ffi.rs`, `gqlgen.rs`, `route_writer.rs` | GraphQL Route planning, resolver selection, and metadata |
| `src/pipeline/pass_parallel.c`, `pass_calls.c` | Client `GRAPHQL_CALLS` edges (large and small repos) |
| `src/pipeline/graphql_link.rs` | Match GraphQL operations to indexed providers |
| `src/pipeline/pass_cross_repo.c` | Cross-repo persistence and C graph adapter |
| `src/pipeline/pipeline_incremental.c` | When an edit forces a full rebuild |
