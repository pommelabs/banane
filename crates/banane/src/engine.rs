//! Building with Swift Build (github.com/swiftlang/swift-build), the build
//! engine inside Xcode, which Apple publishes as open source.
//!
//! banane converts the project to Swift Build's input (the PIF), lays out a
//! developer directory the way Xcode's looks (cerise's platforms and SDKs,
//! banane's tools, the linker), and runs Swift Build's `swbuild` tool. Swift
//! Build then plans and runs the same steps Xcode does, calling clang, swiftc,
//! ld64.lld, and banane's actool and ibtool.
//!
//! - `BANANE_SWIFT_BUILD` or the `swift_build` config key
//!   (`banane toolchain use-swift-build DIR`) names the directory with
//!   `swbuild`. Without it, banane uses its own build steps.
//! - `BANANE_ENGINE=native` uses banane's own build steps even when Swift
//!   Build is set up.

use crate::env::{self, Sdk, Toolchain};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The directory holding `swbuild`, when Swift Build is set up and wanted.
pub fn swift_build_dir() -> Option<PathBuf> {
    if std::env::var("BANANE_ENGINE").is_ok_and(|e| e == "native") {
        return None;
    }
    std::env::var_os("BANANE_SWIFT_BUILD")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::load_config()
                .get("swift_build")
                .and_then(Value::as_str)
                .map(PathBuf::from)
        })
        .filter(|d| d.join(exe("swbuild")).is_file())
}

/// A program's file name on this OS: `name.exe` on Windows, where a file
/// without the extension can't be run, else `name`.
pub fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Fixed overrides that would break a build for the host platform.
const APPLE_ONLY: &[&str] = &[
    "ALTERNATE_LINKER",
    "ALTERNATE_LINKER_PATH",
    "LIPO",
    "LIBTOOL",
    "CODESIGN",
    "SWIFT_RESOURCE_DIR",
    "OTHER_SWIFT_FLAGS",
];

