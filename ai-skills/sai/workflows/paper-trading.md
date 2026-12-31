# Paper Trading

Paper trading uses public Keeper prices and a simulated balance. The local
engine fills orders without signing or sending transactions on chain.

## Start a Paper Run

Start a run with command `sai paper init` before submitting a paper trade.
Use the custom-capital form instead when you want to set the starting balance
or relay delay. Once a run exists, use `paper reset` to settle it and start
another. The old run stays in the journal.

```bash
sai --as local paper init
# Alternatively, for the first run:
# sai --as local paper init --capital-usd 5000 --relay-delay-blocks 3
sai --as local paper runs
```

Paper trades require no sign-in, preview, or digest. Use `--as local` for a
standalone simulation. It bypasses the account store. Without that option,
Sai may read the store to resolve the active or explicitly selected EVM
account. Sai uses `local` by default only when the store contains no accounts.
If the store has accounts and none is active, pass `--as ADDR` or `--as local`.
Paper makes public requests even when you select a connected account.

Keeper HTTP supplies the price snapshot, and the engine uses the configured
Keeper HTTP and WebSocket endpoints. Sai reads chain parameters through the
selected LCD. Mainnet is the default. Keep Keeper and LCD on the same chain
and use a separate `SAI_HOME` profile for each network. Runs are keyed by
account and run ID.

A run starts with its own simulated balance and relay delay. Reports cover
that run unless you select another with a supported `--run` or `--all-runs`
option. Commands `paper fund` and `paper withdraw` record cash flows
separately from profit.

Run `sai config list --paper` to see the settings. Defaults are
`paper.capital_usd = 10000`, `paper.relay_delay_blocks = 2`, and
`paper.engine_idle_minutes = 30`. Use `sai config set paper.relay_delay_blocks 3`
to change the default for the next run. The engine reads its idle timeout
when it starts.

