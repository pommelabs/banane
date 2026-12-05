# 0008. Prefer Apple's open-source implementations to our own

- **Status:** Accepted
- **Date:** 2026-12-05

## Context

Apple publishes much of its toolchain and many of its libraries as open
source, mostly under Apache 2.0: Swift Build, the Swift compiler and
standard library, swift-driver, swift-foundation, swift-corelibs-foundation
and libdispatch, swift-crypto, swift-collections, swift-syntax and others.

Code we write that reimplements one of these is ours to maintain forever,
and it only approximates what Apple ships. Apple's own code is maintained by
Apple and the Swift community, and is the code (or close to the code) that
Xcode and iOS run, so it behaves the way apps and build scripts expect.

## Decision

When an Apple open-source project does what banane needs, use it, and
don't write our own. Prefer, in order:

1. Use it as published, pinned to a release.
2. Use it with small patches kept in `patches/<project>/`, written to be
   sent upstream, as with Swift Build.
3. Only then write our own, and say in the pull request which project was
   considered and why it didn't fit (a platform it can't run on, a licence,
   a size that matters).

This applies to cerise and pomme too, which record it in their own repos.

## Consequences

- Less code of our own, and behaviour that matches Xcode and iOS more
  closely.
- We depend on upstream release schedules and carry patches across
  upgrades. Upstreaming patches is part of the work, not optional.
- The licences must allow it: Apache 2.0 code is credited and keeps its
  notices.
- This does not loosen the clean-room rules. Apple's open-source releases
  are public, licensed source code and have always been an allowed source.
  Apple's SDKs, Xcode, Simulator runtimes and firmware remain off-limits,
  and cerise's SDK interfaces stay clean-room.
- Existing code of ours that duplicates an Apple project is replaced when
  it is next worked on.
