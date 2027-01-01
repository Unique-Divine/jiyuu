---
name: repo-map
description: >-
  Maps and routes between key repositories on my machine (boku, nibiru,
  nibi-geth, nibi-go-hm, nibi-ts-sdk, sai-web, sai-perps, open-sai, nibi-iac,
  nibi-web, ud-web, the in-tree Wasm runtime and Rust contracts, and source
  clones of tools such as Codex, gmailctl, Postiz, and xurl). Use when
  the user asks which repo to look at, where a feature lives, how repos
  connect, how services are deployed (Terraform/IaC), when a task spans chain,
  EVM, indexer, SDK, frontend, and docs, or when the user asks about the
  personal site, blog posts, official Nibiru docs, or Astro/gh-pages.
---

# Repo Map — Nibiru and Personal Repos

Use this skill to quickly route questions/tasks to the correct repo(s) under path `~/`.

## Quick routing

### Blockchain and EVM Impl
- `~/nibiru`: **Chain logic, modules, and Nibiru CLI (`nibiru`)**. This repo
defines the logic, and you can run `nibiru tx`, `nibiru query`, or other commands in
the terminal to inspect exact functionality. Core L1 chain (Go). App wiring +
custom modules. Includes `cmd/nibid`. | `x/`, `app/`, `proto/`, `cmd/nibid/`
- `~/nibiru/x/evm`: **Nibiru EVM execution and precompiles live here.**. RPC is standard for the EVM.
- `~/nibi-geth`: **EVM state transition internals that do not involve precompiles; go-ethereum logic**
- `~/nibiru/lib/wasmvm`: **Nibiru's maintained Go WasmVM bindings and Rust FFI runtime**.
The Go types live in `wvm/`, and the Rust crate lives in `libwasmvm/`.
Follow this directory's `README.md` for builds and releases.
- `~/nibiru/lib/cosmwasm-vm` and `~/nibiru/lib/wasmer`:
**Nibiru's maintained Rust VM and patched Wasmer runtime**. Dependency paths
connect these in-tree directories to `lib/wasmvm/libwasmvm`.
- `~/nibiru/wasm-contracts` and Rust packages under `~/nibiru/lib`:
**Nibiru's maintained CosmWasm contracts and reusable Rust crates**, including
`nibiru-std` and `nibiru-ownable`. Read `nibiru/spec/04-rust-contract-workspace.md`
for the root Cargo workspace and `just rs` commands.
- **Archived standalone forks**: `NibiruChain/go-wasmvm` and
`NibiruChain/nibiru-wasm` are public archives. Their former local checkouts
`wasm-go-wasmvm` and `nibi-wasm` were removed. Route maintained work to the
in-tree directories above; consult archived tags and releases only for history.
- `~/wasm-cosmwasm`: **Upstream CosmWasm reference checkout**,
`CosmWasm/cosmwasm`. Nibiru's maintained VM implementation lives in the monorepo.

### Nibiru Indexer and TypeScript SDK
- `~/nibi-go-hm`: 
   - **Indexer server (Heart Monitor) and GraphQL schema**. This is the Nibiru
   Indexer schema's source of truth. `graphql/graph/*.graphqls` (e.g. `staking.graphqls`, `user.graphqls`)
- `~/nibi-ts-sdk`: **TypeScript SDK (`@nibiruchain/nibijs`)** and Nibiru
Indexer (HeartMonitor) client. Look for `HeartMonitor`, generated `GQL*` types,
and query builders.

### Sai Exchange
- `~/sai-web/webapp`: **Sai: web app** (lives in monorepo). Web
frontend and API integrations. This uses the "sai-keeper" GraphQL interface.
- `~/sai-perps` (`SaiDotFun/sai-perps`) contains the Sai protocol's Wasm and EVM
  contracts.
- `~/sai-keeper` indexes Sai events and runs GraphQL, DexPal REST, and
  executors.
