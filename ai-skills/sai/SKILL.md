---
name: sai
description: >-
  Trade and inspect Sai perpetuals on Nibiru with the open-source `sai` CLI
  and its MCP server, and query or reconcile Sai Perps data from live
  contracts, Sai Keeper GraphQL, and DexPal REST. Use for Sai markets, prices,
  positions, balances, trade history, live watches, connecting a Sai account,
  previewing or submitting trades, paper trading, checking intents, installing or
  configuring the Sai MCP server, `sai config`, `sai doctor`, `sai update`,
  `sai logs`, Sai Explore lookup links,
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

Install the native `sai` CLI using the [open-sai installation instructions](https://github.com/SaiDotFun/open-sai#install-or-update).
Check that `sai --version` reports 0.4.1 or later, then try a public market read.

```bash
sai --version
sai market prices
```

To update, run `sai update`. On Unix systems (Linux and macOS), 0.4.1 or
later also replaces a binary that the person downloaded or built, and keeps
the old file. If they extracted 0.4.0 or earlier, put `~/.local/bin` first on
`PATH` and run the
[installer](https://github.com/SaiDotFun/open-sai#install-or-update) once. On
Windows, replace an extracted `sai.exe` with the one from the new ZIP. See
[Update](cli.md#update).

## Which Page to Read

| Task | Page |
| --- | --- |
| Run `sai` commands: markets, accounts, watches, connecting an account, settings, `sai doctor`, `sai update` | [cli.md](cli.md) |
| Find out what a command, MCP tool call, or trade did, from `sai logs` | [cli.md](cli.md#logs) |
| Register the MCP server with an agent client, or use Sai MCP tools | [mcp.md](mcp.md) |
| Preview, submit, or follow a live trade through the CLI or MCP | [trading-safety.md](trading-safety.md) |
| Build a `sai.fun/explore` link, or say what a pasted address, hash, number, or URL opens | [Explore Lookups](workflows/explore-lookups.md) |
| Simulate trades against Keeper prices and inspect runs, fills, or the journal | [Paper Trading](workflows/paper-trading.md) |
| Live Perp and Oracle contract state: markets, collaterals, OI limits, fees, deposits, credits | [references/contracts.md](references/contracts.md) |
| SLP Vault health, share price, deposit caps, epochs, raw vault state | [references/vaults.md](references/vaults.md) |
| Sai Keeper GraphQL: indexed trades, LP history, prices, referrals, subscriptions | [references/graphql.md](references/graphql.md) |
| DexPal REST: public stats, markets, yield, health checks | [references/rest.md](references/rest.md) |
| Referral code ownership, redemptions, testnet balance and credit checks | [references/referrals.md](references/referrals.md) |
| Why contract state, GraphQL, and REST disagree | [workflows/reconciliation.md](workflows/reconciliation.md) |

Read [trading-safety.md](trading-safety.md) before the first live trade of a
session, even when the person asks for one quick order.

## Rules for Every Task

- If Sai MCP tools such as `mcp_info` and `market_read` are available,
  prefer them over shell commands. The tool names in this skill are for sai
  0.5.0 or later. Tool `mcp_info` shows the running version. For an older
  server, use the names in its own tool list.
- Use `sai --help` and each command's `--help` for options. Data commands
  such as `sai market list` print JSON by default. Use `sai --text market list`
  for a table. Live watches stream JSON lines. See the [native CLI output guide](https://github.com/SaiDotFun/open-sai/blob/main/docs/cli-output.md)
  for commands with other defaults.
- Mainnet is the default network.
- Never ask the person for a session token, and never type, paste, or echo
  one. The person signs in with `sai auth import` or `sai auth login NAME`.
- Send a live trade directly when the person asked for it and its terms are
  clear. Preview it first when they ask, when a term is unclear, or when you
  chose the trade. Always say which account it uses.
- Keeper accepting a live intent does not mean the trade executed.

## Paper Trading

Use paper trading when the user asks to simulate a trade. The local engine
fills paper orders using public Keeper prices and a simulated USD balance.
Paper tools require no sign-in, preview, or preview digest.

Before submitting a paper trade, start a run with `sai paper init` or tool
`paper_run` with `action=init`. For a standalone simulation, pass `--as local`
to the CLI or `addr: "local"` to the MCP tools. Automatic selection falls back
to `local` only when the account store is empty. If the store has accounts and
none is active, select an account explicitly.

Inspect the trade receipt. Changes to TP/SL, leverage, or margin and order
cancellations can complete immediately. For a pending outcome, wait on the
returned `intentKey` before retrying. Follow the
[paper trading workflow](workflows/paper-trading.md) for the CLI and MCP steps.

## Copies of This Skill

This skill is edited in
[Unique-Divine/jiyuu](https://github.com/Unique-Divine/jiyuu/tree/main/ai-skills/sai)
and packaged with the CLI. Both `sai skill show` and `sai --skill` print the
packaged `SKILL.md` as Markdown. Read the latest skill with
`sai skill show --ref main`. Command `sai skill source` reports the packaged
source commit and paths as JSON. See [This Skill](cli.md#this-skill) for
child pages and installation.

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

[Example prompts](examples/prompts.md) cover paper trading and protocol reads.
