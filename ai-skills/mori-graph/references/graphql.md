# GraphQL Across Repos

Requires Mori ([setup.md](../workflows/setup.md)). An upstream Codebase Memory build names
client routes by operation only and has no server side, so it can't link a
client query to a resolver.

## How the Link Works

Both sides are keyed by **field path**, which comes from GraphQL itself:

```text
server: schema files (.graphql, .graphqls)    client: operation text
  type Query { perp: Perp! }                    query OpenTrades {
  type Perp { trades(...): [PerpTrade!]! }        perp { trades(...) { id } } }
        |                                               |
Route __graphql__Query.perp          <--- GRAPHQL_CALLS (field_path "perp")
Route __graphql__Query.perp.trades   <--- GRAPHQL_CALLS (field_path "perp.trades")
        ^ HANDLES                          CROSS_GRAPHQL_CALLS after linking
perpResolver.Trades (gqlgen) or the schema Field
```

- **Server routes** come from schema files: each root field
  (`Query`, `Mutation`, `Subscription`) and one level below it. Route props
  hold the declared type and `deprecated` with its reason.
- **Handlers:** for gqlgen servers, the resolver method answering the field
  (type `Perp`, field `trades` → `perpResolver.Trades`), with ownership read
  from `gqlgen.yml`. Fields bound to struct members, and non-gqlgen servers,
  fall back to the schema `Field`.
- **Client edges** come from operation text: string literals, template
  literals, Python triple-quoted strings, codegen `graphql()` documents,
  module constants, and `{ query }` objects passed to any function.
- **Not linkable:** queries assembled at runtime from field lists, and SDK
  calls that hold no GraphQL text (for example `client.user(args, fields)`).
- **Full indexes only for route changes:** editing a schema, resolver, or
  `gqlgen.yml` triggers a full rebuild on reindex, which the incremental path
  handles automatically.

Route props (`deprecated`, `deprecation_reason`, `schema_type`, `source`) are
queryable fields.

See [GraphQL Query Examples](../examples/graphql.md) for field impact,
resolver callers, unused fields, and deprecated fields.
