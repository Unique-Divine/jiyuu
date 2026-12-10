# Paper Trading

Paper trading runs a strategy on live mainnet prices without risking funds.
Command `sai paper` needs `sai` 0.3.0 or later. Check with `sai --version`.

- Prices come from mainnet Sai Keeper oracle writes, whatever Keeper or LCD
  endpoint the person has configured.
- A local paper engine fills orders on this machine. Nothing is signed,
  nothing is sent on chain, and no session token is read.
- Every paper event goes into one append-only journal,
  `$SAI_HOME/paper/journal.jsonl`, which defaults to
  `~/.sai/paper/journal.jsonl`. Each line names its `account` and `runId`.
- Every paper response carries `"mode": "paper"`, the `account`, and the
  `runId`.

## Accounts and Runs

Paper trading uses the account selection that live commands use: global
`--as ADDR`, then the active account from `sai auth use`. With no connected
account, paper runs as the identity `local`, so a person can try it without a
wallet. An expired session works, since paper never loads the token.

A paper run is one simulated balance with its own starting capital and relay
delay. Reports cover the current run unless a command takes `--run` or
`--all-runs`.

```bash
sai paper init                       # start the first run
sai paper init --capital-usd 5000 --relay-delay-blocks 3
sai paper fund 500                   # add simulated USDC
sai paper withdraw 200               # remove available cash
sai paper reset                      # settle this run and start another
sai --json paper runs                # every run on this account
sai config list --paper              # paper settings
```

- `init` is optional. The first paper trade on an account with no run starts
  one with the defaults.
- `reset` settles the current run and starts a new one. The old run stays in
  the journal.
- `fund` and `withdraw` are journal events, so a top-up does not count as
  profit.
- `sai config list --paper` shows the paper settings. The defaults for
  `paper.capital_usd` and `paper.relay_delay_blocks` are 10000 and 2.
  Use `sai config set paper.relay_delay_blocks 3` to change the delay for
  the next run. Each run records its starting capital and relay delay in
  its `run_started` event.
- The engine reads `paper.engine_idle_minutes` (default 30) at startup.
  A running engine keeps that timeout even if you change the setting or
  reset the paper run.

## Placing Paper Trades

Put `paper` in front of a live `trade`, `account`, or `intent` command:

| Live | Paper |
| --- | --- |
| `sai trade open ...` | `sai paper trade open ...` |
| `sai account positions` | `sai paper account positions` |
| `sai intent wait ...` | `sai paper intent wait ...` |

Paper trade commands take the live flags except `--preview-digest`,
`--allow-concurrent-open`, and `--dry-run`. They add `--reason TEXT`, which
the journal stores next to the order. Pass a reason on every paper trade, so
the journal records why the agent acted.

```bash
sai --json paper trade open --market BTC --side long --type market \
  --amount 100 --leverage 5 --slippage 2 --reason "breakout above range" --wait
sai --json paper trade open --market ETH --side short --type limit \
  --amount 50 --leverage 3 --price 4200 --slippage 1 \
  --take-profit 3900 --stop-loss 4350 --reason "fade the retest" --wait
sai --json paper trade tpsl TRADE_ID --take-profit 52000 --stop-loss 45000 \
  --reason "protect the open" --wait
sai --json paper trade partial-close TRADE_ID --percent 50 --reason "trim" --wait
sai --json paper trade leverage TRADE_ID --leverage 3 --reason "reduce risk"
sai --json paper trade margin TRADE_ID --direction add --amount 25 \
  --reason "widen liquidation"
sai --json paper trade close TRADE_ID --reason "target hit" --wait
sai --json paper trade cancel TRADE_ID --reason "setup invalid"
```

Paper trades skip the preview and confirmation that live trades need. A paper
trade spends no money, so an agent can place it directly. The live rules in
[trading-safety.md](../trading-safety.md) still apply to any command without
`paper`.

