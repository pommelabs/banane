# 0005. LLVM and open-source Swift as the toolchain

- **Status:** Accepted
- **Date:** 2026-12-05 (decided with the first design, December 2026)

## Context

Building iOS apps needs a compiler for C, Objective-C and Swift, a Mach-O
linker and Mach-O tools. Xcode's are macOS-only binaries we can't use.
LLVM (clang, lld's `ld64.lld`, `llvm-lipo`, `llvm-libtool-darwin`) and the
open-source Swift compiler target iOS and run on Linux and Windows.

## Decision

banane drives LLVM's clang and `ld64.lld` and the open-source Swift
toolchain. It doesn't ship its own compiler or linker. Each banane release
is meant to pin a toolchain bundle (clang and LLVM, Swift, `ld64.lld`,
cctools-port) as a separate download, so the same inputs give the same
outputs on any machine; until that download exists, `banane toolchain use`
and `use-swift` point at an installed toolchain.

What Xcode's toolchain links implicitly and LLVM and Swift for Linux lack for
iOS (`__isPlatformVersionAtLeast`, the Swift back-deployment force-load
symbols) banane builds into a small runtime on first use, with the
toolchain's own clang.

## Consequences

- banane stays MIT. The toolchain keeps its own licences (Apache 2.0 for
  LLVM and Swift, APSL for cctools).
- Linker and compiler differences from Apple's (lld vs ld64, open-source
  Swift vs Apple's) surface as gaps and are fixed in banane's flags, in
  the small runtime, or upstream.