/// Build settings banane always passes to Swift Build.
///
/// Each answers a difference between a Mac with Xcode and banane's setup:
/// - The linker is LLVM's ld64.lld, by path. (The lld in Swift toolchains
///   for Linux is built without support for Apple platforms.)
/// - Swift uses banane's resource directory: the Linux toolchain's own has
///   Linux modules that would shadow the SDK's.
/// - No back-deployment libraries until cerise has them, so Swift apps need
///   iOS 15.4 or later at run time.
/// - Steps that run Apple-only tools are skipped: App Intents metadata
///   extraction, and copying Swift libraries into the app (apps for iOS
///   12.2 and later use the OS's).
/// - Device builds are signed by Swift Build, with the identity, profile
///   and entitlements banane-provisioning-inputs chooses; simulator builds
///   are signed by banane afterwards.
/// - Swift code that uses C++ types in a library-evolution module's public
///   API builds, as with Xcode's Swift 6.3: Swift 6.4 rejects it unless
///   AssumeResilientCxxTypes is on (expo-modules-jsi extends a C++ error
///   type with public members).
/// - Bridging headers are not precompiled. When the Swift 6.4 frontend
///   reads a bridging PCH it doesn't load the module maps named with
///   `-fmodule-map-file`, so a bridging header that imports such a module
///   (a Swift package's C target, a CocoaPods framework) fails with
///   "module … is not defined in any loaded module map file" (VLC).
fn fixed_overrides(dev: &Path, tc: &Toolchain) -> Result<Vec<(String, String)>> {
    let mut o = vec![
        ("ALTERNATE_LINKER".into(), "lld".into()),
        (
            "ALTERNATE_LINKER_PATH".into(),
            dev.join("usr/bin")
                .join(exe("ld64.lld"))
                .display()
                .to_string(),
        ),
        // Device builds sign as Xcode's do when a signing identity is
        // installed: Swift Build plans the steps and asks
        // banane-provisioning-inputs for the identity, profile and
        // entitlements (patches/swift-build/0003), and runs banane's
        // codesign. With none installed they stay unsigned, as before, so
        // build phases that sign with /usr/bin/codesign themselves (React
        // Native's embed-flavored-frameworks.sh) don't need it. Simulator
        // builds are signed by banane afterwards, and host tools (Swift
        // macros) aren't signed.
        (
            "CODE_SIGNING_ALLOWED[sdk=iphonesimulator*]".into(),
            "NO".into(),
        ),
        ("CODE_SIGNING_ALLOWED[sdk=linux*]".into(), "NO".into()),
        ("CODE_SIGNING_ALLOWED[sdk=windows*]".into(), "NO".into()),
        (
            "CODESIGN".into(),
            dev.join("usr/bin")
                .join(exe("codesign"))
                .display()
                .to_string(),
        ),
        (
            "LIPO".into(),
            dev.join("usr/bin").join(exe("lipo")).display().to_string(),
        ),
        // Static libraries: banane's libtool, which runs llvm-libtool-darwin.
        (
            "LIBTOOL".into(),
            dev.join("usr/bin")
                .join(exe("libtool"))
                .display()
                .to_string(),
        ),
        // banane's Metal compiler and linker (tools/metal.rs), which Swift
        // Build would otherwise find in Xcode's toolchain on a Mac
        // (patches/swift-build/0005).
        (
            "METAL_EXEC".into(),
            dev.join("usr/bin").join(exe("metal")).display().to_string(),
        ),
        // By path: Swift Build looks bare names up without `.exe` on Windows.
        (
            "ASSETCATALOG_EXEC".into(),
            dev.join("usr/bin")
                .join(exe("actool"))
                .display()
                .to_string(),
        ),
        (
            "IBC_EXEC".into(),
            dev.join("usr/bin")
                .join(exe("ibtool"))
                .display()
                .to_string(),
        ),
        // Shared across builds (see env::module_cache_dir); Swift Build
        // would otherwise keep one per derived data folder.
        (
            "MODULE_CACHE_DIR".into(),
            crate::env::module_cache_dir().display().to_string(),
        ),
        // Swift Build passes -fmodules-cache-path to every clang compile
        // when modules are on, also for C++ files, which don't use modules
        // (-fno-cxx-modules). Xcode's clang takes the flag there silently;
        // LLVM's warns that it is unused, an error in pods that build with
        // -Werror (React Native 0.63's Yoga).
        (
            "OTHER_CFLAGS".into(),
            "$(inherited) -Wno-unused-command-line-argument".into(),
        ),
        // Swift Build drops armv7 and armv7s from ARCHS with "the armv7
        // architecture is deprecated", as Xcode does since iOS 11's SDK.
        // banane links them with Apple's ld64 (see tools/ld.rs), so a
        // project that asks for them gets them.
        ("__DIAGNOSE_DEPRECATED_ARCHS".into(), "NO".into()),
        ("LM_SKIP_METADATA_EXTRACTION".into(), "YES".into()),
        ("DONT_RUN_SWIFT_STDLIB_TOOL".into(), "YES".into()),
        ("SWIFT_PRECOMPILE_BRIDGING_HEADER".into(), "NO".into()),
        (
            "OTHER_SWIFT_FLAGS".into(),
            format!(
                "$(inherited) -runtime-compatibility-version none \
                 -enable-experimental-feature AssumeResilientCxxTypes \
                 -load-plugin-executable {}",
                quote_setting(&format!(
                    "{}#{PREVIEW_MODULE}",
                    dev.join("usr/bin")
                        .join(format!("{PREVIEW_PLUGIN}{}", std::env::consts::EXE_SUFFIX))
                        .display()
                ))
            ),
        ),
    ];
    if cfg!(windows) {
        // The Swift toolchain for Windows ships an assertions build of
        // clang, which asserts on module debug info (-gmodules) for the
        // modules a scan builds. Plain debug info is unaffected.
        o.push(("CLANG_ENABLE_MODULE_DEBUGGING".into(), "NO".into()));
        // Its swift-frontend is an assertions build too, which checks that
        // every type in debug info can be rebuilt from its mangled name and
        // aborts when one can't (MarqueeLabel's
        // `Optional<(anim: CAKeyframeAnimation, duration: CGFloat)>` boxes).
        // Release toolchains skip that check.
        if let Some((_, flags)) = o.iter_mut().find(|(k, _)| k == "OTHER_SWIFT_FLAGS") {
            flags.push_str(" -Xfrontend -disable-round-trip-debug-types");
        }
    }
    if let Some(swiftc) = &tc.swiftc {
        let rdir = env::swift_resource_dir(swiftc)?;
        o.push(("SWIFT_RESOURCE_DIR".into(), rdir.display().to_string()));
        // Xcode's clang searches its toolchain's usr/include after the
        // SDK's, which is where `#include <swift/bridging>` (Swift and C++
        // interop annotations) comes from. The Swift toolchain has the same
        // directory.
        if let Some(inc) = swiftc
            .parent()
            .and_then(Path::parent)
            .map(|usr| usr.join("include"))
            .filter(|d| d.join("swift").join("bridging").is_file())
        {
            let inc = quote_setting(&inc.display().to_string());
            if let Some((_, flags)) = o.iter_mut().find(|(k, _)| k == "OTHER_CFLAGS") {
                flags.push_str(&format!(" -idirafter {inc}"));
            }
            // And for Swift's Clang importer, for C++ interop.
            if let Some((_, flags)) = o.iter_mut().find(|(k, _)| k == "OTHER_SWIFT_FLAGS") {
                flags.push_str(&format!(" -Xcc -idirafter -Xcc {inc}"));
            }
        }
    }
    // On a Mac, Swift Build runs the compilers of the toolchain TOOLCHAINS
    // names, Xcode's by default, not those on PATH. Name the one banane
    // uses when it is an installed `.xctoolchain` (Xcode's clang with the
    // Swift toolchain's include directory redefines module SwiftBridging).
    if cfg!(target_os = "macos") {
        if let Some(id) = tc.swiftc.as_deref().and_then(xctoolchain_id) {
            o.push(("TOOLCHAINS".into(), id));
        }
    }
    // No signing identity installed: device builds stay unsigned.
    if crate::provisioning::identities().is_empty() {
        o.push(("CODE_SIGNING_ALLOWED[sdk=iphoneos*]".into(), "NO".into()));
    }
    // dSYMs need dsymutil; use it when the toolchain has one.
    if which_in(&tool_path(tc), &exe("dsymutil")).is_none() {
        o.push(("DEBUG_INFORMATION_FORMAT".into(), "dwarf".into()));
    }
    Ok(o)
}

