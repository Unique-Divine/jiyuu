# Sai CLI

Use this page to run `sai` commands. See the [open-sai CLI guide](https://github.com/SaiDotFun/open-sai/blob/main/docs/cli.md)
for the full command reference. For live trades, read
[trading-safety.md](trading-safety.md). When Sai MCP tools are available,
prefer them and read [mcp.md](mcp.md).

Use `sai --help` to list the commands. Put global options before the command.

```bash
sai market prices
sai --as 0x0000000000000000000000000000000000000001 account overview
```

Data commands print JSON by default. Use `--text` for terminal output.
Some commands, including `doctor`, `config get`, and `logs tail`, need
`--json` to select machine-readable output. See the [native CLI output guide](https://github.com/SaiDotFun/open-sai/blob/main/docs/cli-output.md).
Use `--as ADDR` to select a connected account for authenticated commands.
Account reads can use a public address without a session. A bare `sai`
opens an interactive prompt. Supply a command when invoking Sai from an agent.

Use `sai --text market list` to see the symbol, market ID, collateral token, and
price. The `trade open --market` option accepts a case-insensitive symbol
such as `BTC` or a numeric ID. If a symbol matches multiple market IDs,
choose the ID from the table.

## Read Markets and Accounts

```bash
sai market list
sai market prices
sai account positions 0x0000000000000000000000000000000000000001
sai account balances 0x0000000000000000000000000000000000000001
sai account history 0x0000000000000000000000000000000000000001
sai watch price 3
```

- `market list` returns Keeper's borrowing markets in `perp.borrowings`. The `market prices` command
  and MCP tool `market_read` with `view=prices` return indexed prices. The
  `lastUpdatedBlock.block_ts` field is `string | null`. A `null` timestamp means
  the block time is unknown. The `lastUpdatedBlock.block` field still reports
  the height.
- `account overview` reads the active account unless you pass `--as ADDR`.
  Without either, it exits 1 with `SESSION_UNAVAILABLE`. The result has
  `addr`, `addrSource`, and sections such as `balances`, `positions`,
  and `queuedMarketOrders`. Check each section's fetch time, source age,
  and `error`. A section can fail when the command exits 0.
- `account positions ADDR` returns `perp.trades`, including pending orders.
  `account balances ADDR` shows source block and age in text mode and returns
  one snapshot in JSON field `data.userBalances`. Both balance reads mark a
  source more than five minutes old as stale. An unverifiable block time has
  an unknown age.
  `account history ADDR` returns `perp.tradeHistory`.
- `watch price TOKEN_ID`, `watch positions ADDR`, and `watch balances
  ADDR` stream JSON lines until interrupted. A stream reconnects after a
  transport interruption and emits a fresh snapshot.

The CLI does not deposit or bridge funds. The person funds the Sai account in
Sai Web.

### Intent and History JSON

`intent status` returns Keeper intent rows in `userIntents` and any matching
trade history in `matchedTradeHistory`. Sai can add `outcome`,
`localStatus`, and `hint`. `account history` returns trade-history rows in
`perp.tradeHistory`. The CLI and MCP use the same Keeper fields.

| Rows | Keeper Fields |
| --- | --- |
| Intent | `intentKey`, `kind`, `lifecycleStep`, `execActor`, `evmAddress`, `nibiAddress`, `txHash`, `execBlock`, `execBlockTs`, `errorCode`, `errorMsg` |
| Trade history | `id`, `intentKey`, `tradeChangeType`, `txHash`, `evmTxHash`, `block.block`, `block.block_ts`, `trade.id`, `trade.trader` |

Sai omits null, unrecognized, and invalid row fields and lowercases valid
transaction hashes. A malformed hash or timestamp adds the corresponding
flag with value `true`. The flags are `txHashInvalid`,
`evmTxHashInvalid`, `execBlockTsInvalid`, and `block.block_tsInvalid`.

Use `outcome` and `localStatus` when present. If both are absent, read the
latest row's `lifecycleStep` and `execActor` together. A server `exec_pass`
confirms the intent succeeded. Matching trade history can arrive later.
[Keeper lifecycle and actor mapping](https://github.com/SaiDotFun/open-sai/blob/main/docs/intent-outcomes.md)

On an intent error, `errorCode` keeps recognized codes such as
`wallet_rejected` and `rpc_submission_failed`. Sai uses `KEEPER_ERROR`
when the code is missing or unrecognized. The `errorMsg` field says
`Keeper reported an intent error.`.

## Connect an Account

Trading needs a Sai session. When the person asks you to connect Sai:

1. Ask them to open the wallet menu on Sai Web Mainnet and select **Connect
   Sai CLI / MCP** beside **Send to phone**. The button appears for the
   selected, connected wallet with an active trading session. Ask them to
   check the expiry and click **Copy session token**. If they can't use the
   button, they can sign in with a Foundry keystore as described below.
2. Ask the person to run the dialog's account-bound import command in their
   own terminal. For mainnet, it has this form with their wallet address in
   place of `ADDR`.

   ```bash
   sai --endpoint https://sai-keeper.nibiru.fi/query auth import --addr ADDR
   ```

3. At the hidden prompt, the person can paste the token or press Enter to
   read their clipboard. Sai checks the token against `--addr` before
   storing the session and reports `addr`, `expiresAt`, and `endpoint`.

Never ask the person to paste the token into the chat. `auth import` does not
accept the token as an argument, environment variable, or piped input.

The import command pins Mainnet for that invocation only. Check the session
with `sai --endpoint https://sai-keeper.nibiru.fi/query --as ADDR auth status`.
Later CLI commands and any MCP server using the session must target the same Keeper
endpoint. To save Mainnet as the default, run
`sai config set keeper.endpoint https://sai-keeper.nibiru.fi/query`.
Update any conflicting `--endpoint` or `SAI_ENDPOINT` overrides and restart
running MCP servers to pick up the change.

A person with a Foundry keystore can run `sai auth login NAME` in their own
terminal instead. `NAME` is a keystore in `~/.foundry/keystores`, and `cast`
prompts for its password. `--addr ADDR` is an optional cross-check that stops
sign-in when the keystore holds another account. Leave it out unless the
person gives one.

Once connected, commands need no prompt until the session expires.

| Command | Use |
| --- | --- |
| `sai auth status` | The active account's addr and expiry. Never prints the token. |
| `sai auth list` | Every connected account, its expiry, and which is active. |
| `sai auth use ADDR` | Switch the active account. Only when the person asks. |
| `sai --as ADDR ...` | Run one command as another connected account. |
| `sai auth renew [ADDR]` | Renew a keystore session with its saved key name. Uses the explicit address, global `--as`, or active account, in that order. Keeps the active account selected. |
| `sai auth logout [ADDR]` | Remove one account, by default the active one. |

Status, list, doctor, and the overview warn with less than three days left.
Get the renewal command and any guidance from `auth status` for the account
and Keeper endpoint in use. Ask the person to run that command in their own
terminal. For an imported session, the guidance asks them to copy a fresh
Sai Web token. For a keystore session without a saved key name, the person
supplies their Foundry key name.

Each sign-in adds an account and makes it active. If the person asks what the
token is, tell them:

- It is the same session token Sai Web keeps in the browser.
- It lasts as long as Keeper issues it, 30 days in production.
- The token authorizes trades and one-click withdrawals of idle funds
  through Keeper. Those withdrawals go to the wallet that owns the session.
  Use Sai Web for live withdrawals. The CLI has no live withdrawal command.
  Keep the token out of clipboard sync, chats, and shared notes.
- Keeper cannot revoke it. `sai auth logout` deletes only the local copy, and
  signing out of Sai Web does not sign out the CLI.

The CLI stores sessions under `$SAI_HOME/trader/sessions.json`, which
defaults to `~/.sai/trader/sessions.json`. It uses mode `0600` on Unix and
a restricted ACL on Windows. The CLI encrypts the store with a built-in key
and opens it without a passphrase prompt.
If it reports a passphrase-encrypted session from an older version, ask the
person to sign in again.

## Settings

Settings live in file `~/.sai/config.toml`, or under `$SAI_HOME` when that
variable is set. The MCP server reads the same file.

```bash
sai config list
sai config get keeper.endpoint
sai --json config get keeper.endpoint
sai config unset keeper.endpoint
```

| Key | Meaning | Variable | Flag |
| --- | --- | --- | --- |
| `keeper.endpoint` | Keeper GraphQL HTTP endpoint | `SAI_ENDPOINT` | `--endpoint` |
| `keeper.ws_endpoint` | Keeper WebSocket endpoint. Unset derives it from `keeper.endpoint`. | `SAI_WS_ENDPOINT` | `--ws-endpoint` |
| `lcd.endpoint` | Nibiru REST endpoint for margin and partial-close reads | `SAI_LCD_ENDPOINT` | `--lcd-endpoint` |
| `update.auto` | `true` installs updates automatically. `false` only reports that an update is available. Default `true`. | `SAI_UPDATE_AUTO` | |
| `logs.enabled` | Record commands, tool calls, and requests under `$SAI_HOME/logs`, default `~/.sai/logs`. Default `true`. | `SAI_LOG` | |
| `logs.keep_days` | Days of log files to keep. Default `14`. | `SAI_LOG_KEEP_DAYS` | |
| `trade.require_preview` | `true` refuses a live trade, from the CLI or MCP, without a matching preview digest. Default `false`. Change it only when the person asks. | `SAI_TRADE_REQUIRE_PREVIEW` | |
| `paper.*` | Run `sai config list --paper` for the [paper settings and defaults](workflows/paper-trading.md#start-a-paper-run). | | |

A flag overrides a variable, which overrides the file, which overrides the
mainnet default. `config list` shows each key's value and its source: `flag`,
`env`, `file`, `default`, `derived`, or `invalid`. `invalid` marks a `logs.*`
value Sai could not read, which turns logging off. Change settings with `sai config set`
and `sai config unset`. Do not edit the file or an MCP client's config by
hand.

### Switch Networks

The Keeper and LCD endpoints must name the same chain. Margin and
partial-close commands read the Perp contract through the LCD and refuse when
its chain differs from Keeper's. To use Testnet2, set both:

```bash
sai config set keeper.endpoint https://sai-keeper.testnet-2.nibiru.fi/query
sai config set lcd.endpoint https://lcd.testnet-2.nibiru.fi
sai config unset keeper.ws_endpoint
sai config list
```

Unsetting `keeper.ws_endpoint` lets the CLI derive it from the Keeper
endpoint. To return to mainnet, run `sai config unset keeper.endpoint` and
`sai config unset lcd.endpoint`. Unset `keeper.ws_endpoint` too if it has a
file override. If `config list` still shows `keeper.ws_endpoint` with source
`env` or `flag`, remove the `SAI_WS_ENDPOINT` variable or `--ws-endpoint` flag
from the launch command. Clear any conflicting HTTP or LCD overrides and
restart the MCP client to apply the settings.

A session is bound to the Keeper endpoint it was issued for. After changing
`keeper.endpoint`, the person signs in again for that network.

## Diagnose With `sai doctor`

When a command fails in a way you cannot explain, run:

```bash
sai --json doctor
```

Doctor checks the install, config, MCP registrations, the session, the
intent ledger, and the Keeper HTTP, WebSocket, and LCD endpoints. It can
fix file modes under `$SAI_HOME/trader`, repair stale Codex and Cursor
launchers, migrate the ledger, and settle unknown intents by reading Keeper.
It never trades, rewrites the session, or prints the token.

- Each item in `checks` has a `status` of `pass`, `fixed`, `warn`, `fail`,
  or `skipped`. The check can include a `fix` and a list of `changes`.
- Show the person what doctor changed, then the checks that still fail and
  their fixes.
- For a stale Claude Code registration, show the person the exact command in
  `fix`. They can run it to repair the existing registration in its original
  scope. Project and local repairs run from the directory doctor checked.
- `--no-fix` reports without changing anything. `--offline` skips the network
  checks.
- Warnings can still exit 0. Failed checks normally exit 1 and return the
  report in `error.details`. An invalid endpoint exits 2 with code
  `INVALID_REQUEST`.

## Logs

Sai writes commands, MCP calls, Keeper requests, and intent status changes
as JSON lines under `$SAI_HOME/logs`, which defaults to `~/.sai/logs`.
It redacts session tokens. Use the logs to diagnose failures and timeouts.

```bash
sai --json logs tail -n 50
sai logs tail -n 50 --surface mcp
sai logs tail --event intent
sai logs tail --event keeper.request
sai logs path
```

- `tail` shows the most recent events, oldest first. `-n` sets how many.
  With `--json`, each line is a JSON object.
- `--surface` is `cli`, `mcp`, or `update`. Each surface has its own file
  per UTC day.
- `--event NAME` matches one event or a family by prefix: `intent`,
  `keeper`, `mcp`, `command`, `update`.
- `sai logs path` prints the directory. Its JSON result includes `dir`,
  `enabled`, `keepDays`, and `files`. The MCP tool `mcp_info` reports
  the directory as `logs.dir`.
- `logs intent KEY` joins local events and can read Keeper. Pass
  `--addr ADDR` to query Keeper for a key with no local trail or active
  account, or `--offline` to use local logs only. `logs run ID` accepts
  a process `runId` or MCP `callId`. `logs stats --since 24h` reports
  request latency and counts by error code.

| Event | Fields to read |
| --- | --- |
| `command.end` | `exitCode`, `error`, `durationMs` |
| `mcp.tool_result` | `code`, `durationMs`, `error` |
| `keeper.request` | `operation`, `status`, `httpStatus`, `keeperErrors` |
| `intent.status` | `intentKey`, `previous`, `status` |

Every line carries `ts`, `surface`, `event`, and `runId`. `runId` is one ID
per process, so it ties the lines of one command together. Lines written
during an MCP tool call also carry `tool` and `callId`; filter on `callId` to
follow one call from `mcp.tool_call` to `mcp.tool_result`. To follow one
trade, filter on its `intentKey`.

A `keeper.request` has `status` `ok`, `error`, `rejected` (Keeper refused
the request), or `not_sent` (the connection failed first). Operation `submit`
is the trade submission.

Logging is on by default. `sai config set logs.enabled false` or `SAI_LOG=0`
turns it off, and `logs.keep_days` sets how long files stay. Do not turn
logging off or delete log files unless the person asks.

## Update

```bash
sai --version
sai update --check
sai update
```

- `sai update` replaces the executable behind the stable launcher. MCP
  registrations can keep using that launcher path.
- On Unix systems (Linux and macOS), 0.4.1 or later also replaces a binary
  that the person downloaded or built. It must be the `sai` on their `PATH`,
  under their home directory, and they must own the file and its directory.
  Sai keeps the old file and goes back to it if the new version doesn't start.
- On Windows, `sai update` works for installs made by the installer. Replace
  an extracted `sai.exe` by hand with the one from the new ZIP.
- Exit code 3 means Sai refused and changed nothing. Show the person the
  reason. If another `sai` comes first on `PATH`, the message names both
  files. Ask which one to keep, put its directory first on `PATH`, and retry.
- `sai update --to VERSION` installs a specific release, including an older
  one.
- `sai update --check` only reports the installed and latest versions.
- With `update.auto` at its default `true`, eligible terminal commands check
  for and install updates in the background, at most once a day. With
  `update.auto` set to `false`, Sai only reports that a release is available.
  Background updates never replace a binary that the person built.
- Always restart or reconnect the MCP client after an update. The running
  server keeps the old code until then. `mcp_info` reports `restartNeeded` as
  true when the installed version number differs, so replacing a build of the
  same version leaves it false. If an update or doctor reports a stale
  registration, follow the [MCP repair instructions](mcp.md#register-the-server).

## This Skill

Use the [skill's main page](SKILL.md#copies-of-this-skill) to choose between
the packaged and latest copies. These commands read a page, inspect the
source, and install the skill.

```bash
sai skill show --page mcp
sai skill source
sai skill install
```

- For a packaged child page, `--page` accepts a short name such as `mcp`.
  With `--ref REF`, give its path in the skill directory, such as
  `sai skill show --ref main --page workflows/paper-trading`.
- `sai skill source` writes the packaged files to the user cache and reports
  the path, source commit, and `urls.pinned` and `urls.latest` in JSON.
- `sai skill install` copies the whole skill into `~/.agents/skills/sai`, or
  into `--dir DIR`. It refuses to replace a symlink or a copy that differs
  unless given `--force`. Ask the person before using `--force`. Pass
  `--ref main` to install the latest copy, or pass a tag or commit.

## Trade Commands

`trade open`, `trade close`, `trade partial-close`, `trade tpsl`, `trade
leverage`, and `trade margin` submit intents. Add `--wait` to a live trade
to wait for its outcome. In text mode, the CLI prints one progress line to
stderr when polling starts. For an existing key, run
`sai intent wait ADDR --key KEY` to pin the account, or
`sai intent wait KEY --timeout 30` to resolve it from the local ledger or the
active session. The default wait is 60 seconds. The commands `intent local`
and `intent status` show the local ledger and Keeper's latest records.
[Trading safety](trading-safety.md) has the approval, dry-run, and follow-up
steps.

## Paper Trading

Start with `sai paper init`, then use `sai paper trade open` with a simulated
balance and public Keeper prices. Paper needs no sign-in. Follow the
[paper trading workflow](workflows/paper-trading.md) for order flags, fills,
and reports.
