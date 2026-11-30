# Explanation

Documents that explain how Bazzulto works and why, for a reader who wants to understand rather than to do a task.

## Walkthroughs

A walkthrough follows one event through the system, step by step, naming the file and function at each step.

| Walkthrough | Status |
|---|---|
| [What happens from power-on to the shell prompt](walkthroughs/boot-to-shell.md) | Written |
| A syscall from `write()` to the UART | Not written |
| A page fault and copy-on-write | Not written |
| `fork` + `exec` | Not written |
| A timer tick and a context switch | Not written |
| Signal delivery | Not written |
| Opening a file on Btrfs | Not written |
| The Binary Permission Model prompt | Not written |

The list of required walkthroughs comes from [`.claude/skills/bazzulto-docs/SKILL.md`](../../.claude/skills/bazzulto-docs/SKILL.md), which also has the template.

## Topics

A topic document explains one idea that spans several subsystems.

| Topic | What it explains |
|---|---|
| [Hardware abstraction](hardware-abstraction.md) | What a HAL is, how Bazzulto finds its devices, ARM-standard versus board-specific hardware, and what a port to a real board involves |

## Related

- [`ARCHITECTURE.md`](../../ARCHITECTURE.md): the map of every layer, with links to each subsystem README.
- [Glossary](../glossary.md): terms such as EL1, vDSO, HHDM and BPM.