/// The identifier of the `.xctoolchain` bundle `swiftc` is in
/// (`<X>.xctoolchain/usr/bin/swiftc`), from its Info.plist.
fn xctoolchain_id(swiftc: &Path) -> Option<String> {
    let swiftc = crate::env::canonicalize(swiftc).unwrap_or_else(|_| swiftc.to_path_buf());
    let bundle = swiftc.ancestors().nth(3)?;
    if bundle.extension()? != "xctoolchain" {
        return None;
    }
    plist::Value::from_file(bundle.join("Info.plist"))
        .ok()?
        .into_dictionary()?
        .get("CFBundleIdentifier")?
        .as_string()
        .map(str::to_owned)
}

/// Quotes a value for a list-valued build setting, which Swift Build splits
/// at whitespace.
fn quote_setting(v: &str) -> String {
    if v.contains(char::is_whitespace) || v.contains('"') {
        format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        v.to_string()
    }
}

fn which_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// The `PATH` that scripts run outside Swift Build (scheme pre-actions)
/// need to find banane's tools as build phases do: the developer
/// directory's `usr/bin`, with its `xcrun`, first.
pub fn script_path(tc: &Toolchain) -> Result<std::ffi::OsString> {
    prepare_developer_dir()?;
    Ok(std::env::join_paths(tool_path(tc))?)
}

/// Directories Swift Build finds tools in, first to last.
fn tool_path(tc: &Toolchain) -> Vec<PathBuf> {
    let mut dirs = vec![developer_dir().join("usr/bin")];
    if let Some(d) = tc.swiftc.as_ref().and_then(|s| s.parent()) {
        dirs.push(d.to_path_buf());
    }
    if let Some(d) = tc.clang.parent() {
        dirs.push(d.to_path_buf());
    }
    dirs.extend(
        std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .unwrap_or_default(),
    );
    dirs
}

/// The name swiftc runs banane's `#Preview` plugin as, and the modules it
/// serves: the one cerise's SwiftUI names in its `#externalMacro`, and
/// Foundation's own (`#Predicate`, `#Expression`; see
/// tools/predicate_macros.rs), which takes the place of the toolchain's,
/// and TipKitMacros for cerise TipKit's `#Rule`.
const PREVIEW_PLUGIN: &str = "banane-preview-macros";
const PREVIEW_MODULE: &str = "BananePreviewMacros,FoundationMacros,TipKitMacros";

