# 0004. Swift Build as the build engine

- **Status:** Accepted
- **Date:** 2026-12-05 (built in #5 and #6)

## Context

banane first had its own build steps: compile, link, resources, sign. That
covered a plain Objective-C app, but real projects need what Xcode's build
system does: Swift with its module graph, Swift packages, CocoaPods
workspaces, script phases, dependency ordering, build-setting macros,
XCFrameworks. Rewriting all of that would be a large, never-finished copy
of Xcode's behaviour.

Apple published Xcode's build engine as open source, [Swift
Build](https://github.com/swiftlang/swift-build) (Apache 2.0), and it runs on
Linux and Windows.

## Decision

Use Swift Build as banane's build engine. banane converts projects to its
input, runs `swbuild` with cerise as the SDK and banane's own tools
(`actool`, `ibtool`, `codesign` and the rest) in place of Xcode's, and pins a
Swift Build release.

Where Swift Build only works on macOS, banane carries small patches in
`patches/swift-build/`, written to be sent upstream.
`scripts/build-swift-build.sh` checks out the pinned release, applies them
and builds it.

banane's own steps stay as a fallback, `BANANE_ENGINE=native`.

## Consequences

- Builds follow Xcode's own ordering and rules, so behaviour matches a Mac
  by construction rather than by imitation. This is an instance of
  [0008](0008-prefer-apple-open-source.md).
- banane's tools must answer the queries Xcode's tools answer for Swift
  Build (`--version` as an XML plist, `--export-dependency-info` in ld64's
  format and so on).
- Setting up takes a Swift toolchain and a one-time 10 to 15 minute build of
  `swbuild`, until it ships in banane's toolchain bundle.
- Each patch is a cost on every Swift Build upgrade. Keep them few and send
  them upstream.
