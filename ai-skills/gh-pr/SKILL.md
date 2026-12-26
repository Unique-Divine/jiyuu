---
name: gh-pr
description: Writes clear GitHub (gh) pull request (pr) descriptions from the current branch diff against a base branch. Defaults to `main` or the clear target branch the user specifies or is using for the PR. Use when the user asks for a PR description, pull request summary, or a markdown write-up for changes against a base branch.
---

# GH PR

## Purpose

Create a clear, logical pull request description for the current branch diff
against a base branch. A good PR body explains the problem, the decisions that
shape the implementation, and the resulting behavior, not merely the changed
files.

You're typically meant to use this skill in combination with `gh pr create`,
specifying the output as the body file. Or alternatively with `gh pr edit` if the
PR already has a body and you're making updates.

## Instructions

When using this skill:

1. Determine the comparison branch first:
   - Use the branch the user specifies when they name one.
   - Otherwise, default to `main`.
   - If the correct base branch is unclear, ask the user before drafting the
     pull request description.
   - If the repo clearly uses another default integration branch, such as
     `dev`, use that instead of assuming `main`.
2. Read any linked issue, epic, journal, design, or acceptance criteria before
   drafting. Treat agreed decisions and accounting/event semantics in those
   documents as source material for the body.
3. Resolve the local output path before drafting:
   - Use `gh repo view --json nameWithOwner` to get the repository's owner and
     name.
   - Convert `<owner>/<repo>` to `<owner>__<repo>` and sanitize it to lowercase
     letters, numbers, dots, underscores, and hyphens.
   - Use `${TMPDIR:-/tmp}/<owner>__<repo>/` as the repository directory.
   - Create the directory if it does not exist.
   - Use `${TMPDIR:-/tmp}/<owner>__<repo>/gh-pr.md` as the output path.
   - When several PRs for one repository are in progress at once, such as
     parallel agents, use `gh-pr-<branch>.md` in that directory, with `/` in
     the branch name replaced by `-`, so one draft does not overwrite another.
   - If that file already exists, read it before drafting its replacement.
   - When a task refers to `gh-pr.md`, read it from this path. Do not create,
     read, or stage `./gh-pr.md` in the repository root.
   - If the repository identity cannot be determined, report the blocker
     instead of falling back to the repository root.
4. Write a pull request description that explains the rationale behind the
   changes, not just the file-by-file edits. State what was broken or
   incomplete, why the chosen boundary or data contract is correct, and which
   existing semantics intentionally remain unchanged.
5. Put reviewer context in this order: the PR title and synopsis, `## Rationale`,
   `## Key Changes`, then any additional behavior-oriented sections. Keep
   `Rationale` and `Key Changes` unnumbered. Number only the additional topic
   headings as `## 1 - ...`, `## 2 - ...`, and so forth. The numbering improves
   scanning across distinct topics; it does not imply implementation order or
   runtime sequence.
6. For changes with non-obvious behavior, cross-system effects, accounting,
   migrations, or several related fixes, use the additional sections to explain
   the relevant logic. Name them for the subject, for example
   `## 1 - Partial-close behavior`, `## 2 - Borrowing settlement`, or
   `## 3 - Historical compatibility`, rather than using implementation-oriented
   headings.
7. For migrations, accounting changes, data-contract cutovers, or asynchronous
   authority/fallback behavior, lead the relevant additional section with a
   compact ASCII flow or field map. Use prose afterward only for the rationale
   the flow cannot convey. Do not use Mermaid.
8. Do not add a dedicated `Validation`, `Testing`, or similarly named section,
   and do not enumerate routine test, lint, build, formatting, or check runs.
   Mention test strategy or coverage only when it materially changes or creates
   a reviewer-relevant risk; place that context in the most relevant
   behavior-oriented section.
9. Keep the writing concise and non-repetitive, but do not omit the reasoning
   that a reviewer needs to validate the design.
10. Save the final output to `${TMPDIR:-/tmp}/<owner>__<repo>/gh-pr.md` and
    tell the user that path.

## Output format

Use this structure:

````markdown
# <Short PR title>

<One short synopsis paragraph explaining the change and why it exists.>

- Closes <gh-issue-link> (If applicable, not all PRs pertain to issues)
- Fixes <gh-issue-link> And please don't only write "#<issue-number>" format
because it makes the copy particular to the repo the pull request or issue is in.

## Rationale

<What was inconsistent, missing, or unsafe? Why is this event/data/model
boundary the right fix? Which related semantics deliberately do not change?>

