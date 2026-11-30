# Bazzulto documentation

Start with [`ARCHITECTURE.md`](../ARCHITECTURE.md): it is the map of the system, one section per layer, with a link to the README of every subsystem.
Then read the walkthrough [What happens from power-on to the shell prompt](explanation/walkthroughs/boot-to-shell.md).
Unfamiliar terms are in the [glossary](glossary.md).

## The five kinds of document

Each file is exactly one kind. Mixing kinds is what makes documentation hard to read.

| Kind | Folder | Answers | Changes when |
|---|---|---|---|
| Guide | [`guides/`](guides/) | "How do I do X?" (build, run, test, write a program) | the steps change |
| Explanation | [`explanation/`](explanation/README.md) | "How does X work, and why?" Walkthroughs follow one event step by step. | the path through the code changes |
| Spec | [`specs/`](specs/README.md) | "What exactly is the contract?" (ABI, formats, encodings). Normative: describes current behaviour. | in the same change as the code |
| RFC | [`rfcs/`](rfcs/README.md) | "What do we propose?" A substantial change, before it is built. | frozen once accepted or rejected |
| Decision (ADR) | [`decisions/`](decisions/README.md) | "What did we decide, and why?" | never; a new ADR supersedes an old one |

Subsystem READMEs (`kernel/src/<subsystem>/README.md`, `userspace/.../README.md`) live next to the code and answer "what is this folder, and where do I start reading?".

The writing rules and templates are in [`.claude/skills/bazzulto-docs/SKILL.md`](../.claude/skills/bazzulto-docs/SKILL.md).

## Releases

- [`releases/roadmap.md`](releases/roadmap.md): every version from 0.1 to 2.0, with its theme and milestones (M1 to M15, N1 to N11).
- [`releases/1.0.md`](releases/1.0.md): what release 1.0 includes, what must be fixed first, and how to install and run it.
- [`releases/archive/`](releases/archive/): the original Spanish roadmaps, kept for their full task lists.

## Other folders

- [`debt/`](debt/README.md): technical debt, one file per area, each item linked to its issue. It supersedes `DEBT.md` (Spanish), which will be removed once the work in progress lands.
- [`references/`](references/): ARM reference PDFs (exception model, generic timer, memory management).
- `wiki/` is a git submodule (the GitHub wiki); it is not checked out in this tree.

## Guides

- [Build and run](guides/build-and-run.md)
- [Run the tests](guides/run-the-tests.md)
- [Add a test case](guides/add-a-test-case.md)
- [Write a first program](guides/write-a-first-program.md)