fn preview_plugin_at(exe: &Path, bin: &Path) -> Result<PathBuf> {
    let p = bin.join(format!("{PREVIEW_PLUGIN}{}", std::env::consts::EXE_SUFFIX));
    // swiftc resolves symbolic links and runs the plugin by its real path,
    // which would make it plain `banane`; a hard link (or a copy) keeps the
    // name banane picks the tool by.
    if std::fs::remove_file(&p).is_err() && p.exists() {
        // Windows won't delete a link to a running executable (banane
        // itself, through this hard link), but it will rename one.
        let old = p.with_extension(format!("old-{}", std::process::id()));
        let _ = std::fs::rename(&p, &old);
        let _ = std::fs::remove_file(&old);
    }
    // On macOS current_exe() can be the symbolic link banane was run by
    // (xcodebuild), and link(2) links the symbolic link itself.
    let exe = &crate::env::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    if std::fs::hard_link(exe, &p).is_err() {
        std::fs::copy(exe, &p)
            .with_context(|| format!("copying {} to {}", exe.display(), p.display()))?;
    }
    Ok(p)
}

/// The `-load-plugin-executable` flag that gives swiftc banane's macro
/// plugin, for `#Preview` in SwiftUI code.
pub fn preview_plugin_flag() -> Result<String> {
    let bin = developer_dir().join("usr/bin");
    std::fs::create_dir_all(&bin)?;
    let exe = std::env::current_exe().context("finding the banane executable")?;
    let p = preview_plugin_at(&exe, &bin)?;
    Ok(format!("{}#{PREVIEW_MODULE}", p.display()))
}

fn developer_dir() -> PathBuf {
    env::home().join("developer")
}

/// Points `dest` at `src`. Builds run banane again inside their own steps
/// (a nested `xcodebuild`, the linker, `xcrun`), and those steps lay out the
/// developer directory again while the outer build's compiles read through
/// it. So a link that is already right is left alone, and a changed one is
/// replaced with a rename, which never leaves `dest` missing.
#[cfg(unix)]
fn symlink(src: &Path, dest: &Path) -> Result<()> {
    if std::fs::read_link(dest).is_ok_and(|target| target == src) {
        return Ok(());
    }
    let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("link");
    let tmp = dest.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(src, &tmp)
        .and_then(|()| std::fs::rename(&tmp, dest))
        .with_context(|| format!("linking {} to {}", dest.display(), src.display()))
}

#[cfg(not(unix))]
fn symlink(src: &Path, dest: &Path) -> Result<()> {
    let _ = std::fs::remove_file(dest);
    if src.is_dir() {
        crate::tools::xcodebuild::copy_tree(src, dest)
    } else {
        std::fs::copy(src, dest).map(|_| ()).map_err(Into::into)
    }
}

/// Lays out `BANANE_HOME/developer` like Xcode's developer directory:
/// `Platforms/<Platform>.platform/{Info.plist, Developer/SDKs/<SDK>.sdk}` for
/// each registered cerise SDK, and `usr/bin` with banane's tools and the
/// linker. Returns the developer directory.
fn prepare_developer_dir() -> Result<PathBuf> {
    let dev = developer_dir();
    let bin = dev.join("usr/bin");
    std::fs::create_dir_all(&bin)?;
    let exe = std::env::current_exe().context("finding the banane executable")?;
    for name in [
        "actool",
        "ibtool",
        "plutil",
        "xcrun",
        "codesign",
        "xcode-select",
        "tapi",
        "intentbuilderc",
        "metal",
        "metallib",
    ] {
        let dest = bin.join(self::exe(name));
        #[cfg(unix)]
        if name == "xcrun" {
            if let Some(script) = crate::tools::xcrun::macos_launcher(&exe) {
                crate::tools::xcrun::write_launcher(&script, &dest)?;
                continue;
            }
        }
        symlink(&exe, &dest)?;
    }
    // banane's linker step, which runs the real ld64.lld (BANANE_REAL_LD)
    // and stands in for `ld -r`.
    symlink(&exe, &bin.join(self::exe("ld64.lld")))?;
    symlink(&exe, &bin.join(self::exe("libtool")))?;
    symlink(&exe, &bin.join(self::exe("banane-provisioning-inputs")))?;
    symlink(&exe, &bin.join(self::exe("derq")))?;
    if cfg!(windows) {
        // Swift Build's touch step, through ComSpec (see tools/cmd.rs).
        symlink(&exe, &bin.join(self::exe("cmd")))?;
    }
    preview_plugin_at(&exe, &bin)?;
    // otool, nm, lipo and the other cctools, which banane runs as LLVM's.
    for (name, _) in crate::tools::cctools::NAMES {
        symlink(&exe, &bin.join(self::exe(name)))?;
    }

    // Updated in place rather than rebuilt (see `symlink`): only entries for
    // SDKs that are no longer registered are removed.
    let platforms = dev.join("Platforms");
    let mut keep: HashSet<PathBuf> = HashSet::new();
    for sdk in env::installed_sdks() {
        keep.extend(add_platform(&platforms, &sdk)?);
    }
    remove_unkept(&platforms, &keep, 0);
    Ok(dev)
}

