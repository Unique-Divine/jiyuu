---
name: sai
description: >-
  Trade and inspect Sai perpetuals on Nibiru with the open-source `sai` CLI
  and its MCP server, and query or reconcile Sai Perps data from live
  contracts, Sai Keeper GraphQL, and DexPal REST. Use for Sai markets, prices,
  positions, balances, trade history, live watches, connecting a Sai account,
  previewing or submitting trades, paper trading, checking intents, installing or
  configuring the Sai MCP server, `sai config`, `sai doctor`, `sai update`,
  `sai logs`,
  fees, open interest, SLP vaults, referrals, or disagreements between
  on-chain and indexed data. Use agent skill `sai-ops` for contract and
  operator mutations.
---

# Sai

Sai is a perpetual futures exchange on Nibiru. Traders deposit USDC, and Sai
Keeper turns each signed trading request, called an intent, into a contract
transaction. The `sai` CLI from
[SaiDotFun/open-sai](https://github.com/SaiDotFun/open-sai) reads markets and
accounts, streams updates, submits intents, and runs an MCP server with the
same reads and trades.

Use the CLI or MCP tools to operate Sai or paper trade. Use the reference
pages to read protocol data directly from contracts and APIs.

## Install

Check for the CLI with `sai --version`. If it is missing, install the newest
release with [uv](https://docs.astral.sh/uv/):

```bash
uv run https://raw.githubusercontent.com/SaiDotFun/open-sai/main/scripts/install.py
```

The script finds the newest `sai-cli` release, checks its wheel against the
release's checksums, and installs it with `uv tool install`. To build from
source instead:

```bash
uv tool install git+https://github.com/SaiDotFun/open-sai
```

To try it without installing:

```bash
uvx --from https://github.com/SaiDotFun/open-sai/releases/download/sai-cli/v0.1.2/sai_cli-0.1.2-py3-none-any.whl sai --json market prices
```

The package is `sai-cli`. `uv tool install sai` installs an unrelated PyPI
package.

## Which Page to Read

| Task | Page |
| --- | --- |
| Run `sai` commands: markets, accounts, watches, connecting an account, settings, `sai doctor`, `sai update` | [cli.md](cli.md) |
| Find out what a command, MCP tool call, or trade did, from `sai logs` | [cli.md](cli.md#logs) |
| Register the MCP server with an agent client, or use Sai MCP tools | [mcp.md](mcp.md) |
| Preview, submit, or follow a live trade through the CLI or MCP | [trading-safety.md](trading-safety.md) |
| Simulate trades against Keeper prices and inspect runs, fills, or the journal | [Paper Trading](#paper-trading) |
| Live Perp and Oracle contract state: markets, collaterals, OI limits, fees, deposits, credits | [references/contracts.md](references/contracts.md) |
| SLP Vault health, share price, deposit caps, epochs, raw vault state | [references/vaults.md](references/vaults.md) |
| Sai Keeper GraphQL: indexed trades, LP history, prices, referrals, subscriptions | [references/graphql.md](references/graphql.md) |
| DexPal REST: public stats, markets, yield, health checks | [references/rest.md](references/rest.md) |
| Referral code ownership, redemptions, testnet balance and credit checks | [references/referrals.md](references/referrals.md) |
| Why contract state, GraphQL, and REST disagree | [workflows/reconciliation.md](workflows/reconciliation.md) |

Read [trading-safety.md](trading-safety.md) before the first live trade of a
session, even when the person asks for one quick order.

## Rules for Every Task

- If Sai MCP tools such as `mcp_info` and `market_prices` are available,
  prefer them over shell commands.
- Command `sai --help` and each command's `--help` are the authority for
  options. Put `--json` before the command for machine-readable output:
  `sai --json market list`.
- Mainnet is the default network.
- Never ask the person for a session token, and never type, paste, or echo
  one. The person signs in with `sai auth import` or `sai auth login NAME`.
- Say which account a live trade uses before the person confirms it, and pin
  that account on both the preview and the trade.
- Keeper accepting a live intent does not mean the trade executed.

## Paper Trading

Use paper trading when the user asks to simulate a trade. The local engine
fills paper orders using public Keeper prices and a simulated USD balance.
Paper tools require no sign-in, preview, or preview digest.

1. Call `mcp_info` and check `paper.available`, `paper.engine`, and
   `paper.runId`. Call `paper_init` when the user needs a run. Without an
   active account, a signed-out installation uses `local`. Pass
   `addr: "local"` to select it explicitly, or use CLI option `--as local`.
2. Call a `paper_trade_*` tool with the trade arguments and an optional
   `reason` to record in the journal. Use the paper order or position ID
   for `trade_id`. An accepted paper intent is queued. Call
   `paper_intent_wait` with its `intentKey` as `key`, or check
   `paper_intent_status` before retrying.
3. Read the run with `paper_account_overview`, `paper_orders`,
   `paper_fills`, or `paper_stats`. Use `paper_verify` to check the
   ledger and `paper_journal` to inspect events. Responses identify the
   paper account and run in `account` and `runId`.

The CLI equivalents are under `sai paper`. Run
`sai paper trade open --help` for the order flags. Read the
[paper trading workflow](workflows/paper-trading.md) for fill rules, reports,
and engine commands.

## Copies of This Skill

This skill is edited in
[Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu/tree/main/ai-skills/sai)
and packaged with the CLI. Command `sai --skill` prints the packaged
`SKILL.md`. A CLI that lists `skill` in `sai --help` also has `sai skill show
--page NAME` for one child page and `sai skill source` for the commit the
copy came from; [cli.md](cli.md) has the details. When this page and the
installed CLI disagree about a command, follow `sai --help`.

## Outside This Skill

- Contract uploads, migrations, admin messages, creating referral codes,
  issuing trading credits, and other operator changes belong to agent skill
  `sai-ops`.
- The Sai Keeper Postgres schema and direct database access belong to private
  agent skill `sai-db`. This skill needs no database access or credentials.
- Heart Monitor GraphQL for chain transactions and Wasm events belongs to
  agent skill `nibiru-gql`. `nibiru` CLI mechanics belong to agent skill
  `nibiru-cli`.

## Reading Protocol Data

For a question that spans several sources:

1. Identify the network and the entity: contract address, market index, token
   index, trader, vault, referral code, REST endpoint, or GraphQL field.
2. Read live contract state when the fact controls protocol behavior.
3. Read GraphQL or REST when the fact is about what the app or API shows.
4. Compare sources explicitly. Say which one owns each fact and which is
   stale, derived, or human-maintained.

Common mistakes:

- Contract query JSON uses CosmWasm `snake_case`. GraphQL fields use
  camelCase.
- On-chain amounts and GraphQL `Int` amounts are base units. REST responses
  often return human or USD values.
- `TokenIndex(0)` is the USD quote placeholder, not collateral. Mainnet
  collateral is `TokenIndex(1)` for USDC and `TokenIndex(2)` for stNIBI.
- Some contract queries take wrapped string indices such as
  `"MarketIndex(0)"`, and others take plain integers. Check
  [references/contracts.md](references/contracts.md) before guessing.
- REST 24-hour windows differ. `GET /dexpal/v1/stats` and
  `GET /dexpal/v1/markets/details` can use different time anchors.

[examples/prompts.md](examples/prompts.md) lists protocol-data prompts that
should and should not use this skill.
