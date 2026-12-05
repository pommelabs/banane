# 0001. Record architecture decisions

- **Status:** Accepted
- **Date:** 2026-12-05

## Context

banane's design lives in [docs/design.md](../design.md), which says what is
settled but rarely why. Much of the work is done by AI agents in short
sessions that start without the history of earlier discussions, so a reason
that isn't written down is soon lost, and a later change can quietly undo a
decision it never knew about.

## Decision

Record each significant decision about banane's architecture as a short
architecture decision record (ADR) in `docs/adr/`, numbered in order, in the
form Michael Nygard described: context, decision, consequences.

A decision is significant when it shapes more than one tool or crate, when
it chooses a dependency we build on, or when it would be expensive to
reverse.

## Consequences

- Agents and contributors read `docs/adr/` before changing what a record
  covers, and write a new record when they change a decision.
- `docs/design.md` stays the description of the current design and links to
  the records for the reasons.
- The first records (0002 to 0008) write down decisions already made and
  built, dated today.
