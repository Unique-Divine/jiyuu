# Mori Port Follow-Up Evidence

## First Landing

Stark job `j-60224113` targeted at least 30 issues closed by the first landing.
On 2026-12-01, PR #1306 landed on main at commit
`18732587320ea3e75d7f41a6ea81ba1e14147ed1`. GitHub records all five stack
members as merged. Ten distinct issues were linked for closure, and GitHub
records all ten closed as completed within eleven seconds of the #1306 merge.
The first landing fell 20 issues short of the target. [Merged PR #1306](https://github.com/Unique-Divine/jiyuu/pull/1306)

| PR | Linked Issues |
| --- | --- |
| [#1296](https://github.com/Unique-Divine/jiyuu/pull/1296) | #491, #555 |
| [#1297](https://github.com/Unique-Divine/jiyuu/pull/1297) | #460, #461, #462, #497 |
| [#1298](https://github.com/Unique-Divine/jiyuu/pull/1298) | #188, #190 |
| [#1299](https://github.com/Unique-Divine/jiyuu/pull/1299) | #478, #811 |
| [#1306](https://github.com/Unique-Divine/jiyuu/pull/1306) | None |

The hosted checks passed on tip `edba9dc230455e40e0c23b50076722039401d7d2`
after an earlier failure. Googlebox unstacked the PRs and merged #1306 into main.
Stark rejected the original evidence on the first-landing count and the
requirement for a single tip run and an atomic stack merge. Later closures
count toward follow-up work. [Passing tip checks](https://github.com/Unique-Divine/jiyuu/actions/runs/46600157740)

## Current Cluster Inventory

The 2026-12-02 snapshot has 76 open Jiyuu issues, including 51 labeled `Z-mori`.
Eighteen of those are cluster trackers. The trackers show 270 unchecked rows
and eight checked rows. Some unchecked rows are already covered on main.
Of the 33 other open Mori issues, nine are blocked and ten have `S-impl`
without `S-blocked`. Resolver ownership stays with the live worker and
closure stacks. [Closure execution #1410](https://github.com/Unique-Divine/jiyuu/pull/1410) · [Parallel resolver workers #1411](https://github.com/Unique-Divine/jiyuu/pull/1411)

- **TypeScript #1289.** Main at `824a0e5a` already asserts the second
  `instanceof` target and both ordered `typeof` cases. PR #1407 adds the
  shared literal tag and the receiver-storage and cross-file JSDoc fixtures.
  The merged #1198 description now links the original narrowing review from
  its narrowing entry and places the issue bullets below the synopsis.
  Standalone issues #528 and #554 are already closed.
  [Main fixtures](https://github.com/Unique-Divine/jiyuu/blob/824a0e5afb3e38347a298feaae7c0bbc22e382e4/mori/tests/test_ts_lsp.c#L8240-L8266) · [Provenance correction](https://github.com/Unique-Divine/jiyuu/pull/1198) · [PR #1407](https://github.com/Unique-Divine/jiyuu/pull/1407)
- **PHP #1290.** PR #1408 covers the comment-heavy callable scan, reverse
  short-name registration, the real narrowing parent, and the cross-file
  section heading. The remaining driver comparison exercises both registration
  orders and checks the winning call rows and source spans.
  Homebox job `43a82df5-a893-4155-aa05-0ad4f8608481` passed these assertions
  against the pinned C source at `8bdd8fc20327fcfea4d920138fef77a3b00ca1ef`.
  Standalone issue #502 is already closed.
  [PR #1408](https://github.com/Unique-Divine/jiyuu/pull/1408) · [Driver review #1320](https://github.com/Unique-Divine/jiyuu/pull/1320)

## Perl Calls With One and Two Workers

At Jiyuu `d62c494b`, indexing with two workers dropped the Perl `render` and
`greet` calls. Rust and C dropped the same two edges, so this was shared behavior
and not a port regression.
[#1931](https://github.com/Unique-Divine/jiyuu/pull/1931) fixed it in Mori. The
frozen C reference still drops them. The table shows the state before the fix.
Stark job `j-44243ea1` asked for this comparison.

An earlier session compared 31 files indexed sequentially with 51 files indexed
by two workers, which changed the corpus and the worker mode together. The runs
below add the same 51 files indexed sequentially. Each cell applies to both
implementations.

| Files | `CBM_WORKERS` | Logged Mode | `render` | `greet` | All `CALLS` |
| --- | --- | --- | --- | --- | --- |
| 31 | 2 | sequential | 1 | 1 | 120 |
| 31 | 1 | sequential | 1 | 1 | 120 |
| 51 | 1 | sequential | 1 | 1 | 120 |
| 51 | 2 | parallel | 0 | 0 | 118 |

In every row, Rust and C produced the same set of `CALLS` source and target
pairs. On the 51 files, the sequential and parallel sets differ only by the two
Perl edges.

- **Rust:** Jiyuu `d62c494b73b48e36646dabf66fe0b8cd5a8740da`, debug build with
  feature `c-backend`.
- **C:** the frozen reference at `8bdd8fc20327fcfea4d920138fef77a3b00ca1ef`,
  binary SHA-256
  `b49899d315d9958633775ad331870a76d40ff8c8feb8aded00c21a0c9cd859b3`.
- **31 files:** every path in `tests/fixtures/resolver/expected.tsv`, tree hash
  `17ee7aa62ba95a4c5f0f271d91d7f2ef750ca576b752ea7fec1bb054b2c7c072`.
- **51 files:** the same files plus `padding_31.py` to `padding_50.py`, tree hash
  `524ff199b7ebeb6ea503e934e73672b88830e2ff2e07d27d93fe81e0bce40978`. File
  `padding_N.py` holds `def padding_N():`, then `pass` indented by four spaces,
  and ends with a newline.

Test `resolver_occurrences_reach_the_graph` builds both corpora, runs rows 1, 3
and 4 on both binaries and prints the Perl counts. With two workers, it requires
the Perl calls from Mori and requires the C reference to lack them. Any other
difference between the two fails the test. From `mori/`, after `just grammars`:

```bash
reference=/absolute/path/to/reference
python3 scripts/c_reference_cache.py ensure linux-x64 "$reference"
cd jiyuu-mori
MORI_C_REFERENCE_BIN="$reference/codebase-memory-mcp" cargo test --locked \
  --features c-backend --test resolver_acceptance -- --nocapture
```

Each run above used an empty cache and runtime directory and this command:

```bash
CBM_WORKERS=1 CBM_PROFILE=1 CBM_LOG_LEVEL=info CBM_CACHE_DIR="$run/cache" \
  CBM_RUNTIME_DIR="$run/rt" "$binary" cli --quiet index_repository \
  --repo_path "$corpus" --name test --mode full
```

`CBM_PROFILE=1` keeps the worker log. The logged mode is the `pipeline.mode` line
in `$run/cache/logs/.worker-log-*`.

To recompute a tree hash, run this in the corpus directory:

```bash
find . -type f | LC_ALL=C sort | xargs sha256sum | sha256sum
```