Finite JSON success records include `mode: "paper"`, `account`, and
`runId`, which can be null. CLI failures can return just an error envelope.
See the [native CLI output guide](https://github.com/SaiDotFun/open-sai/blob/main/docs/cli-output.md).

## Placing Paper Trades

Use `sai paper trade open --help` and the help for each paper trade command
to check its flags. For `open`, use `--price` as the limit or stop trigger.
A market order gets its reference price from Keeper, with newer recorded
oracle writes used when available. Pass `--reason TEXT` to record why you
placed or changed an order.

The CLI returns after journaling the request and ensuring the engine is
running. Add `--wait` to poll for a terminal outcome for up to 60 seconds.
Some changes, including TP/SL, leverage, margin, and order cancellation,
can finish immediately. Use `sai paper intent wait KEY --timeout N` to
wait up to `N` seconds on an existing key. For a worked example, see
[Rest a Limit Order and Cancel It](#rest-a-limit-order-and-cancel-it).

The [live confirmation workflow](../trading-safety.md#preview-confirm-and-follow-a-live-trade)
applies when the person wants to trade real funds.

## How Paper Fills Work

The engine reads every oracle write for the markets it watches. A relay delay
of `R` blocks stands in for the time a live intent takes to reach the chain.

- **Market orders** fill at the first oracle write more than `R` blocks after
  the order. If that price is past the
  order's `--slippage` from the reference price, the order does not fill and
  the journal records the slippage reason.
- **Limit and stop opens, take-profit, and stop-loss** fire only when the
  price crosses the trigger and the crossing still holds `R` blocks later.
  The simulator books the fill at the trigger price. For example, a paper
  buy stop at 100 books an entry at 100 when the oracle reaches 105 and
  stays above the trigger through confirmation. A live fill starts from
  the execution oracle price and applies price impact. It can miss the
  fill if it exceeds the slippage bound. Booking 100 after a gap to 105 can
  make a paper long look more profitable than the live trade. A one-block
  dip that recovers before the delay ends does not fill.
- **TP and SL arm after placement.** They count only prices written after the
  open or the last TP/SL change, so a TP/SL set at open cannot fire on the
  opening price.
- **Liquidation** is checked first on every write, with no arming wait. When
  liquidation and a stop-loss cross on the same write, the position is
  liquidated.
- **Fees** use the opening, closing, and trigger rates from the selected
  chain's Perp contract. Liquidation charges the liquidation fee and pays out nothing.
- **Other live costs are left out.** Paper omits price impact, the profit fee
  (5% of profit after costs), and the rapid-close fee on profitable closes
  within 300 blocks. Live profit can be lower than paper profit. Say so when
  you report paper results.
- **Profit cap.** As in the Perp contract, a position's profit is capped at
  900% of its collateral. The engine caps the take-profit at the price that
  would realize that amount.
- **Borrowing fees are omitted.** On a live position, they build up while it
  is open and move the liquidation price toward the entry price. A paper
  position can show more profit and liquidate later than the live one.
  [SaiDotFun/open-sai#303](https://github.com/SaiDotFun/open-sai/issues/303)
  tracks borrowing fees and borrowing-inclusive liquidation.

Known gaps in the engine and reports are tracked in
[SaiDotFun/open-sai#316](https://github.com/SaiDotFun/open-sai/issues/316).

## Positions and Results

```bash
sai paper account overview      # cash, positions, pending orders
sai paper account positions     # entry, liquidation, time open
sai paper account balances      # capital, cash, margin, equity
sai paper account history       # closed positions in this run
sai paper orders                # resting orders; --all adds done ones
sai paper fills --market BTC    # every fill and non-fill
sai paper pnl --by market       # also: day, position
sai paper equity --interval 1h  # equity curve; default 1d
sai paper stats --since 2026-12-01
sai paper compare RUN_A RUN_B
```

- `stats` reports `tradesSubmitted`, `startingCapitalUsd`, `capitalInUsd`,
  `returnPct`, max drawdown, win rate, average win and loss, `holdTime`
  (average, median, and a distribution), `feesUsd`, `liquidations`, and
  `fillSlippageUsd`, the signed cost of the relay delay on market fills. A
  favorable fill can offset an adverse one.
- `stats`, `pnl`, `equity`, `compare`, `export`, and `verify` take `--since`
  and `--until`, as an RFC 3339 time or a UTC date, to report a window.
- `compare` takes two or more run IDs from `sai paper runs`.

## Audit the Journal

```bash
sai paper journal                      # this run; --run ID or --all-runs
sai paper verify
sai paper export --format csv --out ./paper-export
sai paper intent local
```

- `verify` replays the journal and recomputes balance, realized PnL, and
  fees. Check `ok` and `mismatches`. Its `unchecked` list names what the
  journal alone cannot confirm, such as oracle fill timing.
- `export` writes four files for the journal, fills, closed positions, and
  equity. JSONL is the default format. With `--format csv`, the files are
  `journal.csv`, `fills.csv`, `closed-positions.csv`, and `equity.csv`.
  Without `--out`, Sai creates a directory under the paper data directory.
- The append-only journal is `$SAI_HOME/paper/journal.jsonl`, defaulting to
  `~/.sai/paper/journal.jsonl`. Each JSON line names its `account` and
  `runId`. The CLI command `paper journal` lists account events. The raw
  JSONL also contains engine `gap` records for interruptions in price
  coverage. `paper verify` counts gaps that overlap its report window in
  `eventsChecked` and flags the missing price coverage in `unchecked`.
  This can give `verify` a higher count than `paper journal`. Use local
  tools to read the file and leave writes to Sai.

## The Engine and the Price Tape

The first paper trade starts the engine in the background. It exits after
`paper.engine_idle_minutes` with no open positions or resting orders. Leave
it running while positions or orders are open so it can evaluate fills,
triggers, and liquidations.

```bash
sai paper engine status
sai paper engine start
sai paper engine logs --follow
sai paper engine stop
sai paper tape list
```

The engine writes the oracle updates it sees to dated JSONL files under
`$SAI_HOME/paper/prices/`. Command `paper tape list` shows recorded days,
markets, and write counts. To record prices in the foreground, run
`sai paper tape record BTC ETH`. Omit the market arguments to record every
market. Press Ctrl+C to stop gracefully and get the recording result.

Only one engine or recorder can hold a profile's lock. Stop the engine
before recording in that profile, or record in a separate `SAI_HOME` with
the same network settings while the engine keeps trading.

Commands `sai paper watch`, `sai paper replay`, and `sai paper view` appear
in help and report that they are not built yet. Track
[watch and replay](https://github.com/SaiDotFun/open-sai/issues/301) and
[view](https://github.com/SaiDotFun/open-sai/issues/302) in open-sai.

## Example Session

Use Bash and `jq`. Run each block in the same shell so commands keep using
the same temporary `SAI_HOME`.

### Open a Market Position With TP and SL

In Sai 0.4.1, a paper trade on a market without its own leverage cap, such as
BTC or ETH, fails with `Paper market parameters are unavailable`. This example
uses DOGE and AVAX, which have one.

For this DOGE long, set take-profit 10% above and stop-loss 5% below the
indexed DOGE/USD quote from `sai market prices` before submitting the order.
The actual fill can differ from that quote. Both triggers go on the
opening order. Save the open receipt to `open.json`.

```bash
export SAI_HOME="$(mktemp -d)"
sai --as local paper init

quote=$(sai market prices | jq -er \
  '.oracle.tokenPricesUsd[] | select(.token.symbol == "DOGE") | .priceUsd')
take_profit=$(jq -nr --argjson quote "$quote" '$quote * 1.10')
stop_loss=$(jq -nr --argjson quote "$quote" '$quote * 0.95')
sai --as local paper trade open --market DOGE --side long --type market --amount 100 \
  --leverage 5 --slippage 2 --take-profit "$take_profit" --stop-loss "$stop_loss" \
  --reason "demo: first paper trade" --wait > "$SAI_HOME/open.json"
```

If the open returns `OUTCOME_UNKNOWN`, keep the engine running in this
profile. The wait polls the journal. Run `sai paper engine status` to check
the engine and `sai paper engine start` if it stopped. Check resting orders
and wait again with the original `intentKey`. The follow-up writes to
`wait.json` so `open.json` keeps the key even if you interrupt the wait.

```bash
key=$(jq -er '.intentKey' "$SAI_HOME/open.json") &&
  sai --as local paper intent wait "$key" > "$SAI_HOME/wait.json"
```

### Rest a Limit Order and Cancel It

After the DOGE open fills, place a paper AVAX buy limit at $1 and save the
accepted `intentKey`. The two-second wait exits 5 with `OUTCOME_UNKNOWN`
while the limit rests. Keep the key from the original acceptance receipt.

```bash
sai --as local paper trade open --market AVAX --side long --type limit \
  --amount 50 --leverage 3 --price 1 --slippage 1 --reason "demo: rest a limit" \
  > "$SAI_HOME/limit.json"
jq '{status, intentKey}' "$SAI_HOME/limit.json"
key=$(jq -er '.intentKey' "$SAI_HOME/limit.json")
sai --as local paper intent wait "$key" --timeout 2 > "$SAI_HOME/limit-wait.json" ||
  printf 'Wait exit: %s\n' "$?"
jq '{intentKey, outcome, code: .error.code}' "$SAI_HOME/limit-wait.json"
```

Intent status shows `outcome: "pending"` and `localStatus: "accepted"`.
In `paper orders`, the AVAX row has `status: "resting"` and an `orderId`
matching the accepted key. Use that row's `orderId` for
`paper trade cancel ORDER_ID`. The armed TP/SL rows carry the DOGE
`positionId`.

```bash
sai --as local paper intent status --key "$key" | jq '{outcome, localStatus}'
order_id=$(sai --as local paper orders | jq -er --arg key "$key" \
  '.orders[] | select(.orderId == $key and .status == "resting") | .orderId') &&
  sai --as local paper trade cancel "$order_id" --reason "demo: cancel resting limit" --wait
```

### Close the Position and Reset the Run

Read the DOGE position ID from the filled market receipt and close it.

```bash
receipt="$SAI_HOME/open.json" # Use "$SAI_HOME/wait.json" if the follow-up filled.
trade_id=$(jq -er '.receipt.positionNow.id' "$receipt")
sai --as local paper trade close "$trade_id" --reason "demo: done" --wait
```

Once the close reports `filled`, inspect and verify the run. After reset,
`paper runs` shows the ended run and the new active run.

```bash
sai --as local paper stats
sai --as local paper journal
sai --as local paper verify
sai --as local paper reset
sai --as local paper runs
sai --as local paper engine stop
```

## MCP

The native server advertises 24 `paper_*` tools. It shares the CLI journal
when both use the same `SAI_HOME` profile.

1. Call `mcp_info`. Field `paper.available` tells you whether the server
   can read the paper context for its resolved account. The `paper` object
   also reports engine status in `engine` and the current run in `runId`.
   If the implicit account cannot resolve, pass `addr: "local"` to the
   paper tools for a standalone run. If the tools are missing, check the
   client's Sai version or use the CLI workflow.
2. Call `paper_init` before trading if there is no run for that account.
   Keep the same `addr` on subsequent paper calls.
3. Call a `paper_trade_*` tool. Use the paper order or position ID as
   `trade_id` for changes. Read the receipt for the outcome. If it is pending,
   pass the returned `intentKey` as `key` to tool `paper_intent_wait` or
   `paper_intent_status`. A wait defaults to 10 seconds and caps at 55 seconds.
4. Use `paper_account_overview`, `paper_orders`, or `paper_fills` to inspect
   the run, and `paper_verify` to check the ledger.
