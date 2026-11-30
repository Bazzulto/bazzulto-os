---
name: bazzulto-docs
description: Write or update Bazzulto documentation and code comments so a newcomer can find where things start and follow them. Use when adding or changing a subsystem, a syscall, a boot step, a file format or a public API, when writing a README, walkthrough, spec, RFC or ADR, or when asked to document or explain code.
---

# Writing Bazzulto documentation

The reader is a student who knows C or Rust and basic OS theory, but has never seen this codebase.
Readers of other hobby kernels most often fail at one question: **where does this start, and what runs next?**
Every document must answer that question for its topic before anything else.

## The five kinds of document

Use exactly one kind per file. Mixing them is what makes docs unreadable.

| Kind | Path | Answers | Lifetime |
|---|---|---|---|
| Walkthrough | `docs/explanation/walkthroughs/` | "What happens, step by step, when X?" | Updated when the path changes |
| Subsystem README | `<subsystem dir>/README.md` | "What is this folder, and where do I start reading?" | Updated with the code |
| Spec | `docs/specs/` | "What exactly is the contract?" (ABI, formats, invariants) | Normative; changed in the same PR as the code |
| RFC / ADR | `docs/rfcs/`, `docs/decisions/` | "What do we propose?" / "What did we decide, and why?" | Frozen once accepted |
| Guide | `docs/guides/` | "How do I do X?" (build, run, write an app) | Updated when the steps change |

`ARCHITECTURE.md` at the repo root is the map: one screen per layer, links to every subsystem README and walkthrough. Read it first. Keep it short.

## Rules for every document

1. **Entry point first.** The second paragraph names the first function or file to read, with its path.
2. **Point at symbols, not line numbers.** Write `kernel/src/scheduler/mod.rs` `Scheduler::schedule`. Line numbers rot within a week.
3. **One idea per sentence.** Short sentences. Active voice. Present tense.
4. **Define every term on first use**, or link it to `docs/glossary.md`. Spell out every acronym the first time (Exception Syndrome Register, ESR_EL1).
5. **Show, then explain.** A diagram, a code excerpt or a concrete example comes before the abstraction.
6. **Say why.** For every non-obvious choice, give the reason and the alternative that was rejected.
7. **Cite the source of truth** for hardware facts: document and section (ARM ARM DDI 0487 §D13.2.37, POSIX.1-2017 `waitpid`).
8. **Mark what is not done.** Write "Not implemented:" or "Limitation:", and give the issue id.
9. **No forward references without a link.** If a step depends on something explained later, link to it.
10. **English only.** Prose explains the code; it does not copy the code.

## Diagrams

- Use Mermaid for flows (`sequenceDiagram` for calls across layers, `flowchart` for decisions, `stateDiagram-v2` for lifecycles).
- Use a file tree for layout and a table for byte formats (offset, size, field, meaning).
- Use at most about 12 nodes per diagram. Split anything larger.
- Every box in a diagram must be the name of a real function, file or struct, or must say clearly that it is a concept.

## Templates

### Subsystem README (`kernel/src/<subsystem>/README.md`)

```markdown
# <Subsystem name>

<One paragraph: what it does and what it does not do.>

## Start reading here
1. `<file>` `<function>`: <why this one first>.
2. `<file>` `<function>`: <what it leads to>.
3. `<file>` `<struct>`: <the central data structure>.

## Who calls it, and what it calls
<Callers into this subsystem, and the subsystems it depends on. A small diagram if it helps.>

## Contracts
<Invariants that are easy to break: locks held, IRQ state, ownership. Link to docs/specs/ when one exists.>

## Files
| File | Role |
|---|---|

## Limitations
<Known gaps, each with its issue id.>
```

### Walkthrough (`docs/explanation/walkthroughs/<topic>.md`)

```markdown
# What happens when <event>

<One paragraph: the trigger and the end state.>

<Mermaid sequence diagram of the whole path.>

## Step 1: <name>
Where: `<file>` `<symbol>`.
What happens: <2-5 sentences>.
Why it is done this way: <one sentence, if not obvious>.

## Step N: ...

## Where to go next
<Links to related walkthroughs and specs.>
```

Required walkthroughs (one each): power-on to shell prompt, a syscall from `write()` to the UART, a page fault and copy-on-write, `fork` + `exec`, a timer tick and context switch, signal delivery, opening a file on Btrfs, the Binary Permission Model prompt.

### Source file header

The first lines of every source file:

```rust
//! <Role of this file, in one sentence>.
//!
//! Entry points: `<fn>` (called from <caller>), `<fn>` (...).
//! See <docs path> for the walkthrough.
```

## Code comments: didactic, like an annotated textbook

Bazzulto's source is meant to be read and learned from, in the spirit of xv6. This deliberately overrides any "minimal comments" rule from elsewhere.

- Each function that does something non-trivial gets a short paragraph before it. It says what problem the function solves, how it does it in plain words, and what the reader should notice.
- Teach the concept the first time it appears in a file. For example: what a ticket lock is, why acquire/release ordering is needed, what copy-on-write means. Later occurrences link back instead of repeating it.
- Explain **why**, never restate **what** line by line. `// increment i` is noise. `// The ticket is taken before spinning so waiters are served in arrival order (FIFO).` is teaching.
- Every `unsafe` block gets a `// SAFETY:` line that names the invariant it relies on.
- Every system register write names the register, the bits and the source document.
- Every magic number gets a named constant or a citation.
- Long theory that spans several files belongs in a walkthrough. The code links to it.

## Documentation is part of "done"

A change is not finished until its documentation is updated, just as it is not finished until `make test` passes:

- a new or changed subsystem updates its README
- a changed path through the system updates its walkthrough
- a changed contract, ABI or format updates its spec

`make test` runs a docs check script (planned: `tools/check_docs.py`). The script fails when a path or symbol named in a document no longer exists, or when a subsystem directory has no README.

## Checklist before finishing

- [ ] A newcomer can find the entry point from `ARCHITECTURE.md` in two clicks.
- [ ] Every path and symbol named in the doc exists (check with grep).
- [ ] Every term is defined or appears in the glossary.
- [ ] Every diagram renders and uses only real names.
- [ ] If code changed, the spec and the walkthrough changed in the same change.
- [ ] Limitations list their issue ids.
