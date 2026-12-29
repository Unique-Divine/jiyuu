# Unique-Divine/自由 (jiyuu)

(1) Rigorous notes and solutions for core algorithms and computing fundamentals broken down for deliberate practice with Anki. (2) A monorepo of libraries and CLI tools I use regularly as a software engineer.

## ⚡jiyuu

| Path | Description |
| ---- | ----------- |
| [evolve-sqlite](./evolve-sqlite/README.md) | SQLite migration planning, verified backups, rehearsal, and guarded apply |
| [herdr-jiyuu](./herdr-jiyuu/README.md) | Herdr plugin for editing tabs and panes as text in Neovim, with quick pickers and layouts |
| [mcp](./mcp/README.md) | Slack and Telegram MCP servers, with source baselines for upstream comparison |
| [mori](./mori/README.md) | Mori (森), local code-intelligence MCP server, formerly Codebase Memory MCP; C build with pinned Tree-sitter grammars |
| <span style="white-space: nowrap;">📂 [ai-skills](./ai-skills/)</span> | Cursor/LLM agent skills for recurring workflows, repo navigation, PRs, chain queries, and data lookups |
| <span style="white-space: nowrap;">📂 [algos](./algos/algos-notes.md)</span> | Algorithm practice problems with Go implementations and Anki-formatted notes for deliberate practice |
| <span style="white-space: nowrap;">📂 [ctxcat](./ctxcat/README.md)</span> | File to context convertor for pasing files to feed LLMs. Similar to `cat` and `bat`. |
| <span style="white-space: nowrap;">📂 [gocovmerge](./gocovmerge/README.md)</span> | Go coverage profile merger with modern CLI features |
| <span style="white-space: nowrap;">📂 [mdtoc](./mdtoc/README.md)</span> | Markdown table of contents (TOC) generator |
| <span style="white-space: nowrap;">📂 [tmux-agent-watch](./tmux-agent-watch/README.md)</span> | Rust observer for visible Cursor CLI, Codex CLI, Claude Code, and Grok activity in tmux panes |
| <span style="white-space: nowrap;">📂 [winfixtext](./winfixtext/README.md)</span> | Fixes Windows encoding issues and corrupted LLM text outputs |
| <span style="white-space: nowrap;">📂 [ts-pkg/bash](./ts-pkg/bash/README.md)</span> | Production TypeScript scripting library (bun install `@uniquedivine/bash`) for robust scripts with Bun runtime |
| <span style="white-space: nowrap;">📂 [ts-pkg/jiyuu](./ts-pkg/jiyuu/README.md)</span> | TypeScript package mimicking Rust/Go functionality |
| <span style="white-space: nowrap;">📂 [discord-nibiru](./discord-nibiru/README.md)</span> | Discord moderation bot for Nibiru community |
| <span style="white-space: nowrap;">📦 scripts</span> | Scripts crate in Rust |
| <span style="white-space: nowrap;">├── justfile</span> | Runs project-specific commands |
<!-- | <span style="white-space: nowrap;">└── README.md</span>  | ... | -->

## Architecture Decisions

- [ADR 01: Shared Slack MCP Daemon](docs/01-slack-mcp-daemon.md)
- [ADR 02: Shared Discord MCP Daemon](docs/02-discord-mcp-daemon.md)
- [ADR 03: Release herdr-jiyuu When Its Version Changes on Main](docs/03-version-driven-crate-releases.md)
- [ADR 04: Save the Sitrep Handoff Before Closing a Chat](docs/04-sitrep-retirement.md)

## `ai-skills`

`ai-skills/` is the public skill distribution location for this repository.
Each skill is a small, task-focused directory with a `SKILL.md` entrypoint
and, when needed, supporting docs like `reference.md`, `REFERENCE.md`,
`examples.md`, or schema notes. Public skills omit `metadata.private`. Do
not nest a public skill under a jiyuu package directory.
Use the filename `SKILL.md` only at `ai-skills/<skill>/SKILL.md`.

Current skills cover workflows such as:

- [simplifying code across a system](ai-skills/simplify-reduce-complexity/SKILL.md)
- writing commit messages and PR summaries
- routing work across related repos
- querying Nibiru via `nibiru` or EVM RPC
- querying indexer, Sai GraphQL, REST, and Postgres-backed data sources
- checking governance proposals and upgrade status

In practice, this directory is the repo's library of operational playbooks for
repeatable AI-assisted tasks.

## Hacking

Install `just` to run project-specific commands.

```bash
cargo install just
```

You can view the list of available development commands with `just -ls`.

Ref: [github.com/casey/just](https://github.com/casey/just)

### Rust Workspace

Run the Rust tests from the repository root.

```bash
just rust-test
```

The workspace shares the root `Cargo.lock` and `target/` directory. To test
one package, run `just test` from `gh-rev/` or `tmux-agent-watch/`. The
`tmux-agent-watch` integration tests require `tmux`.

Test and install recipes use `--locked` to fail if Cargo would change
`Cargo.lock`. Update and commit the lockfile with intentional dependency
changes.
