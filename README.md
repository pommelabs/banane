# banane

Xcode-compatible iOS build tools for Linux and Windows. banane provides
drop-in `xcodebuild`, `xcrun`, `xcode-select`, `plutil`, `codesign`,
`actool` and `ibtool` commands that build iOS apps against [cerise](https://github.com/pommelabs/cerise),
Pomme Labs' clean-room iOS SDK, using LLVM's clang and lld.

See [docs/design.md](docs/design.md) for the design, and
[docs/adr/](docs/adr/README.md) for the decisions behind it.

## Status

Milestone 1: a plain Objective-C UIKit app builds, archives and exports to a
signed `.ipa`. Simulator builds (`-sdk iphonesimulator`, arm64 or x86_64)
work. Asset catalogs (images, colours, app icons) compile to `Assets.car`, and
storyboards built from views, image views and labels with Auto Layout compile
to nibs, which covers typical launch screens. Xibs with buttons, text
fields and views, segmented controls, switches, sliders, toolbars, progress
and activity indicators, stack, scroll and blur views, table and collection views and
their cells compile too, for the attributes conformance's corpus covers,
with Swift Build or banane's built-in steps (each `.xib` in a target's
resources becomes `<name>.nib` in the app, as Xcode's CompileXIB step does).

On a Mac, `flutter build ipa` runs unchanged with banane's tools first on
`PATH`, Swift Package Manager plugins included: banane runs the scheme's
pre-actions (Flutter's "Run Prepare Flutter Framework Script", which puts
Flutter.framework where the plugin packages find it), takes the options
Flutter passes on macOS (`-resultBundleVersion`,
`-skipPackageSignatureValidation`), adds `.xcarchive` to `-archivePath` as
Xcode does, and installs `xcrun` as a small bash script, because Flutter runs
it with `arch -arm64e`, which refuses banane's arm64-only executable.

Objective-C apps also build for 32-bit iPhones and iPods (armv7, iOS 10 and
earlier): `-arch armv7`, or `ARCHS = "armv7 arm64"` for a universal binary,
with `IPHONEOS_DEPLOYMENT_TARGET` 10.x. LLVM's ld64.lld cannot link 32-bit
ARM, so banane links armv7 with Apple's open-source ld64, built for Linux
from cctools-port by `scripts/build-ld64.sh`; point banane at it with
`BANANE_LD64`. Swift for armv7 is not supported yet (iOS 10 has no Swift
runtime). With Swift Build installed, armv7 builds from iOS 6 on go through
it like any other build, so CocoaPods workspaces build for armv7 too
(conformance's hello-expo40, React Native 0.63, builds for `armv7 arm64`);
banane turns off Swift Build's "the armv7 architecture is deprecated"
check, since a project that lists armv7 means it. Without Swift Build, or
before iOS 6, they use banane's built-in steps.

The first iPhones and iPods (armv6: the original iPhone, iPhone 3G and the
first two iPod touches) build the same way, with `-arch armv6` or
`ARCHS = "armv6 armv7"` and an `IPHONEOS_DEPLOYMENT_TARGET` from 3.1 to
4.2. Objective-C only. In a universal binary each slice gets at least its
architecture's first deployment target (3.1 for armv6, 7.0 for arm64, as
Xcode raised arm64's). For deployment targets before iOS 6 banane links
its own `start` entry point (executables start through `LC_UNIXTHREAD`,
not `LC_MAIN`; Xcode's SDKs have crt1.o), and for ARC code before iOS 5
its own ARC entry points (`objc_retain` and the rest, which libobjc
gained in iOS 5; Xcode links libarclite). `__weak` needs iOS 5. Set
`CLANG_WARN_UNGUARDED_AVAILABILITY = YES_AGGRESSIVE` to have clang warn
about every API newer than the deployment target (by default it warns only
about those from iOS 11 on).

Metal shaders compile without Apple's tools: `banane metal` and `banane
metallib` take Swift Build's Metal compiler and linker command lines, and
banane's built-in steps compile a target's `.metal` sources into
`default.metallib`. They write AIR 2.3 (Metal 2.3, iOS 14 and later)
through clang and banane's own Metal headers, and libraries tested with
Metal on a Mac render byte-identically to Xcode's. See
[docs/formats/air.md](docs/formats/air.md) for the formats and what isn't
supported yet.

`xcodebuild -create-xcframework` bundles static libraries, dylibs or
frameworks into an XCFramework, reading each one's platform and
architectures from its Mach-O load commands, as Godot iOS plugins and other
binary SDKs are packaged.

Milestone 2 has started: Xcode's SwiftUI app template (conformance's
`hello-swiftui`) builds with either engine against cerise's SwiftUI SDK.
banane reads Xcode 16+ synchronized folders, expands `#Preview` with its own
compiler plugin (`banane-preview-macros`, passed to swiftc as
`-load-plugin-executable`), and writes `GeneratedAssetSymbols.swift` in
Xcode's layout, including the UIKit, AppKit and SwiftUI extensions. The same
plugin expands SwiftUI's `@Entry` and App Intents' schema macros
(`@AppEntity(schema:)`, `@AppIntent(schema:)`, `@AppEnum(schema:)`) and
`@UnionValue`, which VLC for iOS's iOS 27 intents use.

Milestone 3 has started: Flutter's app template without plugins (conformance's
`hello-flutter`) builds on Linux, as a release `.ipa` and for the simulator.
See [Flutter](#flutter).

With [Swift Build](https://github.com/swiftlang/swift-build) set up (below),
banane builds the way Xcode does: Swift apps, CocoaPods workspaces and Swift
package dependencies work, for devices and the simulator.

Not yet supported (reported as gaps): other xib and storyboard elements
(buttons, stack views, navigation controllers, segues and so on), dark-mode
and other appearance variants in asset catalogs, vector (PDF/SVG) images,
string catalogs (`.xcstrings`; `.strings` and `.stringsdict` files work), and
XCFrameworks that hold frameworks rather than static libraries. Without Swift
Build, banane's built-in steps also lack Swift packages and multi-project
workspaces.

## Install

```sh
cargo install --path crates/banane
banane install-tools            # creates xcodebuild, xcrun, ... in ~/.banane/bin
export PATH="$HOME/.banane/bin:$PATH"
banane sdk add /path/to/cerise/sdk/iPhoneOS.sdk
banane sdk add /path/to/cerise/sdk/iPhoneSimulator.sdk   # for simulator builds
banane doctor
```

banane needs `clang` and `ld64.lld` (from LLVM's lld) on `PATH`, or a
toolchain directory set with `banane toolchain use DIR`. Use LLVM 19 or
later: LLVM 18's lld gives Objective-C stubs (`objc_msgSend$sel`) from
prebuilt libraries such as Google Maps' SDK the wrong selectors, which
`banane doctor` warns about. A pinned toolchain
download is planned.

Apps also link a small runtime banane builds on first use (into
`~/.banane/rt`, with the toolchain's clang and `llvm-ar`): the helpers that
Xcode's toolchain links implicitly and LLVM and Swift for Linux don't have
for iOS, namely clang's `__isPlatformVersionAtLeast` for `@available` checks
and the force-load symbols of Swift's back-deployment libraries
(`libswiftCompatibility56.a` and so on), which prebuilt Swift code such as
Godot's engine references.

### Swift Build

Xcode's build engine is open source. banane converts projects to its input
and runs it, with cerise as the SDK and banane's tools in place of Xcode's:

```sh
banane toolchain use-swift /path/to/swift-6.4.3-RELEASE-ubuntu24.04   # swiftc, swift-build
scripts/build-swift-build.sh                                           # builds swbuild, then uses it
```

`scripts/build-swift-build.sh` checks out Swift Build's pinned release into
`~/.banane/swift-build`, applies banane's patches from
`patches/swift-build`, builds `swbuild` with the toolchain's `swift` (10 to
15 minutes the first time) and runs `banane toolchain use-swift-build` on
the result. The patches make parts of Swift Build that only work on macOS
work on Linux and Windows too, such as reading the Mach-O files in binary
XCFrameworks. They are meant for upstream; a `swbuild` built some other way
works with `banane toolchain use-swift-build <dir>` as before, without
what the patches add.

`BANANE_ENGINE=native` switches back to banane's built-in build steps.
Swift packages are resolved with the toolchain's `swift build` into
`<build dir>/SwiftBuild/SourcePackages`, as Xcode resolves them into
DerivedData. CocoaPods works as on a Mac: run `pod install`, then build the
workspace. banane also needs `llvm-libtool-darwin` and `llvm-lipo` (both in
LLVM) for static libraries and simulator builds.

### Flutter

Flutter apps build with `xcodebuild` as on a Mac, after `flutter pub get`
(which writes `ios/Flutter/Generated.xcconfig`). Debug builds need nothing
else. Release builds compile Dart ahead of time with Flutter's
`gen_snapshot`, which Flutter ships for macOS only;
`scripts/flutter-gen-snapshot.sh` builds one for Linux from the Dart revision
your Flutter SDK pins, and installs it into Flutter's artifact cache (it takes
10 to 20 minutes and about 8 GB of disk, once per Flutter version):

```sh
scripts/flutter-gen-snapshot.sh            # uses the flutter on PATH
cd my_app && flutter pub get
xcodebuild -project ios/Runner.xcodeproj -scheme Runner -configuration Release \
  -archivePath build/Runner.xcarchive archive
```

Flutter's scripts need `rsync`. Apps with plugins build with Swift Build
(above) after `pod install` in `ios/`, as conformance's `tdesign-flutter`
does: CocoaPods builds the plugins (Objective-C and Swift) as frameworks,
and Flutter's native-asset build hooks (such as Dart's `objective_c`
package, which `shared_preferences` uses) compile and link their C and
Objective-C with the `clang` that `xcrun --find clang` reports, a banane
shim that adds the iOS linker. CocoaPods' script phases run their scripts
by path, so where `/bin/sh` isn't bash (`banane doctor` warns), point it at
bash. Flutter's Swift Package Manager integration and Windows hosts aren't
covered yet.

React Native's bundle phase runs the Hermes compiler from the macOS folder
by default. Point it at the Linux build that `hermes-compiler` also ships,
by exporting `HERMES_CLI_PATH` before building (CocoaPods projects can put
the line in `ios/.xcode.env.local` instead):

```sh
export HERMES_CLI_PATH="$PWD/node_modules/hermes-compiler/hermesc/linux64-bin/hermesc"
```

React Native's Swift Package Manager setup (`npx react-native spm`) runs
`plutil` and `otool`; `banane install-tools` provides both, along with `nm`,
`strip`, `size`, `install_name_tool` and `lipo`, which run LLVM's tools.
`install-tools` also provides `command`, which macOS has as a program and
React Native's CocoaPods scripts run without a shell (`command -v ccache`),
and `ditto`, which the pods of Expo's Swift modules run to copy their
generated `-Swift.h` header and module map. To carry a built app to a Mac
or another machine, `banane ditto -c -k --keepParent App.app App.zip` zips
it the way macOS's `ditto` does, keeping the execute bit on the app's
binaries even on Windows, whose file systems have none. It also provides
`genstrings`, which apps' script phases run to update their base
`Localizable.strings` from `NSLocalizedString` calls (VLC's does).

### CocoaPods, React Native and Expo on Linux

Scripts that come with CocoaPods, React Native and Expo expect a Mac's
`/bin/sh`, which is bash: CocoaPods' generated scripts use `set -o pipefail`,
React Native's use `source`. On Debian and Ubuntu, where `/bin/sh` is dash,
make it bash (`sudo ln -sf bash /bin/sh`); `banane doctor` warns when it
isn't. They also need `rsync`.

Expo's `pod install` checks its prebuilt modules with bsdtar's member
globs. With GNU tar, export `TAR_OPTIONS=--wildcards` first, or every Expo
module is built from source.

Expo apps build, as a release `.ipa` and for the simulator, including
the phase that builds ExpoModulesJSI's xcframework with `xcodebuild -scheme
ExpoModulesJSI` in its Swift package: banane builds a package's product the
way Xcode does when there's no project in the directory. conformance's
`hello-expo` (Expo Router) is the check. Two things need setting up off a
Mac:

- The Pods xcconfig points `HERMES_CLI_PATH` at the macOS hermesc, and a
  build setting wins over the environment, so put the export above in
  `ios/.xcode.env.local`, which the bundle phase sources last.
- expo-modules-autolinking only scans for `@ExpoModule` classes on macOS,
  though the scanner it uses also ships for Linux and Windows, and the
  "[Expo] Configure project" phase then fails for expo-modules-core. Make
  that one command see macOS with a Node preload, as conformance's
  `scripts/expo-scan-modules-off-macos.cjs` does (`NODE_OPTIONS="--require
  .../expo-scan-modules-off-macos.cjs"`).

## Use

The same commands you would use on a Mac:

```sh
xcodebuild -list
xcodebuild -scheme MyApp -configuration Release -archivePath build/MyApp.xcarchive archive
xcodebuild -exportArchive -archivePath build/MyApp.xcarchive -exportPath build/export -exportOptionsPlist ExportOptions.plist
xcodebuild -scheme MyApp -destination 'generic/platform=iOS Simulator' build   # for Apple's Simulator
xcrun --sdk iphoneos --show-sdk-path
plutil -p build/export/Payload/MyApp.app/Info.plist
```

### Signing

banane signs the way Xcode does, from the same build settings:
`CODE_SIGN_IDENTITY` ("Apple Development", "iPhone Distribution", a full
certificate name or its SHA-1), `CODE_SIGN_STYLE`, `DEVELOPMENT_TEAM`,
`PROVISIONING_PROFILE_SPECIFIER` and `PROVISIONING_PROFILE`, and
`CODE_SIGN_ENTITLEMENTS`. For each app and app extension it picks the
profile as Xcode does (the named one, or the newest whose App ID covers the
bundle identifier for the team and holds the certificate), embeds it as
`embedded.mobileprovision`, merges the project's entitlements with the
profile's (`application-identifier`, the team and `get-task-allow`;
anything the profile doesn't grant is an error, as in Xcode), writes them to `<product>.xcent`, and signs nested frameworks and
extensions before the app. `-exportArchive` re-signs for the export
options' `method` (`app-store-connect`, `release-testing`, `debugging`,
`enterprise`, or their old names), `provisioningProfiles`,
`signingCertificate` and `teamID`, switching to the distribution profile's
entitlements (no `get-task-allow`, production push, `beta-reports-active`
for TestFlight), and writes `DistributionSummary.plist`. Signatures are
made by [apple-codesign](https://github.com/indygreg/apple-platform-rs)
(rcodesign's library). With Swift Build, device builds sign through Swift
Build's own steps, as in Xcode: Swift Build asks banane for the identity,
profile and entitlements (patches/swift-build/0003; rebuild swbuild with
`scripts/build-swift-build.sh` after upgrading banane) and runs banane's
`codesign` and `derq` for each product.

Linux and Windows have no keychain, so identities live in a folder,
`BANANE_HOME/keychain` (or `BANANE_KEYCHAIN`), and profiles in Xcode's
`~/Library/Developer/Xcode/UserData/Provisioning Profiles`:

```sh
banane signing import Certificates.p12 --password '...'   # or: security import Certificates.p12 -P '...'
banane signing import MyApp_Development.mobileprovision
banane signing import certs/development/ABC123.cer        # fastlane match: the .cer with its key (ABC123.p12) beside it
banane signing list                                       # or: security find-identity -v -p codesigning
```

`security` covers what scripts and fastlane run: `find-identity`, `cms -D`
(decode a profile), `import`, and keychain housekeeping, which does nothing.
`codesign -dvv` and `codesign -d --entitlements :-` show a signature.
`BANANE_SIGNING_P12` (with `BANANE_SIGNING_P12_PASSWORD`) and
`BANANE_PROVISIONING_PROFILE` still name one identity and one profile to use
whatever the project says. Simulator builds are signed ad hoc, with their
entitlements in the executable, as Xcode's are. With no identities
installed at all, device builds are signed ad hoc too, with a warning. Build phases that sign with
`/usr/bin/codesign` themselves, such as React Native's, need banane's
`codesign` linked there once an identity is installed; `banane
install-tools` prints the command.

### Failures

Set `BANANE_GAPS_FILE` to collect structured, fingerprinted failure records.
See [docs/gaps.md](docs/gaps.md).

## Layout

| Crate | What it does |
| --- | --- |
| `crates/banane` | The `banane` executable: one program, many tool names |
| `crates/xcodeproj` | Reads `.xcodeproj`, schemes and `.xcconfig`, resolves build settings |
| `crates/openstep-plist` | Parser for the ASCII plist format of `project.pbxproj` |
| `crates/build-gaps` | The gap record format and fingerprinting |
| `crates/assets-car` | Reads and writes compiled asset catalogs (`Assets.car`) |
| `crates/nib-archive` | Reads and writes compiled nibs (the `NIBArchive` format) |

`xcodeproj`, `openstep-plist`, `build-gaps`, `assets-car` and `nib-archive`
are meant to be shared with
pomme and will move to their own repo when pomme work starts.

## Testing

`cargo test` runs the unit tests. CI also builds every app in
[pommelabs/conformance](https://github.com/pommelabs/conformance) with banane
against cerise.
