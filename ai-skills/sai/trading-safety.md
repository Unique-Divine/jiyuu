# Trading Safety

Use this workflow when a person asks to trade with their Sai funds. For a
new strategy, suggest a [paper run](workflows/paper-trading.md) before the
first live trade. Paper trading omits borrowing fees. Use the live
confirmation steps when the person decides to trade live.

## Preview, Confirm, and Follow a Live Trade

1. **Select the account and network.** Read connected accounts with
   `sai auth list` or tool `auth_list`. For the CLI, read the Keeper URL
   with `sai config get keeper.endpoint` and pass the same `--endpoint URL`
   and `--as ADDR` on both calls. For MCP, pass the same `addr` to both tools
   and [verify the server's network](mcp.md#register-the-server). Repeat the
   network check after a reconnect. Trade IDs are scoped to the account and
   network. Pinning an account leaves the active account in place. Use
   `sai auth use` or tool `auth_use` only when the person asks to change it.
2. **Preview the exact trade.** Run the CLI trade command with `--dry-run`
   or call tool `preview` with the matching `action`. Check that the preview
   names the intended account. If `estimates.execution.status` is
   `would_be_rejected`, say the preview predicts rejection, show the reason,
   and stop. An accountless preview can be informational and
   return `recovery.action: "connect_and_preview"`. Have the person
   [connect their account](cli.md#connect-an-account), then preview again
   for that account. For other missing digests, follow the reported
   recovery instructions before asking for approval.
3. **Get explicit confirmation.** Show the account, network name, trade
   terms, and the preview's execution outcome from `estimates.execution.status`.
   If the preview cannot estimate the outcome, say so. For `would_liquidate`,
   say that Perp would liquidate the entire position at the observed oracle
   price, even if the request is a partial close. Show any available fees and
   liquidation price, and explain the [fill bound](#show-the-fill-bound) and
   its status.
   For a partial close, show the quoted reduction, `collateral.beforeUsd`,
   `collateral.afterUsd`, and the quoted notional. Label it as an estimate
   if `quote.closedNotionalIsEstimate` is true. If
   `quote.marginChangeIsEstimate` is true, explain that after-hours guard
   fees can change the margin amount. Wait for an explicit yes.
   If approval was delayed or the market moved, request a fresh preview
   before submitting. Ask for confirmation again if the terms or estimates
   changed. A position can approach liquidation while its close digest
   stays valid.
4. **Submit the approved preview.** Keep the same account, endpoint, and
   arguments. Replace `--dry-run` with `--preview-digest DIGEST` in the CLI,
   or pass the digest as `preview_digest` to the matching
   [MCP trade tool](mcp.md#tools). For a market open, pass the preview's
   `referencePrice` as CLI flag `--price` or MCP argument `reference_price`. For a limit or stop open, keep the
   original trigger. If the preview changes, get a new confirmation.
5. **Follow the same intent key.** An `accepted` result means Keeper
   admitted the request. Use `sai intent wait ADDR --key KEY` against the
   same endpoint, or call tool `intent_wait` with `key` and `addr`. CLI
   flag `--wait` submits once and follows the key in the same command.
   When Keeper confirms placement of a limit or stop order, the outcome
   is `placed`. Its fill can happen later. After transport errors or
   timeouts, [reconcile the original key](#unknown-intents) before retrying.

### CLI Example

Preview a BTC market long for the connected account. Replace `KEEPER_URL`
and `ADDR` with the selected endpoint and account.

```bash
sai --endpoint KEEPER_URL --as ADDR trade open --market BTC --side long \
  --type market --amount 2 --leverage 2 --slippage 1 --dry-run
```

After confirmation, substitute `previewDigest` and `referencePrice` from
that dry run in the submission.

```bash
sai --endpoint KEEPER_URL --as ADDR trade open --market BTC --side long \
  --type market --amount 2 --leverage 2 --slippage 1 \
  --preview-digest DIGEST --price REFERENCE_PRICE --wait
```

### MCP Example

Pass these arguments to tool `preview`, replacing `ADDR` with the
selected account.

```json
{"action":"open","addr":"ADDR","market_id":"BTC","side":"long","order_type":"market","amount":"2","leverage":"2","slippage":"1"}
```

After confirmation, call `trade_open` with the same arguments except
`action`, plus `preview_digest` and `reference_price` from the preview. Then
call `intent_wait` with its returned intent key and the same account.

### Recover From a Changed Preview

`PREVIEW_MISMATCH` and `PRICE_MOVED` stop submission. Discard the old
digest. If the error provides a replacement `preview` with a digest,
show it and obtain confirmation again. For `PREVIEW_MISMATCH`, this is
`quoteStatus: "available"` with `recovery.action: "confirm_preview"`.
An unavailable quote uses `request_preview`. Address the cause and request a
fresh preview if it still makes sense to trade.

## What the Preview Digest Binds

Sai rebuilds the trade at submission and verifies the preview digest.
It binds the account and intent, the verified chain and contract route
when applicable, and the confirmed reference price for a market open.

For position changes, Sai also binds the applicable quote inputs. A partial
close binds the close percentage, starting collateral, reduction amount,
and leverage inputs, including the after-hours cap. A change to USD
estimate availability or estimate status can require confirmation again.
A tick in the collateral/USD price can update the USD estimate without
changing the digest. A margin change binds the margin quote, including
starting collateral, stored leverage, and the effective leverage inputs.
Leverage changes also bind the starting collateral when applicable.

## Show the Fill Bound

A confirmed market open applies the slippage percentage twice.

1. At submit, Sai refreshes the price. A move beyond the allowed slippage
   from the confirmed reference returns `PRICE_MOVED`.
2. At execution, Perp applies slippage around the refreshed price carried
   in the intent as `intentPrice`.

Show the preview's `estimates.worstCaseFill`. With reference `R` and
slippage fraction `s`, the worst fill is `R × (1 + s)²` for a long and
`R × (1 − s)²` for a short. A long confirmed at 60,000 with 1% slippage
can pass the quote check at 60,600 and fill at 61,206. For a ceiling
`C`, round `s ≤ sqrt(C / R) − 1` down. For a floor `F` on a short, use
`s ≤ 1 − sqrt(F / R)`.

For limit and stop opens, Perp checks the stored trigger and then applies
slippage around it once. A long with a trigger of 100 and 1% slippage can
fill up to 101. A stop can miss its fill when the oracle gaps past that
bound. Full and partial close intents carry no slippage limit.

## Reading the Estimates

CLI dry runs and MCP previews return the `estimates` object.

| Field | Inputs and precision |
| --- | --- |
| `fees.amountUsdc` | Perp's decimal fee rates and $1 per USDC. Perp floors each component to six-decimal USDC base units. Opens and closes show undiscounted execution fees. The `excludes` list names omitted costs and discounts. |
| `liquidationPrice.price` | Perp's 90% PnL threshold and two 5% liquidation fee components, floored separately. Opens use the reference or trigger as the entry and deduct the estimated opening fees from collateral. Position changes use the stored entry price and the projected collateral and leverage. The estimate excludes accrued borrowing fees. |
| `worstCaseFill.price` | Keeper's market price, the supplied CLI market reference, or the order trigger. Perp rounds each slippage distance down to 18 decimal places. The `side` field identifies an upper bound for a long or a lower bound for a short. |

The `observedAt` field gives the UTC time the CLI or MCP server read a
price. Oracle publication can predate that read. User-supplied references
and triggers have no observation timestamp. The fixed USDC price also
has no observation timestamp.

Show `unavailable` when a required input is missing or quoted collateral or
leverage falls outside market limits. An `unbounded` fill has
no advance price limit. A full close leaves no liquidation price. When the after-hours guard is inactive,
TP/SL changes leave the liquidation price unchanged, and margin and leverage
updates have no fill price. With an active or unverified guard, the preview
reports fees and liquidation as unavailable. Full and partial close previews check Perp's live threshold with borrowing
fees. The execution status `would_liquidate` means Perp would close the
entire position at the observed oracle price. A price beyond the market
group's freshness limit produces `would_be_rejected` for immediate
settlement. Queued closes and position changes use a fresh oracle update,
so a stale tick leaves their estimates unavailable and does not block them.
When Sai cannot verify the market oracle for an immediate change, the
preview omits the digest. For a partial close that draws on remaining
collateral and exceeds the leverage cap, the resulting liquidation price
stays unavailable until settlement.

The `estimates` object is informational. If its figures affect the person's
decision, refresh the preview and confirm the updated figures.

## Position Changes and Cancellations

Use each command's `--help` for its arguments. Preview position changes
for the account and trade ID you will submit.

- **Partial close.** CLI command `trade partial-close ID --percent PERCENT`
  and tool `preview` with `action=close` and `percent` read the live Perp
  position. Pass the same `percent` to tool `trade_close`. The quote values
  USDC at $1. When effective leverage is unavailable, Sai uses stored leverage
  for the estimate and omits the digest. Keeper sends the collateral delta to Perp. The executed notional
  can differ as position state and price change. The after-hours guard can
  reduce the position before the requested slice settles.
- **Margin and leverage.** `trade margin ID --direction add|remove --amount USDC`
  quotes a target leverage from live state and the applicable after-hours cap.
  Perp determines the actual margin movement at execution. For a margin
  add, `--max-collateral-usd` caps the quoted total collateral by reducing
  the quoted add as needed. Keep the same cap on submission. Use
  `trade leverage ID --leverage VALUE` to choose the target leverage directly.
- **Cancel an order.** Use CLI command `trade cancel ID`. In MCP, call tool
  `preview` with `action=cancel`, get confirmation, then call tool
  `trade_cancel`. Sai checks that the order is pending. If the order fills
  after that check, Perp can close the filled position at market. Say so
  before the person confirms. Tool `trade_close` closes open positions only
  and refuses `cancel_order: true`.

### Direct CLI Submission Reference

The CLI also accepts trade submissions without a digest. In that form,
a partial close computes the collateral reduction from the position at
submit. A margin change computes the target leverage at submit. Perp
checks execution-time prices for immediate changes. Agents use the
confirmed-digest workflow above for live submissions.

## Unknown Intents

Sai records an intent's identity before sending it. If the request times
out or the connection fails, look up a missing key with `sai intent local ADDR`
or tool `intent_status` with `view=local`. On `OUTCOME_UNKNOWN`, keep checking
the same key and account against the original Keeper endpoint.

- A local unknown intent can block new trades on the account. An intent
  marked `not_sent` failed before the request left the machine and does
  not block. When Keeper has no record of the key five minutes after
  submission, Sai can mark it `absent` and allow trading again. A delayed
  admission can still appear.
- Keeper can confirm success before trade history is indexed. Treat that
  as a confirmed outcome and check the same key later for additional
  receipt fields. See the [Keeper outcome mapping](https://github.com/SaiDotFun/open-sai/blob/main/docs/intent-outcomes.md).
- The receipt's `requestTxHash` identifies the submission. For a next-oracle
  fill, cite `execution.block` and the `fill` object. Close fills can include
  `fill.realizedPnl`. Sai adds `positionNow` and cumulative `positionFeesUsd`
  when they are available. A placed order can include `orderId`. Receipts
  value USDC at $1 and add USD fields when the base-unit amounts are available.
- Tool `trade_open` can return `RECENT_OPEN_PENDING` while a recent open
  is unknown or accepted. Check it with `intent_status`. Set
  `allow_concurrent_open` only when the person confirms another open.
- Read local events with `sai logs tail --event intent` or
  `sai logs tail --event keeper.request`. Use Keeper's intent record
  to determine the outcome. `sai doctor` can resolve some unknown intents
  by reading Keeper. See [Logs](cli.md#logs) for event fields.

## CLI Errors and Exit Codes

Finite JSON commands report errors on stdout in an `error` object. Check
`code`, `message`, `retryable`, `hint`, and `intentKey` when present.
A live intent wait, including a live trade with `--wait`, can write its
JSON recovery record to stderr if stdout closes early or an interrupt
prevents the write. Read both streams for the record with the intent key
and outcome. Live watches keep JSON lines on stdout and write a terminal
error to stderr before exiting nonzero. See
[Native CLI Output](https://github.com/SaiDotFun/open-sai/blob/main/docs/cli-output.md)
for formats and exit codes.

Exit 4 indicates rejection or a request that was never sent. A revised
trade needs a fresh preview and confirmation. Exit 5 means the outcome is
unknown. Check the same key before retrying. Exit 6 requires sign-in.
For MCP failures, read the top-level `code` and follow the same recovery
for `NOT_SENT`, `ADMISSION_REJECTED`, `OUTCOME_UNKNOWN`, `SIGNED_OUT`,
and `SESSION_EXPIRED`.

## Session Handling

Keep the session token out of the chat, files you inspect, and command
arguments. The person runs the account-bound `sai auth import` command or
`sai auth login NAME` in their own terminal. See
[Connect an Account](cli.md#connect-an-account) for the import command,
session permissions, and renewal.