/// Removes what's under `dir`, down to `Platforms/<P>.platform/Developer/SDKs/*`,
/// that isn't in `keep` or on the way to something in it.
fn remove_unkept(dir: &Path, keep: &HashSet<PathBuf>, depth: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if keep.contains(&path) {
            continue;
        }
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if is_dir && keep.iter().any(|k| k.starts_with(&path)) {
            if depth < 3 {
                remove_unkept(&path, keep, depth + 1);
            }
        } else if is_dir {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Lays out one SDK's platform and returns the paths it uses.
fn add_platform(platforms: &Path, sdk: &Sdk) -> Result<Vec<PathBuf>> {
    let sdk_dir = crate::env::canonicalize(&sdk.path).unwrap_or_else(|_| sdk.path.clone());
    let stem = sdk_dir
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow!("{} has no name", sdk_dir.display()))?
        .to_string();
    // cerise keeps platforms/ next to sdk/.
    let info = sdk_dir
        .parent()
        .and_then(Path::parent)
        .map(|root| {
            root.join("platforms")
                .join(format!("{stem}.platform/Info.plist"))
        })
        .filter(|p| p.is_file())
        .ok_or_else(|| {
            anyhow!(
                "{} has no platforms/{stem}.platform/Info.plist next to it; update cerise",
                sdk_dir.display()
            )
        })?;
    if !sdk_dir.join("SDKSettings.plist").is_file() {
        bail!(
            "{} has no SDKSettings.plist; update cerise",
            sdk_dir.display()
        );
    }
    let p = platforms.join(format!("{stem}.platform"));
    let sdks = p.join("Developer/SDKs");
    std::fs::create_dir_all(&sdks)?;
    let mut links = vec![(info, p.join("Info.plist"))];
    // Xcode also has a versioned name for each SDK. Where symlinks become
    // copies (Windows), Swift Build would see the copy as a second SDK with
    // the same name and refuse both, so it gets only the plain one there.
    if cfg!(unix) {
        links.push((
            sdk_dir.clone(),
            sdks.join(format!("{stem}{}.sdk", sdk.version)),
        ));
    }
    links.push((sdk_dir.clone(), sdks.join(format!("{stem}.sdk"))));
    for (src, dest) in &links {
        symlink(src, dest)?;
    }
    let mut keep: Vec<PathBuf> = links.into_iter().map(|(_, dest)| dest).collect();
    // Built here once; a build that needs none goes on without it.
    match env::toolchain().and_then(|tc| crate::stubs::messages_extension_stub(&p, sdk, &tc)) {
        Ok(stub) => keep.push(stub),
        Err(e) => {
            if !p.join("Library").exists() {
                eprintln!("warning: no iMessage extension stub for {stem}: {e:#}");
            }
        }
    }
    Ok(keep)
}

/// What to build.
pub struct Request<'a> {
    pub pif: &'a Value,
    /// GUIDs of the targets to build (their dependencies come along).
    pub targets: &'a [String],
    pub configuration: &'a str,
    /// Becomes `SDKROOT` when the command line chose an SDK.
    pub sdk: Option<&'a Sdk>,
    pub action: &'a str,
    /// `SYMROOT` and `OBJROOT`, so products land where banane's own steps
    /// would put them.
    pub symroot: &'a str,
    pub objroot: &'a str,
    pub derived_data: &'a Path,
    /// Settings from the command line.
    pub overrides: &'a [(String, String)],
    pub quiet: bool,
    /// Keep building steps that don't depend on a failed one.
    pub continue_after_errors: bool,
    /// A directory of `<executable>.xcent` files: simulator executables
    /// whose entitlements banane's linker step puts in
    /// `__TEXT,__entitlements` (Swift Build runs with code signing off, so
    /// it doesn't).
    pub simulator_entitlements: Option<&'a Path>,
}

