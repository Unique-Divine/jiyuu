---
name: ud-writing-tech
description: >-
  Improving writing with for specs, implementation, notes, retrospectives, and
  docs using Unique's principles on language specifity and general engineering
  writing. This skill is for prose akin to what we'd see in a well-written
  graduate phsyics textbook. Great for agent skills
---

# UD writing tech

Use this skill to write and edit clear technical prose. Bias yourself toward clear and rigorous wording that makes communication clear, even when it departs from general style rules.

<!-- toc -->
- [General guidance](#general-guidance)
- [Qualify code symbols with entity type](#qualify-code-symbols-with-entity-type)
- [How strict to be](#how-strict-to-be)
- [Formatting conventions](#formatting-conventions)
- [Prose conventions](#prose-conventions)
- [Editing checklist](#editing-checklist)
- [References](#references)
<!-- tocstop -->

## General guidance

- Write for readers who work with code, schemas, databases, APIs, commands,
  services, and operational systems.
- Make the entity type clear when referring to code-formatted symbols.
- Be cogent, yet don't let brevity create ambiguity.
- Adapt these guidelines when another wording makes the document clearer.

## Qualify code symbols with entity type

When referring to a named code symbol, data object, or tool in prose, add a noun
that tells the reader what it is.

Backticks identify the exact symbol. The surrounding noun tells the reader what
the symbol is.

#### Prefer qualified symbols for named entities, especially as it pertains to the `lexicon-domain-lang` skill patterns. 

Examples:
- table `stats_perp_by_user`
- "database column `market_id`", OR "the `market_id` column of the X table", OR "column `X.market_id`"
- GraphQL field `volume`, GraphQL type `PerpBorrowing`
- function `Delegation`, OR better fn `Delegation`, OR the `Delegation` fn is even better
- agent skill `nibiru-cli`
- command `just fmt`
- REST endpoint `GET /dexpal/v1/stats`
- file `graphql/graph/perp.graphqls`
- service `StatsRefresher`

#### Avoid bare references when the entity type is not obvious. 

- `stats_perp_by_user` refreshes
- `Delegation` handles this
- use `nibiru-cli`
- run `just fmt`

Better:
- table `stats_perp_by_user` refreshes
- function `Delegation` handles this
- use the `nibiru-cli` agent skill
- run command `just fmt`

## How strict to be

- Add a qualifier on first use in a section, as you would define a term or spell
  out an abbreviation.
- In specs, repeat qualifiers when readers need them to understand a reference.
- Relax the rule when repeated qualifiers make a paragraph noisy and the entity
  type is already clear.
- Use judgment about how often to repeat qualifiers. Each reference should be
  clear to the reader.
- Use abbreviations such as `proc`, `fn`, `func`, `db column`, and `GQL field`
  in drafts and working notes when readers understand them.
- If the user asks for a polished style or says not to use abbreviations, prefer
  fuller labels like SQL procedure, function, database column, and GraphQL field.

## Formatting conventions

- Use code font for exact code-related text: filenames, paths, commands,
  symbols, class names, method names, database objects, GraphQL objects, API
  fields, config keys, HTTP methods, and status codes.
- Use bold for UI elements and run-in labels, not as a substitute for code font.
- Use Title Case for headings. Capitalize major words and the first and last words; keep short articles, conjunctions, and prepositions lowercase unless they start or end the heading. Preserve literal code identifiers.
- In Markdown, capitalize the first prose word after a label colon or separating dash, even when the label is lowercase; preserve literal code, identifiers, URLs, and paths.
- Use standard American spelling and punctuation.
- Use serial commas.
- Avoid underlining except for links.

## Prose conventions

1. Prefer active voice. Make clear who or what performs the action.
2. Put conditions, circumstances, or goals before instructions when that helps
  readers skip irrelevant content.
3. Use present tense for current behavior.
4. Avoid future-tense promises unless distinguishing a future action is necessary.
5. Avoid time-sensitive words like now, new, currently, soon, and as of this
  writing in durable docs.
6. Use claims readers can verify. Avoid unsupported words such as best, simplest,
  fastest, never, always, ensure, and guarantee.
7. Define domain jargon on first use when the reader might not already know it.
And repeat definitions as needed for long agent chat discussions.
8. Avoid anthropomorphism when literal wording is clearer.

## Editing checklist

When editing technical docs:

1. Identify ambiguous bare code symbols.
2. Add entity-type qualifiers where they improve clarity.
3. Check whether the first use in each section is clear enough for a reader who
   knows the domain but not this code.
4. Remove repeated qualifiers when they become noisy.
5. Verify that exact symbols use code font.
6. Tighten sentences that rely on vague pronouns such as it, this, that, or they.
7. Keep examples concrete and domain-specific.

## References

Read [resources.md](resources.md) when you need additional style guidance.
