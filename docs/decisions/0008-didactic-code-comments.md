# 0008: Source code carries didactic comments

- Status: accepted (applied gradually, bz-7a5)
- Date: unknown (recorded in `.claude/skills/bazzulto-docs/SKILL.md`; bz-7a5 created 2026-11-28)
- Deciders: project owner

## Context and problem statement

Bazzulto is an academic project: the owner and other readers learn operating systems by reading it.
A common style rule says "comment as little as possible".
How much should the code explain?

## Decision drivers

- A student who knows C or Rust but not this codebase must be able to follow the code.
- Hardware facts must be traceable to a source document.

## Considered options

- Minimal comments; theory lives only in external docs
- Didactic comments in the spirit of xv6, with long theory in walkthroughs

## Decision outcome

Chosen option: "Didactic comments", which deliberately overrides any "minimal comments" rule for this repository.
Each non-trivial function gets a short paragraph on what problem it solves and how.
A concept is taught the first time it appears in a file.
Every `unsafe` block gets a `// SAFETY:` line, every system register write names the register, bits and source document, and every magic number is named or cited.
Theory that spans several files goes to a walkthrough in [`docs/explanation/walkthroughs/`](../explanation/README.md), and the code links to it.

### Consequences

- Good: the code is readable as a textbook; contracts are visible where they apply.
- Bad: comments can go stale; the planned docs check (`tools/check_docs.py`, bz-7a5) catches only paths and symbols, not wrong prose.

### Confirmation

The full rules are in [`.claude/skills/bazzulto-docs/SKILL.md`](../../.claude/skills/bazzulto-docs/SKILL.md), section "Code comments: didactic, like an annotated textbook".