/// The result of a build.
pub struct Outcome {
    pub succeeded: bool,
    /// Descriptions of the steps that failed, for xcodebuild's summary.
    pub failed: Vec<String>,
    /// Output of failed steps, for gap classification.
    pub failed_output: Vec<(String, String)>,
}

pub fn build(dir: &Path, tc: &Toolchain, r: &Request) -> Result<Outcome> {
    let mut tries = 0;
    loop {
        let (outcome, in_use) = build_once(dir, tc, r)?;
        tries += 1;
        // On Windows a file Swift Build replaces can still be open in a tool
        // it started meanwhile (handles are inherited), and the write fails
        // with a sharing violation. The step passes when run again.
        if outcome.succeeded || !in_use || tries == 3 {
            return Ok(outcome);
        }
        eprintln!("note: a file was in use; building again");
    }
}

fn build_once(dir: &Path, tc: &Toolchain, r: &Request) -> Result<(Outcome, bool)> {
    let dev = prepare_developer_dir()?;
    std::fs::create_dir_all(r.derived_data)?;
    let pif_path = r.derived_data.join("banane.pif.json");
    std::fs::write(&pif_path, serde_json::to_vec(r.pif)?)?;

    let mut table = serde_json::Map::new();
    for (k, v) in fixed_overrides(&dev, tc)? {
        // Settings for Apple targets only, so host tools (Swift macros)
        // build with the host's linker and Swift resources.
        let k = if APPLE_ONLY.contains(&k.as_str()) {
            format!("{k}[sdk=iphone*]")
        } else {
            k
        };
        table.insert(k, v.into());
    }
    table.insert("SYMROOT".into(), r.symroot.into());
    table.insert("OBJROOT".into(), r.objroot.into());
    // The SDK goes in the run destination, as Xcode sends it, not in
    // `SDKROOT`: a command-line `SDKROOT` would also apply to host tools
    // (Swift macros), which must build for the machine running the build.
    let destination = r.sdk.map(|sdk| {
        let arch = r
            .overrides
            .iter()
            .rev()
            .find(|(k, _)| k == "ARCHS")
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| "arm64".into());
        json!({
            "platform": sdk.platform,
            "sdk": sdk.platform,
            "sdkVariant": sdk.platform,
            "targetArchitecture": arch,
            "supportedArchitectures": [arch],
            "disableOnlyActiveArch": true,
        })
    });
    for (k, v) in r.overrides {
        table.insert(k.clone(), v.clone().into());
    }
    // The same request Xcode sends for a scheme build: dependencies found
    // implicitly too (CocoaPods relies on that), across the workspace.
    let request = json!({
        "buildCommand": {"command": "build", "skipDependencies": false, "style": "buildOnly"},
        "configuredTargets": r.targets.iter().map(|g| json!({"guid": g})).collect::<Vec<_>>(),
        "continueBuildingAfterErrors": r.continue_after_errors,
        "dependencyScope": "workspace",
        "enableIndexBuildArena": false,
        "hideShellScriptEnvironment": true,
        "parameters": {
            "action": r.action,
            "configurationName": r.configuration,
            "overrides": {"commandLine": {"table": table}},
            "activeRunDestination": destination,
        },
        "schemeCommand": "launch",
        "showNonLoggedProgress": true,
        "useDryRun": false,
        "useImplicitDependencies": true,
        "useLegacyBuildLocations": false,
        "useParallelTargets": true,
    });
    let request_path = r.derived_data.join("banane.request.json");
    std::fs::write(&request_path, serde_json::to_vec(&request)?)?;

    let mut cmd = Command::new(dir.join(exe("swbuild")));
    cmd.arg("build")
        .arg("--buildRequestFile")
        .arg(&request_path)
        .arg("--derivedDataPath")
        .arg(r.derived_data)
        .arg(&pif_path);
    if cfg!(windows) {
        // Swift Build adds `SystemRoot` to the environment of the tools it
        // runs, and crashes ("Duplicate values for key") if one is there in
        // other letter case, as Git Bash spells it (`SYSTEMROOT`).
        cmd.env_clear();
        for (k, v) in std::env::vars_os() {
            let upper = k.to_string_lossy().to_ascii_uppercase();
            if upper == "SYSTEMROOT" {
                cmd.env("SystemRoot", v);
            } else if upper == "COMSPEC" {
                cmd.env("ComSpec", dev.join("usr/bin").join(exe("cmd")));
            } else if upper != "PATH" {
                cmd.env(k, v);
            }
        }
        if std::env::var_os("BANANE_REAL_SH").is_none() {
            // Found now, while PATH is still there.
            if let Some(sh) = crate::tools::sh::find() {
                cmd.env("BANANE_REAL_SH", sh);
            }
        }
    }
    let path = std::env::join_paths(tool_path(tc))?;
    cmd.env("PATH", path)
        .env("XCODE_EXTRA_PLATFORM_FOLDERS", dev.join("Platforms"))
        .env("XCODE_ONLY_EXTRA_PLATFORM_FOLDERS", "YES")
        .env("BANANE_REAL_LD", &tc.ld.0)
        .env("BANANE_REAL_LD_ARGS", tc.ld.1.join("\u{1f}"))
        .env(
            "SWBUILD_PROVISIONING_INPUTS_TOOL",
            dev.join("usr/bin").join(exe("banane-provisioning-inputs")),
        )
        .env(
            "BANANE_SIMULATOR_ENTITLEMENTS",
            r.simulator_entitlements.unwrap_or(Path::new("")),
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("running {}", dir.join(exe("swbuild")).display()))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let mut log = EventLog::new(r.quiet);
    for line in BufReader::new(stdout).lines() {
        log.line(&line?);
    }
    let status = child.wait()?;
    let in_use = log
        .task_errors
        .iter()
        .any(|m| m.contains("Win32Error(code: 32)"));
    Ok((
        Outcome {
            succeeded: status.success() && log.result.as_deref() == Some("ok"),
            failed: log.failed,
            failed_output: log.failed_output,
        },
        in_use,
    ))
}

