# Architecture decision records

Each file here records one decision about how banane is built: what we
decided, why, and what follows from it. [docs/design.md](../design.md)
describes the design as it stands; these records keep the reasons, so a
later change can see what it is undoing.

## Writing one

- Copy [template.md](template.md) to the next free number,
  `NNNN-short-title.md`, and add it to the list below.
- Write it in the pull request that makes the decision, or right after a
  decision is made in discussion.
- Don't rewrite an accepted record. To change a decision, write a new record
  and set the old one's status to "Superseded by [NNNN](NNNN-short-title.md)".

## Records

| # | Decision | Status |
| --- | --- | --- |
| [0001](0001-record-architecture-decisions.md) | Record architecture decisions | Accepted |
| [0002](0002-one-program-many-tool-names.md) | One program, many tool names | Accepted |
| [0003](0003-read-xcode-projects-directly.md) | Read Xcode projects directly | Accepted |
| [0004](0004-swift-build-as-the-build-engine.md) | Swift Build as the build engine | Accepted |
| [0005](0005-llvm-and-open-source-swift-toolchain.md) | LLVM and open-source Swift as the toolchain | Accepted |
| [0006](0006-build-against-cerise.md) | Build against cerise, ABI-compatible from day one | Accepted |
| [0007](0007-gaps-as-fingerprinted-records.md) | Every failure is a fingerprinted gap | Accepted |
| [0008](0008-prefer-apple-open-source.md) | Prefer Apple's open-source implementations to our own | Accepted |
| [0009](0009-xcode-signing-decisions-apple-codesign-signatures.md) | Make Xcode's signing decisions; sign with apple-codesign | Accepted |
