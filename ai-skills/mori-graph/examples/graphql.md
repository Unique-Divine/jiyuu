# GraphQL Query Examples

See [GraphQL Across Repos](../references/graphql.md) for how Mori links
clients to GraphQL fields.

## Questions to Ask

Run linking from each client with the server as target first ([setup.md](../workflows/setup.md)).

**Impact of changing a field**: which client code reaches `Query.perp.trades`?

```cypher
MATCH (c)-[r:GRAPHQL_CALLS]->(rt:Route {qualified_name: "__graphql__Query.perp.trades"})
RETURN c.name, c.file_path, r.operation LIMIT 100
```

Run it in each client project. In the server project, `CROSS_GRAPHQL_CALLS`
edges show the same callers from the server's side.

**Who uses a resolver**: from the handler to its Route, then to callers:

```cypher
MATCH (h)-[:HANDLES]->(rt:Route)<-[x:CROSS_GRAPHQL_CALLS]-()
WHERE h.name = "Trades" AND rt.qualified_name = "__graphql__Query.perp.trades"
RETURN rt.name, h.name, h.file_path, x.callers LIMIT 100
```

The provider stores caller records in `x.callers`, keyed by client project
and qualified name. Each record includes the caller's function and file.
The C query engine returns at most 511 bytes when projecting `x.callers`.
A larger caller map can appear as truncated JSON.

**Unused API surface**: server field Routes with no incoming cross-repo edge:

```cypher
MATCH (rt:Route) WHERE rt.qualified_name STARTS WITH "__graphql__"
RETURN count(rt)
MATCH ()-[:CROSS_GRAPHQL_CALLS]->(rt) RETURN count(DISTINCT rt)
```

Run both in the server project; the difference is the field Routes no linked
client reaches.

A field with no static caller may still be used by runtime-built queries or
other clients you haven't indexed; treat the list as candidates.

**Deprecated fields still in use**: list the deprecated Routes in the server
project, then look for callers of those names:

```cypher
MATCH (rt:Route) WHERE rt.deprecated = true
RETURN rt.qualified_name, rt.deprecation_reason LIMIT 100
MATCH ()-[x:CROSS_GRAPHQL_CALLS]->(rt:Route) WHERE rt.deprecated = true
RETURN rt.name, x.callers LIMIT 200
```

Check `get_graph_schema` if a query returns nothing, and
page through results.

A short first page once looked like missing GraphQL links.
