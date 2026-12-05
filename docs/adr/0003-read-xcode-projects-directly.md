# 0003. Read Xcode projects directly

- **Status:** Accepted
- **Date:** 2026-12-05 (decided with the first design, December 2026)

## Context

Flutter, Expo, React Native and CocoaPods all generate or edit Xcode
projects and workspaces, and expect `xcodebuild` to build them. A build tool
with its own manifest would need every one of those generators to learn it.

## Decision

banane reads `.xcodeproj` (`project.pbxproj`), `.xcworkspace`, schemes,
`.xcconfig` files and build-setting resolution itself (crates `xcodeproj`
and `openstep-plist`). There is no banane-specific manifest.

## Consequences

- Projects build unchanged on Linux, Windows and a Mac.
- banane must follow Xcode's project format as it changes (synchronized
  folders in Xcode 16, conditional settings such as `KEY[sdk=iphoneos*]`).
- With [0004](0004-swift-build-as-the-build-engine.md), most of the build
  graph comes from Swift Build, but banane still reads projects for its own
  commands (`-list`, `-showBuildSettings`) and for converting to Swift
  Build's input.
