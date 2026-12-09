# banane design

> **Status: agreed design.** Nothing is built yet. Open questions at the end
> are settled as the work reaches them. The reasons behind settled decisions
> are recorded in [docs/adr/](adr/README.md).

## What banane is

banane is an open-source replacement for Xcode's command-line build tools that
runs on Linux and Windows. It builds iOS apps against cerise, Pomme Labs'
clean-room iOS SDK, and produces `.app` bundles and signed `.ipa` files.

It is meant to be easy for anybody to install and use, not only Pomme Labs'
own App Centre.

## Goals

- **Drop-in compatible.** banane ships tools with the same names, flags and
  output shape as Apple's, so existing scripts and tools (Flutter, Expo,
  CocoaPods, fastlane, CI configs) work unchanged.
- **Open source, easy to adopt.** One-command install, no Mac needed, MIT
  licensed.
- **Reproducible.** A banane version pins its toolchain, so the same inputs give
  the same outputs on any machine.
- **Gap-driven.** Every build failure becomes a structured, fingerprinted gap
  that can be fixed in banane or cerise.

## Tools

banane provides drop-in versions of Xcode's command-line tools, starting with
the ones real projects call:

| Tool | Role |
| --- | --- |
| `xcodebuild` | Build, archive and export projects, workspaces and schemes |
| `xcrun` | Find and run tools; `--sdk`, `--show-sdk-path`, `--find` |
| `xcode-select` | Report and switch the active developer directory |
| `actool` | Compile asset catalogs (original work) |
| `ibtool` | Compile storyboards and nibs (original work) |
| `codesign` | Sign bundles (via the apple-codesign crate), with Xcode's identity, profile and entitlement rules |
| `security` | The keychain commands scripts and fastlane run (`find-identity`, `cms -D`, `import`) over banane's file keychain |
| `plutil`, `PlistBuddy` | Read, convert and edit property lists |
| `lipo`, `otool`, `install_name_tool`, `strip`, `nm` | Mach-O tools (cctools-port, LLVM) |
| `clang`, `swiftc`, `ld` | Compilers and linker (LLVM/clang, open-source Swift, ld64.lld) |

`xcrun simctl` is routed to pomme once it exists.

### Packaging: one program, many names

All tools are a single Rust executable that looks at the name it was run under
and behaves as that tool (the same model as BusyBox and uutils coreutils).

- On Linux and macOS each tool name is a symlink to the executable.
- On Windows each tool name is a tiny `.exe` launcher that forwards to it.
- Tools are installed into banane's own folder, which the user puts on `PATH`.
  banane never replaces a system `codesign`, `plutil` and so on.

Why one program: one download, every tool always on the same version, shared
code (project parsing, plists, Mach-O) without duplication, one `cargo build`
for contributors, and one version number in bug reports and App Centre pins.

### The `banane` command

A small front command for things Xcode has no equivalent for, in the spirit of
`xcode-select`:

- `banane install-tools [dir]`: create the tool names in a folder.
- `banane toolchain install|list|use`: manage the pinned compiler toolchain.
- `banane sdk install|list|use`: manage cerise SDK versions.
- `banane doctor`: check the setup.

## Inputs

banane reads `.xcodeproj` (`project.pbxproj`) and `.xcworkspace`
directly, including schemes, build configurations, `.xcconfig` files and build
settings resolution, because Flutter, Expo and CocoaPods all generate them. A
banane-specific manifest format is not planned.

## Toolchain

each banane release pins a toolchain bundle (clang/LLVM,
open-source Swift, ld64.lld, cctools-port) that `banane toolchain install`
downloads, rather than using whatever is on the machine.

The toolchain is a separate download from banane itself. banane stays MIT; the
toolchain components keep their own licences (Apache 2.0 for LLVM and Swift,
APSL for cctools).

## SDK

