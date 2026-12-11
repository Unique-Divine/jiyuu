# Search Transactions and Events

Use `nibiru q search --schema` to see the current CLI schema without
contacting a node. Give `--node` a Nibiru BFT RPC endpoint. Historical
search uses HTTP or HTTPS, and live subscriptions use WebSocket.
Historical event search requires a node with the event index enabled.

The CLI parses and validates GraphQL locally. It translates `txs` to
`tx_search`, historical `events` to `event_search`, and live `events` to
WebSocket `subscribe`. Use `--gql` for inline requests, `--file` for a
document, or `--file -` for stdin. Pass variables as a JSON object with
`--variables`, and select a named operation with `--operation` when the
document contains several.

```bash
RPC=http://127.0.0.1:26657
WS=ws://127.0.0.1:26657
```

Set these to the RPC endpoints for the network being investigated. Replace
the example heights with the relevant bounds and the example addresses
with values from that network.

## Transaction Results

```bash
nibiru q search --node "$RPC" --gql '{
  txs(where: {height: {gte: 120, lte: 150}}, first: 10, page: 1, order: DESC) {
    nodes { hash height code gasUsed }
    totalCount
  }
}'
```

Read the `txs` array and `txsTotalCount` in the CLI response. Use
`where: {hash: "..."}` for a known hash or add an event group inside
`where.events` for a transaction that emitted a particular event.

```graphql
query ContractTxs($contract: String!) {
  txs(where: {
    height: {gte: 120, lte: 150}
    events: [{type: "wasm", attributes: [{key: "_contract_address", eq: $contract}]}]
  }) {
    nodes { hash code }
    totalCount
  }
}
```

Pass the actual Wasm contract address as the `contract` variable.
All transaction event groups must match. Each group matches one event
and can search only attributes marked for indexing. A result code of
`0` means the transaction succeeded.

## Historical Events and Cursors

Save the following as `events.graphql`. The example finds Sai fills that
carry a `trader` attribute. Use a range where Sai emitted more than one
fill to see cursor pagination, or remove the type and attribute conditions
to page across all events.

```graphql
query FillPage($after: String) {
  events(where: {
    height: {gte: 120, lte: 150}
    phases: [TX, END_BLOCK]
    type: "wasm-sai/perp/market_order_filled"
    attributes: [{key: "trader", exists: true}]
  }, first: 1, after: $after) {
    nodes { height phase txHash txIndex eventIndex attributes event }
    nextCursor
    coverage { minHeight maxHeight }
  }
}
```

```bash
first_page=$(nibiru q search --node "$RPC" --file events.graphql)
printf '%s\n' "$first_page" | jq .
cursor=$(jq -r '.eventsNextCursor // empty' <<< "$first_page")

if [ -n "$cursor" ]; then
  nibiru q search --node "$RPC" --file events.graphql \
    --variables "$(jq -nc --arg cursor "$cursor" '{after: $cursor}')"
fi
```

- `nextCursor` is the GraphQL field. `eventsNextCursor` is the CLI JSON key.
  Raw JSON-RPC uses `next_cursor`. Pass the opaque value back as `after`
  with the same filter and node. When the CLI returns `null`, pagination is
  complete. The cursor keeps the first page's upper height and can become
  invalid if a backfill changes coverage inside that window.
- `eventsRange` is the CLI output for `coverage`. It contains inclusive
  indexed height intervals, including heights with zero events. Treat an
  empty result as conclusive only for covered heights.
- `BEGIN_BLOCK`, `TX`, and `END_BLOCK` locate the event before transactions,
  in a transaction, or after transactions. Omit `phases` to search all three.
  Block-phase rows have null transaction metadata. A `TX` row can also
  lack its hash when the node indexed retained results without the block
  body. `eventIndex` is zero-based within the transaction or block phase.
- Use `eq` for a raw string, `jsonStringEq` for a decoded JSON string, or
  `exists: true` for key presence. Supply exactly one of these per
  condition. Conditions apply to the same event. `attributes` is the
  attribute object. `event` wraps it under the event type. Each object
  keeps the first stored value per key, even when a later value matched.
- A query can request both `txs` and `events`. Root aliases rename the
  corresponding array and metadata prefixes. For example, `fills: events`
  gives `fills`, `fillsNextCursor`, and `fillsRange` if selected.

## Live Events

```bash
nibiru q search --node "$WS" --gql 'subscription {
  events(blocks: true) { height time events { type } }
}'
```

To stream fills and cancellations for one trader, replace the example
address and run this on a network with Sai activity.

```bash
TRADER=nibi1REPLACE_WITH_TRADER_ADDRESS
nibiru q search --node "$WS" \
  --variables "$(jq -nc --arg trader "$TRADER" '{trader: $trader}')" \
  --gql 'subscription TraderOrders($trader: String!) {
    events(blocks: true, any: [
      {type: "wasm-sai/perp/market_order_filled",
       attributes: [{key: "trader", eq: $trader}]}
      {type: "wasm-sai/perp/market_order_cancelled",
       attributes: [{key: "trader", eq: $trader}]}
    ]) {
      height time events { phase txHash event }
    }
  }'
```

`any` is OR across selectors. Each selector requires an event type and
applies its conditions to one event. `blocks: true` emits a block tick even
when `events` is empty. A matching transaction can produce a separate
frame at the same height with `time: null`. Omit `blocks: true` to receive
only matches. The CLI outputs one JSON object per frame until Ctrl-C or
disconnect. For recovery, resubscribe and use historical event search to
check covered heights since the last processed frame. Live filters have no
height bounds or persistent replay cursor.

## What the Node Stores

The node's KV transaction index, `tx_index.db`, stores transaction results
by hash and secondary keys for height and indexed attributes.
`event_search_v1.db` stores individual committed events and covered height
ranges under the node's data directory. Its event positions include height,
phase, transaction index, and event index. The node keeps the active
subscription and its filter in memory for the connection.

For additional examples and storage details, see the
[Nibiru CLI search guide](https://github.com/SaiDotFun/nibiru/blob/main/docs/dev/cli/search.md)
and [ADR 112](https://github.com/SaiDotFun/nibiru/blob/main/bft/docs/architecture/adr-112-indexed-event-search-and-live-filters.md).
