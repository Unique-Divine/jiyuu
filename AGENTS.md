Use native `bun check` for TypeScript type checking; retain compilers for emitted output and framework-specific validation.

Read [GITHUB.md](GITHUB.md) before assigning issue or PR labels or changing
GitHub automation. Repository zone mappings live there and in `.github/labeler.yml`.

For Mori resolver fixtures, commit the fixture source and the expected rows
that reference it together so acceptance tests can read the source at every
commit.

## Architecture Decisions

Write numbered ADRs directly in `docs/`. Mori keeps its own sequence in
`mori/docs/`. Use the next number in the target directory and link the record
from the owning README. Include an H1 title and H2 headings for `Status`,
`Context`, `Decision` and `Consequences` so [Mori can index the record](ai-skills/mori-graph/workflows/adrs.md).