banane builds against cerise, which ships as a versioned SDK bundle laid out
like Apple's (headers, `.tbd` stubs, `.swiftinterface` files). `xcrun --sdk`
and the `SDKROOT` build setting resolve to an installed cerise version, the way
they resolve to an Xcode SDK on a Mac.

cerise is its own repo and product, versioned to match the iOS release it
targets. During development banane can point at a local cerise checkout, and
the conformance suite tests pinned banane and cerise pairs.

cerise is driven by whatever consumes it. Until pomme starts, that
is banane alone: cerise grows its SDK surface (headers, `.tbd` stubs,
`.swiftinterface` files) as conformance apps hit build gaps. Once pomme starts,
cerise also grows a runtime half driven by pomme's launch and render gaps, and
becomes a workstream of its own fed by both.

From day one the SDK surface matches Apple's binary interface (install names,
symbol names, Objective-C class names, Swift mangling), because apps built by
banane must run on real devices. That is what lets pomme's runtime later slot
in underneath without changing the SDK. Once the runtime exists, CI checks that
it implements every symbol the SDK stubs declare.

## Failures and gaps

Every failure is emitted as machine-readable JSON lines alongside the normal
Xcode-style log, with:

- a stable fingerprint (tool, phase, normalised error, missing symbol/header/
  feature),
- the component it points at (banane tool, cerise framework, toolchain),
- the conformance app and step that hit it.

The exact schema is agreed with App Centre, which pins banane and cerise
releases and consumes this output.

## Conformance

The conformance corpus lives in `pommelabs/conformance`: pinned example apps
(plain Objective-C, SwiftUI, Flutter, Expo), each with expected outputs. CI
builds every app with pinned banane and cerise versions and turns failures into
gaps.

## Milestones

1. **Plain Objective-C app → signed `.ipa`.** One-screen UIKit app: compile,
   link, Info.plist, asset catalog, codesign, package. No Swift.
2. **SwiftUI app.** Swift compiler, `.swiftinterface` SDK, Swift runtime
   linking.
3. **Flutter app.** Driven through `flutter build ios`, exercising the
   `xcodebuild`/`xcrun` compatibility and CocoaPods.
4. **Expo app.** Driven through Expo's build, exercising React Native and
   CocoaPods at scale.

pomme work starts after milestone 1.

### Hardening (after the milestones)

Closer Xcode parity that nothing needs yet, deferred until the milestones are
done. None of it gets harder by waiting:

- An Xcode comparison in conformance: each app is also built with Xcode on a
  Mac, and each difference is sorted into affects runtime, affects App Store
  upload, affects tools, or cosmetic. CI fails on the first three.
- Info.plist `DT*` build keys (`DTSDKBuild`, `DTXcode`, `DTPlatformBuild` and
  so on), needed only if uploading banane builds to App Store Connect becomes
  a goal.
- Real library versions in cerise's `.tbd` stubs, and `LC_SOURCE_VERSION`.

## Shared crates

banane and pomme share Rust crates, started as separate crates in the banane
workspace and moved to their own plainly named repo (published on crates.io)
when pomme work begins:

- compiled asset catalog (`Assets.car`) and storyboard/nib formats: banane
  writes them, pomme's UIKit reads them,
- Mach-O,
- app bundles, `.ipa`, plists, entitlements and provisioning profiles,
- code signatures,
- device profiles,
- the failure and gap format,
- drop-in tool plumbing (multi-call dispatch, `xcrun` lookup).

## Clean-room rules

Apple SDK files, Xcode, Simulator runtimes and other Apple-licensed files are
never given to agents or contributors. Formats such as asset catalogs and
compiled nibs are implemented from public documentation and from observing
inputs and outputs, not from Apple's code.

## Open questions

- Exact failure/gap schema (with App Centre).
- Which `xcodebuild` actions and flags are needed for milestone 1 beyond
  `build`, `archive` and `-exportArchive`.
- Name of the shared-crates repo.
- Distribution channels beyond GitHub releases and crates.io (Scoop, winget,
  Homebrew, apt).
