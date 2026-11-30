# RFC NNNN: <title>

- Status: draft | accepted | implemented | rejected
- Start date: YYYY-MM-DD
- Tracking issue: <bd issue id, or none>

Copy this file to `docs/rfcs/NNNN-short-title.md`, using the next free number.
An RFC proposes a substantial change: a new subsystem, a new on-disk format, a change to the syscall ABI, a new security model.
Small fixes and refactors do not need one.
Once accepted, the RFC is frozen; record later changes in a new RFC or an ADR in [`docs/decisions/`](../decisions/README.md).

## Summary

One paragraph: what the change is.

## Motivation

Why we want it. What problem it solves, for whom, and what happens if we do nothing.

## Guide-level explanation

Explain the proposal as if it already existed, to a user or a program author.
Show examples first: a shell session, a code excerpt, a file layout.

## Reference-level explanation

The exact design: data structures, syscalls, byte layouts, invariants, the files and symbols it touches.
Detailed enough that someone else could implement it.

## Drawbacks

Why we might not do this.

## Rationale and alternatives

Why this design is the best of the options, which alternatives were rejected, and why.

## Prior art

How other systems (Linux, the BSDs, Fuchsia, seL4, Plan 9, xv6, ...) solve the same problem, and what we take from them.

## Unresolved questions

What must be settled before the RFC is accepted, and what is left for implementation time.
