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