/// Turns Swift Build's JSON events into xcodebuild-style output.
struct EventLog {
    quiet: bool,
    /// Task id -> (rule, output so far).
    tasks: std::collections::HashMap<i64, (String, String)>,
    result: Option<String>,
    failed: Vec<String>,
    failed_output: Vec<(String, String)>,
    /// Errors Swift Build reports on a task rather than in its output
    /// (builtin tasks such as ScanDependencies), printed at the end unless
    /// a failed task's output already has them.
    task_errors: Vec<String>,
}

impl EventLog {
    fn new(quiet: bool) -> Self {
        EventLog {
            quiet,
            tasks: Default::default(),
            result: None,
            failed: Vec::new(),
            failed_output: Vec::new(),
            task_errors: Vec::new(),
        }
    }

    fn line(&mut self, line: &str) {
        let Ok(e) = serde_json::from_str::<Value>(line) else {
            // Not an event: swbuild also prints each event's length, and a
            // closing "error: build failed".
            let t = line.trim();
            if !self.quiet
                && !t.is_empty()
                && !t.chars().all(|c| c.is_ascii_digit())
                && !t.starts_with("error: build failed")
            {
                println!("{line}");
            }
            return;
        };
        let s = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("");
        match s("kind") {
            "taskStarted" => {
                let id = e.get("id").and_then(Value::as_i64).unwrap_or(-1);
                let rule = s("ruleInfo").to_string();
                if !self.quiet {
                    let cmd = s("commandLineDisplayString");
                    println!("{rule}\n{cmd}");
                }
                self.tasks.insert(id, (rule, String::new()));
            }
            "taskOutput" => {
                let id = e.get("taskID").and_then(Value::as_i64).unwrap_or(-1);
                let data = s("data");
                if let Some((_, out)) = self.tasks.get_mut(&id) {
                    out.push_str(data);
                }
                // With -quiet, only diagnostics (and failed steps' output, below).
                if !self.quiet || data.contains("error:") || data.contains("warning:") {
                    print!("{data}");
                }
            }
            "taskComplete" => {
                let id = e.get("id").and_then(Value::as_i64).unwrap_or(-1);
                if let Some((rule, out)) = self.tasks.remove(&id) {
                    if s("result") == "failed" {
                        if self.quiet && !(out.contains("error:") || out.contains("warning:")) {
                            print!("{out}");
                        }
                        self.failed.push(rule.clone());
                        self.failed_output.push((rule, out));
                    }
                }
            }
            "error" if line.contains("\"taskID\"") => {
                let msg = s("message");
                if !msg.is_empty() && !self.task_errors.iter().any(|m| m == msg) {
                    self.task_errors.push(msg.to_string());
                }
            }
            "error" | "warning" if !line.contains("\"taskID\"") => {
                // Diagnostics not tied to a task's output (planning errors).
                let loc = e
                    .pointer("/location/path")
                    .and_then(Value::as_str)
                    .map(|p| format!("{p}: "))
                    .unwrap_or_default();
                let kind = s("kind");
                let msg = s("message");
                if !(kind == "error"
                    && e.get("locationContext2")
                        .and_then(|l| l.get("taskSignature"))
                        .is_some())
                {
                    eprintln!("{loc}{kind}: {msg}");
                } else if !self.task_errors.iter().any(|m| m == msg) {
                    self.task_errors.push(msg.to_string());
                }
                if kind == "error"
                    && e.get("locationContext2")
                        .and_then(|l| l.get("taskSignature"))
                        .is_none()
                {
                    self.failed.push(msg.to_string());
                }
            }
            "buildCompleted" => {
                for m in &self.task_errors {
                    if !self
                        .failed_output
                        .iter()
                        .any(|(_, o)| o.contains(m.as_str()))
                    {
                        eprintln!("error: {m}");
                    }
                }
                self.result = Some(s("result").to_string())
            }
            _ => {}
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("banane-engine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn symlink_replaces_a_changed_link_and_keeps_a_right_one() {
        let dir = scratch("symlink");
        let (a, b, link) = (dir.join("a"), dir.join("b"), dir.join("link"));
        symlink(&a, &link).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), a);
        let before = std::fs::symlink_metadata(&link).unwrap().ino();
        symlink(&a, &link).unwrap();
        assert_eq!(std::fs::symlink_metadata(&link).unwrap().ino(), before);
        symlink(&b, &link).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), b);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_unkept_leaves_the_kept_paths_and_their_parents() {
        let dir = scratch("unkept");
        let sdks = dir.join("iPhoneOS.platform/Developer/SDKs");
        std::fs::create_dir_all(&sdks).unwrap();
        for name in ["iPhoneOS.sdk", "iPhoneOS26.0.sdk"] {
            symlink(&dir, &sdks.join(name)).unwrap();
        }
        std::fs::create_dir_all(dir.join("Gone.platform/Developer")).unwrap();
        let keep: HashSet<PathBuf> = [sdks.join("iPhoneOS.sdk")].into_iter().collect();
        remove_unkept(&dir, &keep, 0);
        assert!(std::fs::symlink_metadata(sdks.join("iPhoneOS.sdk")).is_ok());
        assert!(std::fs::symlink_metadata(sdks.join("iPhoneOS26.0.sdk")).is_err());
        assert!(!dir.join("Gone.platform").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn finds_the_xctoolchain_identifier() {
        let d = scratch("xctoolchain");
        let bin = d.join("swift-6.4.3.xctoolchain/usr/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("swiftc"), "").unwrap();
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleIdentifier".into(), "org.swift.643".into());
        plist::Value::Dictionary(info)
            .to_file_xml(d.join("swift-6.4.3.xctoolchain/Info.plist"))
            .unwrap();
        assert_eq!(
            xctoolchain_id(&bin.join("swiftc")).as_deref(),
            Some("org.swift.643")
        );
        std::fs::create_dir_all(d.join("usr/bin")).unwrap();
        assert_eq!(xctoolchain_id(&d.join("usr/bin/swiftc")), None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn links_the_plugin_to_the_real_executable() {
        let d = scratch("plugin");
        let real = d.join("banane");
        std::fs::write(&real, "exe").unwrap();
        std::os::unix::fs::symlink(&real, d.join("xcodebuild")).unwrap();
        let bin = d.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let p = preview_plugin_at(&d.join("xcodebuild"), &bin).unwrap();
        assert!(!std::fs::symlink_metadata(&p)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&p).unwrap(), b"exe");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
