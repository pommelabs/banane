# 0002. One program, many tool names

- **Status:** Accepted
- **Date:** 2026-12-05 (decided with the first design, December 2026)

## Context

banane replaces about a dozen of Xcode's command-line tools (`xcodebuild`,
`xcrun`, `xcode-select`, `actool`, `ibtool`, `codesign`, `plutil`, `lipo`,
`otool` and more). Existing scripts in Flutter, Expo, CocoaPods, React
Native and CI configs call them by name, and often call one through
another (`xcrun simctl`, `xcrun --find`). The tools share a lot of code:
project parsing, plists, Mach-O and signing.

## Decision

Ship every tool as one Rust executable that looks at the name it was run
under and behaves as that tool, as BusyBox and uutils coreutils do.
`banane install-tools` creates the names in banane's own folder (symlinks on
Linux and macOS, small forwarding `.exe` launchers on Windows), which the
user puts on `PATH`. banane never replaces a system tool of the same name.

## Consequences

- One download, one version across every tool, one number in bug reports
  and in App Centre's pins.
- Shared code needs no duplication or internal versioning.
- Adding a tool means adding a name to the dispatch table and to
  `install-tools`.
- Tools that just forward to LLVM (`nm`, `strip`, `lipo`, `install_name_tool`)
  are names too, so scripts find them where they expect.