To simulate through the native MCP server, check
[MCP tool availability](#mcp).

`--wait` waits up to 60 seconds for the fill or non-fill. Without it, the
command returns once the engine accepts the order. Follow it later with
`sai paper intent wait KEY` or `sai paper intent status --key KEY`.

## How Paper Fills Work

The engine reads every oracle write for the markets it watches. A relay delay
of `R` blocks stands in for the time a live intent takes to reach the chain.

- **Market orders** fill at the first oracle write more than `R` blocks after
  the order, not at the price the agent saw. If that price is past the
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
- **Fees** are the opening, closing, and trigger fees from mainnet Perp fee
  settings. Liquidation charges the liquidation fee and pays out nothing.
- **Profit cap.** As in the Perp contract, a position's profit is capped at
  900% of its collateral. The engine lowers a take-profit past that point to
  the capped price.
- **No borrowing fees yet.** Long-held paper positions look more profitable
  and liquidate later than live ones.
  [SaiDotFun/open-sai#303](https://github.com/SaiDotFun/open-sai/issues/303)
  tracks borrowing fees and borrowing-inclusive liquidation.

Known gaps in the engine and reports are tracked in
[SaiDotFun/open-sai#316](https://github.com/SaiDotFun/open-sai/issues/316).

## Positions and Results

```bash
sai --json paper account overview      # cash, positions, pending orders
sai --json paper account positions     # entry, liquidation, time open
sai --json paper account balances      # capital, cash, margin, equity
sai --json paper account history       # closed positions in this run
sai --json paper orders                # resting orders; --all adds done ones
sai --json paper fills --market BTC    # every fill and non-fill
sai --json paper pnl --by market       # also: day, position
sai --json paper equity --interval 1h  # equity curve; default 1d
sai --json paper stats --since 2026-12-01
sai --json paper compare RUN_A RUN_B
```

- `stats` reports `tradesSubmitted`, `startingCapitalUsd`, `capitalInUsd`,
  `returnPct`, max drawdown, win rate, average win and loss, `holdTime`
  (average, median, and a distribution), `feesUsd`, `liquidations`, and
  `fillSlippageUsd`, the total cost of the relay delay on market fills.
- `stats`, `pnl`, `equity`, `compare`, `export`, and `verify` take `--since`
  and `--until`, as an RFC 3339 time or a UTC date, to report a window.
- `compare` takes two or more run IDs from `sai paper runs`.

## Audit the Journal

```bash
sai paper journal                      # this run; --run ID or --all-runs
sai --json paper verify
sai paper export --format csv --out ./paper-export
sai --json paper intent local
```

- `verify` replays the journal and recomputes balance, realized PnL, and
  fees. Check `ok` and `mismatches`. Its `unchecked` list names what the
  journal alone cannot confirm, such as oracle fill timing.
- `export` writes the journal, fills, and equity as JSONL (default) or CSV.
  Without `--out`, it writes to a new directory under the paper data
  directory.
- The journal is plain JSONL. Read it with any tool. Only the engine and the
  CLI write it, so do not edit it.

## The Engine and the Price Tape

The first paper trade starts the engine in the background. It exits after
`paper.engine_idle_minutes` with no open positions or resting orders. Each
`$SAI_HOME` has its own engine.

```bash
sai --json paper engine status
sai paper engine start
sai paper engine stop
sai paper engine logs --follow
sai paper tape list
sai paper tape record BTC ETH          # foreground, until interrupted
```

- While it runs, the engine saves each oracle write it sees to dated JSONL
  files under `$SAI_HOME/paper/prices/`. `tape list` shows the recorded days,
  markets, and write counts.
- `tape record` records in the foreground without trading. With no markets
  it records every market.
- The engine evaluates fills, triggers, and liquidations only while it
  runs. Leave it running while paper positions or resting orders are open.
- `sai paper watch` streams paper marks, fills, and gaps as they happen.
- `sai paper replay` and `sai paper view` appear in `--help`, but in 0.3.0
  both report that they are not built yet.

## Example Session

A run from 2026-12-10 on `sai` 0.3.0, in a fresh `SAI_HOME` with no
connected account:

```bash
export SAI_HOME="$(mktemp -d)"
sai paper init
# Started paper run ... for local with 10000.0 USD and a 2-block relay delay.

sai paper trade open --market BTC --side long --type market --amount 100 \
  --leverage 5 --slippage 2 --reason "demo: first paper trade" --wait
# Filled at 47652.85 (reference 47673.35), fee 0.25 USD, block 51916355.

sai paper account positions
# Entry 47652.85, liquidation 40028.39, open 7s.

sai paper trade tpsl TRADE_ID --take-profit 52000 --stop-loss 45000 \
  --reason "demo: protect" --wait
sai paper trade close TRADE_ID --reason "demo: done" --wait
# closePrice 47616.75

sai paper stats
# tradesSubmitted 1, startingCapitalUsd 10000, hold about 17.5 s

sai paper verify
# ok, eventsChecked 7

sai paper engine stop
```

The market order filled 20.50 below its reference price, a better fill for a
long. The next oracle write after the relay delay can land on either side.

## Paper or Live

| | Paper | Live |
| --- | --- | --- |
| Funds | Simulated run balance | USDC in the Sai account |
| Signing and chain | None | Keeper submits a transaction on Nibiru |
| Sign-in | Not needed | A Sai session |
| Preview and confirmation | None | Required before each trade |
| Market fill | First oracle write after the relay delay | Perp contract, next oracle write after the request lands |
| Borrowing fees | Not modeled | Charged |
| Record | `$SAI_HOME/paper/journal.jsonl` | Keeper intents and trade history |

Use paper trading to:

- Try a new strategy, agent prompt, or order type before its first live
  trade.
- Learn the trade commands and their JSON without spending funds.
- Compare runs with different settings, such as relay delay or leverage.

Use live trading when the person wants real positions. Paper PnL is an
estimate. It omits borrowing fees and the cases in
[SaiDotFun/open-sai#316](https://github.com/SaiDotFun/open-sai/issues/316).

## MCP

The native server lists 24 `paper_*` tools when paper trading is available.
They use a simulated balance and need no sign-in, preview, or preview digest.

1. Call `mcp_info`. The `paper` object reports availability in `available`,
   engine status in `engine`, and the current run in `runId`. If
   `paper.available` is absent or false, use `sai paper` in a shell.
2. Call `paper_init` to start a run. Pass `addr: "local"` to select the
   local paper account explicitly.
3. Submit through a `paper_trade_*` tool. Call `paper_intent_wait` with the
   returned `intentKey` as `key` to check for a fill.