- Use private agent skill `eng-sai` for contracts, Keeper implementation, and
  Keeper PostgreSQL. Use agent skill `sai` for trading and protocol reads.
- `~/nibiru/lib/sai-trading`: **Sai: Trading bot automation service**
- `~/sai-docs`: Public-facing user documentation for Sai. Great conceptual
  resource.
- `~/open-sai`: **Open Sai, the public monorepo for Sai**
  ([Unique-Divine/open-sai](https://github.com/Unique-Divine/open-sai)). It
  serves two functions. First, it exports curated work from the private Sai
  repos (docs, EVM code, public contract interfaces) so people can follow
  shipping progress; export PRs carry a label and merge automatically after
  CI. Second, it hosts code developed natively in public: the Python trader
  CLI under `cli/` and the planned trader MCP. Design lives in boku epics
  `epics/26-10-13-open-sai/` (exporter) and `epics/26-11-13-Sai-AI/` (CLI,
  MCP, profiles).

### Nibiru public site, docs, and wallet app
- `~/nibi-web`: **Combined Nibiru website**, `NibiruChain/nibi-web`.
  Astro marketing and blog source lives in `src/`. VitePress docs live in
  `docs-v2/`, with content synced from `nibiru/docs`. React wallet app source
  lives in `app/`. One Bun workspace builds `/`, `/docs`, and `/app` into `dist`
  for a shared Firebase release. Use root `just dev`, `just build`, and
  `just preview`; focused app commands remain available.
- Legacy names `nibi-home-site`, `home-site`, and `nibi-webapp` route maintained
  work to `nibi-web`, or `nibi-web/app` for app features. Existing old worktrees
  use `nibi-web-*` names when retained for user branches and history. The main
  checkout is `~/nibi-web`; linked worktrees share its Git directory.
  Do not delete or repurpose worktrees with unique work.
- Archived `NibiruChain/nibi-webapp` retains historical app PR discussions and releases.
  New app PRs belong in `NibiruChain/nibi-web`.

### Infrastructure (IaC)
- `~/nibi-iac`: **Infrastructure as code (Terraform)**. Source of truth for live deployments,
  DNS, and endpoints. Provisions GKE clusters, RPC/archive endpoints, indexer (Heart Monitor) GraphQL,
  sai-keeper GraphQL/REST, monitoring (Grafana, PagerDuty). For detailed repo connections and
  how nibi-iac deploys other services, see [REFERENCE.md](./REFERENCE.md). | `terraform/` (environments:
  `dev-gcp`, `itn2-gcp`, `mainnet-gcp`, `nibiru-gcp`), `terraform/_modules/` (e.g. `sai-keeper`,
  `go-hm-graphql`, `heart-monitor`)

### Personal, Blog, Boku Workspace
- `~/boku`: **Personal knowledge base and project hub.** Monorepo for sandboxing, backups, and external brain. Use when working on epics, specs, Nibiru notes, focustime, or scripts that span nibiru, sai-perps, sai-web. Contains: `epics/`, `nibi/` (addr-book, cook), `free/` (todos, journal), `sde/`, `jiyuu/` (focustime, mdtoc), `scripts/`. Bun/TS + Go + Rust. Run `just test`, `just install`.
  - Boku, its `dotfiles` submodule, and Jiyuu keep one branch per machine: `ud/userbox` on the laptop, `ud/homebox` on homebox, and `ud/googlebox` on googlebox. Commit work in progress there, merge `origin/main` into it after a PR merges, and never check out `main` in the main checkouts. To move work to the other machine, merge one machine branch into the other.
- `~/boku/jiyuu/mcp`: **Discord, Slack, and Telegram MCP servers.** Source for npm packages `@uniquedivine/mcp-slack` and `@uniquedivine/mcp-discord` and PyPI package `uniquedivine-telegram-mcp`, one directory each (`slack/`, `discord/`, `telegram/`). Read `mcp/README.md` for installs and releases. A tool missing from a running server usually means an older installed version: call its `mcp_info` tool, then restart the client to pick up the latest release.
- `~/boku/jiyuu/mori`: **Mori.** Code graph source and release tooling. Use agent skill `mori-graph`.
  The older C fork checkout at `~/codebase-memory-mcp` is available for rollback and reference.
- `~/ud-web`: **Personal site (Firebase Hosting).** Astro 7 + Tailwind. Blog
  content in `src/content/post/` (schema in `src/content.config.ts`). Site config
  `src/config.yaml`, nav `src/navigation.js`. Run `just dev`, build `just b`,
  deploy to Firebase Hosting with `just deploy`.

### Source for Tools We Run

Read these clones to check what a tool can do before saying it can't. A clone can be
newer or older than the installed version, so compare versions first. `dotfiles`
means `~/boku/dotfiles`.

- `~/codex`: OpenAI Codex CLI, `openai/codex`. Look in `codex-rs/` for hooks and MCP.
- `~/grok-build`: Grok Build CLI, my fork of `xai-org/grok-build`. Config: `dotfiles/grok/`.
- `~/gmailctl`: Gmail filters as code, `mbrt/gmailctl`. My wrapper and setup: `dotfiles/email/`.
- `~/postiz-app`: Postiz server and API types, `gitroomhq/postiz-app`. Use agent skill `postiz`.
- `~/postiz-agent`: Postiz CLI, `gitroomhq/postiz-agent`. Installed from `dotfiles/bun/global/`.
- `~/xurl`: X's official API CLI, `xdevplatform/xurl`. Pinned in `dotfiles/mise/`.
- `~/wacli`: WhatsApp CLI, `openclaw/wacli`. Pinned in `dotfiles/mise/`.
- `~/omarchy`: my fork of the Omarchy desktop, `omacom/omarchy`. Use agent skill `omarchy`.
- `~/photocraft`: image editor and CLI, `storytold/photocraft`. Use agent skill `photocraft`.

## GitHub Remotes and Git Cloning

### Repos with Prefix "sai-" or "nibi-" (`~`)

Nibiru work lives under org **`NibiruChain`**. Local directory names often **differ** from the repository slug (e.g. clone `go-ethereum` into **`nibi-geth`**). **`gh repo list NibiruChain`** lists canonical slugs for your account.

| Local folder | Remote |
|--------------|--------|
| `nibiru` | `git@github.com:NibiruChain/nibiru.git` |
| `nibi-geth` | `git@github.com:NibiruChain/go-ethereum.git` |
| `nibi-go-hm` | `git@github.com:NibiruChain/go-heartmonitor.git` |
| `nibi-ts-sdk` | `git@github.com:NibiruChain/ts-sdk.git` |
| `nibi-web` | `git@github.com:NibiruChain/nibi-web.git` |
| `sai-web` | `git@github.com:NibiruChain/sai-web.git` |
| `sai-perps` | `git@github.com:SaiDotFun/sai-perps.git` |
| `sai-keeper` | `git@github.com:NibiruChain/sai-keeper.git` |
| `sai-docs` | `git@github.com:NibiruChain/sai-docs.git` |
| `open-sai` | `git@github.com:Unique-Divine/open-sai.git` (personal org) |
| `nibi-iac` | `git@github.com:NibiruChain/iac.git` |

Other entries in this map: **`wasm-cosmwasm`** → `git@github.com:CosmWasm/cosmwasm.git`; **`boku`** → `git@github.com:Unique-Divine/boku.git` (personal).
The archived Nibiru forks are `NibiruChain/go-wasmvm` and `NibiruChain/nibiru-wasm`;
cloning `NibiruChain/nibiru` provides their maintained replacements.

Copy-paste **`git clone`** commands, optional idempotent **`clone`** helper function, and notes on discovering org repos: [cloning.md](./cloning.md).
