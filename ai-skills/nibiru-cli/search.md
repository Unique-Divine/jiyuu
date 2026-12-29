# Search Transactions and Events

Use `nibiru q search --schema` to see the current CLI schema without
contacting a node. Give `--node` a Nibiru BFT RPC endpoint. Historical
search uses HTTP or HTTPS, and live subscriptions use WebSocket.
Historical event search requires a node with the event index enabled.

The CLI parses and validates GraphQL locally. It translates `txs` to
`tx_search`, historical `events` to `event_search`, and live `events` to
WebSocket `subscribe` with a structured `filter`. The node receives
JSON-RPC and sends its RPC result shape. The CLI applies the GraphQL field
selection after the response arrives, so selecting fewer fields trims CLI
output. Use `--gql` for inline requests, `--file` for a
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
  complete. The raw RPC uses `cursor` as the continuation input and omits
  `next_cursor` at the end. The token stores the last returned event
  position, the first page's upper height, and fingerprints of the filter
  and covered intervals. New blocks above that height stay out of the
  current search. A backfill inside the window can invalidate the cursor.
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

### Interpret Empty Results and Cursor Errors

| What You See | What to Check |
| --- | --- |
| `events: []` with coverage spanning the requested range | The covered heights had no matches. Check the event type and attribute encoding if you expected one. |
| `events: []` with an empty or partial `eventsRange` | The index may be catching up or the node may lack retained history. Check a node whose coverage spans the requested heights. |
| `event search indexing is disabled` | The RPC node has no historical event index available. Query a node that retains ABCI responses and serves `event_search`. |
| `event index coverage changed; start a new search` | Drop `after`, restart with the same bounded filter, and deduplicate previously processed events. |
| `event search cursor does not match the query` | Check that the filter and node match page one. Restart from page one when changing either. |
| A null transaction hash or index | Check `phase`. Both fields are null for block-phase events. A `TX` row keeps its index even if the original block body was unavailable and the node could not recover its hash. |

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
applies all of its conditions to one event. The event bus first rejects
notifications that cannot match. The subscriber checks each candidate event
and emits it once, even if it matches several selectors.

`blocks: true` emits one block tick with the block timestamp and any
matching block-phase events. The `events` array is empty if none match.
A matching transaction arrives in a separate frame at the same height
with `time: null`. Omit `blocks: true` to receive only matching frames.
The CLI outputs one JSON object per frame until Ctrl-C or disconnect.
Include `txIndex` and `eventIndex` in the live selection if you need to
merge frames with historical results.

### Recover After a Disconnect

Live filters accept no height bounds. The node keeps subscriptions in memory
for the WebSocket connection. The stream has no replay cursor.

1. Resubscribe with `blocks: true` and buffer the new frames. Note the
   height of the first block tick at or above the last processed height.
2. Run historical `events` queries from the last processed height through
   that tick's height, inclusive. Run one historical query per live
   selector using the same type, phase, and attribute conditions.
3. Page through each result. Verify that `eventsRange` covers the full
   interval. If the index is behind, retry the missing range when it catches
   up. If responses are missing, use a node with the needed history before
   marking the range complete.
4. Merge the historical rows with buffered frames and deduplicate within the
   chain by `height`, `phase`, `txIndex`, and `eventIndex`. The inclusive
   overlap recovers other events at a height you had only partly processed.

### Use a Raw WebSocket Query

Send this JSON-RPC message to the BFT RPC path `/websocket` from a
WebSocket client. Replace the example address in both conditions. Parentheses
group the two alternatives. Without them, `AND` binds more tightly than `OR`.

```json
{
  "jsonrpc": "2.0",
  "method": "subscribe",
  "id": 1,
  "params": {
    "query": "tm.event='NewBlockEvents' AND (wasm-sai/perp/market_order_filled.trader='nibi1...' OR wasm-sai/perp/market_order_cancelled.trader='nibi1...')"
  }
}
```

The legacy string subscription sends the full notification payload by
default. Use the GraphQL live operation for structured same-event matching
and frames containing the matched events. Indexed `tx_search` and
`block_search` string queries only accept AND.

## What the Node Stores

Both databases live under the node's configured data directory.
The Nibiru node defaults to Pebble and can use a configured backend.

- With the KV transaction indexer, database `tx_index.db` maps each
  transaction hash to its protobuf-encoded result. Secondary keys map
  heights and attributes marked for indexing to transaction hashes.
- Database `event_search_v1.db` stores individual committed events as JSON
  keyed by a versioned position. The position sorts by height, phase,
  transaction index, and event index. Begin-block events sort before
  transaction events, followed by end-block events. The stored attribute
  array retains occurrences of repeated keys.

For historical event lookup, the node chooses one index prefix. It prefers
the first `eq` or `jsonStringEq` condition, then the event type, then an
attribute name for a presence check. With no usable prefix condition, it
scans event records within the selected heights. It loads each candidate
event and checks the whole filter. An exact-value match on one event and a
second condition on another event do not satisfy the same selector.

The node catches up from retained, committed ABCI block results. It writes
events, secondary keys, and indexed height coverage in a single database
batch per height. A height with no events still contributes to coverage.
Missing or unreadable results leave gaps, and coverage can lag the chain
head. Retained results can supply transaction events even if the original
block body is unavailable. A node with `discard_abci_responses` enabled
does not start the historical event index.

The node keeps the active subscription and its canonical filter key in
memory. Neither database stores the GraphQL document or subscription.

For additional examples and storage details, see the
[Nibiru CLI search guide](https://github.com/SaiDotFun/nibiru/blob/main/docs/dev/cli/search.md)
and [ADR 10](https://github.com/SaiDotFun/nibiru/blob/main/spec/10-indexed-event-search-and-live-filters.md).
