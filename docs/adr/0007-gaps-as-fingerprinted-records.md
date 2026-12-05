# 0007. Every failure is a fingerprinted gap

- **Status:** Accepted
- **Date:** 2026-12-05 (built in milestone 1)

## Context

banane will fail on many real projects for a long time. Progress depends on
knowing which failures are common, which are the same failure seen twice,
and whether the fix belongs in banane, in cerise or in the toolchain. App
Centre needs the same information for its users' builds.

## Decision

Next to the normal Xcode-style log, every failure is written as a
`banane.gap/1` JSON line (crate `build-gaps`, set `BANANE_GAPS_FILE`) with a
stable fingerprint, the component it points at and the app and step that
hit it. Unsupported inputs are reported as gaps rather than silently
skipped. pomme uses the same format for launch and render failures.

## Consequences

- Conformance CI and App Centre can count and group failures across apps.
- The schema is shared with pomme and App Centre, so changes to it are
  versioned (`banane.gap/2`), not edited in place.