## Key Changes

1. <Important change with rationale>
1. <Important change with rationale>

## 1 - <Behavior or logic topic>

```text
old source / behavior  -> replacement
authority source       -> fallback when unavailable
```

<Explain the important behavior, invariants, compatibility boundary, and
decision-making context. When useful, lead with a compact ASCII field map,
lifecycle, or state flow.>

## 2 - <Another behavior or logic topic>

<Add numbered topic-specific sections only when the PR has more than one
distinct behavior reviewers need to understand. The numbers aid scanning; they
do not describe implementation or runtime sequence.>

````

## Images and Video

To put a screenshot or recording in a PR body, upload it with flag `--attach`
of commands `gh pr create` and `gh pr edit`. Reference each file from the body
by relative path, and the command rewrites the reference to the uploaded
asset's URL:

```markdown
![Dashboard at phone width](./dashboard-phone.png)
```

```sh
gh pr edit 123 --body-file gh-pr.md \
  --attach ./dashboard-phone.png --attach ./dashboard-desktop.png
```

- Keep the image files beside the body file. A path in the body file resolves
  from that file's directory, then from the working directory.
- An attached file that the body does not reference is appended to the end.
- To set alt text for an unreferenced image, write it after `#`, as in
  `--attach './login.png#The login error state'`.
- Commands `gh pr comment`, `gh issue create`, and `gh issue comment` take the
  same flag.
- Do not commit screenshots to the PR branch or push them to a separate
  branch to get a URL. Run `gh pr edit --help` if flag `--attach` is missing;
  the installed `gh` may predate it.

## Link a newly created PR to its author

After each successful creation in a Herdr agent pane, register the URL
returned by GitHub when the local helper is installed. Run this for each
owned layer of a stack, including drafts. Preserve the URL for the user.

```sh
if [ "${HERDR_ENV:-}" = 1 ] && [ -n "${HERDR_PANE_ID:-}" ] &&
   command -v herdr-pr-link >/dev/null 2>&1; then
  herdr-pr-link "$pr_url" ||
    printf 'PR created at %s. Registration failed. Retry only the link.\n' "$pr_url" >&2
fi
```

Set `pr_url` from the successful creation result. If registration fails,
report the existing PR URL and retry only the link. Never repeat creation
to repair tracking. Editing, mentioning or reviewing someone else's PR
does not establish ownership. Linking does not subscribe the chat to CI.

## Stark Jobs

When a PR implements a Stark job, end its body with exactly one line, `Stark job: j-example`, naming that job. Stark uses this line to find open and merged PRs for the job.

## Why write "- Closes ..."

 - This syntax above is for magic GitHub keywords that [link the pull 
 request to the issue](https://docs.github.com/en/get-started/writing-on-github/working-with-advanced-formatting/using-keywords-in-issues-and-pull-requests).
- It's also essential that you **use the bullet point** when writing the pr link
keyword statement, because the bullet point makes the issue title readable in the
GitHub user interface. This lets the reference read semantically rather than
requiring the user to open the issue to see what the number means.


## Style

- Prefer clarity over cleverness.
- Do not repeat the same point in multiple sections.
- Lead with the outcome, then give reviewers the rationale and logic they need
  to assess correctness.
- Explain non-obvious tradeoffs explicitly. 
  Examples: 
    - A new field is canonical
  but a legacy fallback remains for historical data. 
    - A total excludes a separate accounting component. This is intentional
    because of <reason>
    - An operation preserves a state-transition event while moving fee details to
    a normal receipt.
- Always place `## Key Changes` immediately after `## Rationale`.
- Use numbered lists for the `## Key Changes` section, writing each item with
  `1.` so the markdown source is easy to reorder.
- Keep the description easy to scan with short paragraphs and direct headings.
  Prefer behavior-oriented sections over a chronological implementation diary.
  Keep `Rationale` and `Key Changes` unnumbered, and number only subsequent
  topic headings as `## 1 - ...`, `## 2 - ...`, and so forth. This numbering is
  for scanning, not sequencing; use only as many sections as the distinct fixes
  need.
- For multi-source, lifecycle, migration, or fallback behavior, prefer compact
  ASCII diagrams and review invariants over prose-only explanations. Do not use
  Mermaid.
- Exclude routine validation logs. Do not create dedicated validation or
  testing sections, and mention test strategy or coverage only when it is a
  meaningful change or reviewer risk.
