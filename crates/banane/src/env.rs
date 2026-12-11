//! Where banane keeps its state, and how it finds SDKs and the compiler toolchain.
//!
//! - `BANANE_HOME` (default `~/.banane`, or `%LOCALAPPDATA%\banane` on Windows)
//!   holds `config.json`, which records installed SDKs and the active toolchain.
//!   Without it, a tool run from `BANANE_HOME/bin` (`banane install-tools`)
//!   or the developer directory finds the home it was installed in, so
//!   scripts that clear the environment (`env -i PATH="$PATH" xcodebuild`,
//!   as Expo's do) still reach the same SDKs and toolchain.
//! - `DEVELOPER_DIR` is honoured for `xcode-select -p`, as on a Mac.
//! - `SDKROOT` may be set to an SDK path or name and overrides the config.
//! - `BANANE_TOOLCHAIN` may point at a toolchain directory (with `bin/clang`
//!   and `bin/ld64.lld`). Otherwise the config's toolchain, then `PATH`, is used.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn home() -> PathBuf {
    if let Some(h) = std::env::var_os("BANANE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(h);
    }
    static INVOKED: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    if let Some(h) = INVOKED.get_or_init(invoked_home) {
        return h.clone();
    }
    if cfg!(windows) {
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(l).join("banane");
        }
    }
    let user = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .unwrap_or_default();
    PathBuf::from(user).join(".banane")
}

/// The module cache every build shares: the Swift and Clang modules built
/// from the SDK (Foundation, UIKit, SwiftUI and so on), which take most of a
/// small Swift app's build. Xcode shares one across projects in its default
/// DerivedData folder; banane shares one across all builds, including those
/// given their own `-derivedDataPath`, as conformance and App Centre run
/// them. The compilers key each module by its flags and SDK, lock it while
/// building it, and prune modules unused for four days. A project or a
/// command-line `MODULE_CACHE_DIR` still wins.
pub fn module_cache_dir() -> PathBuf {
    home().join("ModuleCache.noindex")
}

/// The banane home a tool was run from: the nearest directory above the
/// program, as invoked (not with links resolved), that has a `config.json`.
fn invoked_home() -> Option<PathBuf> {
    let argv0 = PathBuf::from(std::env::args_os().next()?);
    let program = if argv0.components().count() > 1 {
        argv0
    } else {
        let names = [argv0.clone(), argv0.with_extension("exe")];
        std::env::split_paths(&std::env::var_os("PATH")?)
            .flat_map(|d| names.iter().map(move |n| d.join(n)))
            .find(|p| p.is_file())?
    };
    program
        .parent()?
        .ancestors()
        .skip(1)
        .take(3)
        .find(|d| d.join("config.json").is_file())
        .map(Path::to_path_buf)
}

fn config_path() -> PathBuf {
    home().join("config.json")
}

/// `std::fs::canonicalize`, but on Windows without the `\\?\` prefix it adds
/// when it can be dropped. clang and lld append `/`-separated paths (such as
/// `System/Library/Frameworks` under `-isysroot`), and Windows treats `/` in a
/// `\\?\` path as part of a file name, so nothing under it would be found.
pub fn canonicalize(path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(strip_verbatim)
}

/// Turns `\\?\C:\dir` into `C:\dir` and `\\?\UNC\server\share` into
/// `\\server\share`; leaves every other path, and every path off Windows, alone.
pub fn strip_verbatim(path: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return path;
    }
    let Some(s) = path.to_str() else { return path };
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

pub fn load_config() -> Value {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}))
}

pub fn save_config(v: &Value) -> Result<()> {
    std::fs::create_dir_all(home())?;
    std::fs::write(config_path(), serde_json::to_string_pretty(v)? + "\n")
        .with_context(|| format!("writing {}", config_path().display()))
}

/// The "developer directory" reported by `xcode-select -p`.
pub fn developer_dir() -> PathBuf {
    std::env::var_os("DEVELOPER_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(home)
}

/// An installed SDK.
#[derive(Debug, Clone)]
pub struct Sdk {
    pub path: PathBuf,
    /// Platform name, e.g. `iphoneos`.
    pub platform: String,
    pub version: String,
    pub canonical_name: String,
    pub display_name: String,
}

impl Sdk {
    pub fn load(path: &Path) -> Result<Sdk> {
        let settings = path.join("SDKSettings.json");
        let text = std::fs::read_to_string(&settings)
            .with_context(|| format!("{} is not an SDK (no SDKSettings.json)", path.display()))?;
        let v: Value = serde_json::from_str(&text)
            .with_context(|| format!("parsing {}", settings.display()))?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let platform = v
            .pointer("/DefaultProperties/PLATFORM_NAME")
            .and_then(Value::as_str)
            .unwrap_or("iphoneos")
            .to_string();
        Ok(Sdk {
            // Configs written before canonicalize() existed hold \\?\ paths.
            path: strip_verbatim(path.to_path_buf()),
            platform,
            version: s("Version"),
            canonical_name: s("CanonicalName"),
            display_name: s("DisplayName"),
        })
    }

    pub fn default_deployment_target(&self) -> String {
        let v: Value = std::fs::read_to_string(self.path.join("SDKSettings.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(json!({}));
        v.get("DefaultDeploymentTarget")
            .and_then(Value::as_str)
            .unwrap_or(&self.version)
            .to_string()
    }
}

/// SDKs registered with `banane sdk add`.
pub fn installed_sdks() -> Vec<Sdk> {
    let cfg = load_config();
    cfg.get("sdks")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter_map(|p| Sdk::load(Path::new(p)).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `v` names an SDK (`iphoneos`) or is the path of an Apple one.
fn is_apple_sdk_ref(v: &str) -> bool {
    const APPLE: &[&str] = &["iphone", "macosx", "appletv", "watch", "xr"];
    let p = Path::new(v);
    if !p.join("SDKSettings.json").exists() {
        return !p.is_absolute();
    }
    Sdk::load(p).is_ok_and(|s| APPLE.iter().any(|a| s.platform.starts_with(a)))
}

/// Resolves an SDK by name (`iphoneos`, `iphoneos26.0`) or path.
/// With no name, uses `SDKROOT` if set, else `iphoneos`.
pub fn find_sdk(name: Option<&str>) -> Result<Sdk> {
    // Swift for Windows sets SDKROOT to its Windows SDK for every program, so
    // only an Apple SDK (or an SDK name) there counts.
    let env_root = std::env::var("SDKROOT")
        .ok()
        .filter(|v| !v.is_empty() && is_apple_sdk_ref(v));
    let name = name
        .map(str::to_string)
        .or(env_root)
        .unwrap_or_else(|| "iphoneos".into());
    let as_path = Path::new(&name);
    if as_path.join("SDKSettings.json").exists() {
        return Sdk::load(as_path);
    }
    let sdks = installed_sdks();
    let mut matches: Vec<Sdk> = sdks
        .into_iter()
        .filter(|s| s.canonical_name == name || s.platform == name)
        .collect();
    // Newest first.
    matches.sort_by_key(|s| std::cmp::Reverse(version_key(&s.version)));
    matches.into_iter().next().ok_or_else(|| {
        anyhow!("SDK \"{name}\" cannot be located. Install cerise and register it with `banane sdk add <path-to-iPhoneOS.sdk>`.")
    })
}

pub fn version_key(v: &str) -> Vec<u32> {
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// The compiler toolchain banane drives.
#[derive(Debug, Clone)]
pub struct Toolchain {
    pub clang: PathBuf,
    /// Linker command: program plus leading arguments (e.g. `lld -flavor darwin`).
    pub ld: (PathBuf, Vec<String>),
    /// The Swift compiler, if one was found. Only needed for Swift sources.
    pub swiftc: Option<PathBuf>,
}

/// The Swift version cerise's `.swiftinterface` files are built with; the
/// compiler must match it exactly.
pub const SWIFT_VERSION: &str = "6.4.3";

/// The version a `swiftc` reports, such as "6.4.3".
pub fn swift_version(swiftc: &Path) -> Result<String> {
    let out = std::process::Command::new(swiftc)
        .arg("--version")
        .output()
        .with_context(|| format!("running {}", swiftc.display()))?;
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    text.split("Swift version ")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .map(str::to_string)
        .ok_or_else(|| anyhow!("could not read the version of {}", swiftc.display()))
}

/// A Swift resource directory for building against an Apple SDK.
///
/// A Swift toolchain built for Linux ships modules for Linux (CoreFoundation,
/// Dispatch, ...) in its `lib/swift`, which would shadow the SDK's, and lacks
/// the parent module map Apple's toolchains install so that clang finds
/// SwiftShims. This makes, once per toolchain, a directory with only the
/// platform-neutral parts (clang's headers, the shims, compiler plugins) and
/// that module map.
pub fn swift_resource_dir(swiftc: &Path) -> Result<PathBuf> {
    let swiftc = canonicalize(swiftc).unwrap_or_else(|_| swiftc.to_path_buf());
    let usr = swiftc.parent().and_then(Path::parent);
    let lib = usr
        .map(|usr| usr.join("lib").join("swift"))
        .ok_or_else(|| anyhow!("{} is not in a toolchain's usr/bin", swiftc.display()))?;
    // Swift for Windows keeps the shims in its Windows SDK, not the toolchain.
    let shims_lib = std::iter::once(lib.clone())
        .chain(usr.map(windows_sdk_swift_libs).unwrap_or_default())
        .find(|d| d.join("shims").is_dir())
        .ok_or_else(|| anyhow!("{} has no lib/swift/shims next to it", swiftc.display()))?;
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in lib.to_string_lossy().bytes() {
        hash = (hash ^ b as u64).wrapping_mul(0x100000001b3);
    }
    let dir = home().join("swift-resources").join(format!("{hash:016x}"));
    let map = dir.join("module.modulemap");
    if map.exists() {
        return Ok(dir);
    }
    let tmp = dir.with_extension("tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    for name in ["clang", "shims", "host", "apinotes"] {
        let src = if name == "shims" {
            shims_lib.join(name)
        } else {
            lib.join(name)
        };
        if src.exists() {
            link_or_copy(&src, &tmp.join(name))?;
        }
    }
    std::fs::write(
        tmp.join("module.modulemap"),
        "extern module SwiftShims \"shims/module.modulemap\"\n\
         extern module _SwiftConcurrencyShims \"shims/module.modulemap\"\n\
         extern module SwiftOverlayShims \"shims/module.modulemap\"\n",
    )?;
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&tmp, &dir)?;
    Ok(dir)
}

/// The `usr/lib/swift` directories of the Windows SDKs installed beside a
/// Swift for Windows toolchain: `Swift/Toolchains/<v>/usr` has
/// `Swift/Platforms/<v>/Windows.platform/Developer/SDKs/Windows.sdk/usr`.
fn windows_sdk_swift_libs(usr: &Path) -> Vec<PathBuf> {
    let (Some(toolchain), Some(swift)) = (usr.parent(), usr.ancestors().nth(3)) else {
        return Vec::new();
    };
    let sdk_lib = |v: &Path| v.join("Windows.platform/Developer/SDKs/Windows.sdk/usr/lib/swift");
    // Prefer the platform of the toolchain's own version ("6.4.3" for "6.4.3+Asserts").
    let version = toolchain
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.split('+').next())
        .unwrap_or_default();
    let platforms = swift.join("Platforms");
    let mut libs = vec![sdk_lib(&platforms.join(version))];
    libs.extend(
        std::fs::read_dir(&platforms)
            .into_iter()
            .flatten()
            .flatten()
            .map(|v| sdk_lib(&v.path())),
    );
    libs
}

#[cfg(unix)]
fn link_or_copy(src: &Path, dest: &Path) -> Result<()> {
    std::os::unix::fs::symlink(src, dest).with_context(|| format!("linking {}", dest.display()))
}

#[cfg(not(unix))]
fn link_or_copy(src: &Path, dest: &Path) -> Result<()> {
    crate::tools::xcodebuild::copy_tree(src, dest)
}

/// Where to look for `swiftc`: `BANANE_SWIFT_TOOLCHAIN`, then the
/// `swift_toolchain` config key (`banane toolchain use-swift`), each a Swift
/// toolchain's root or `usr` directory. `None` means: search like clang.
pub fn swift_toolchain_dir() -> Option<PathBuf> {
    std::env::var_os("BANANE_SWIFT_TOOLCHAIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            load_config()
                .get("swift_toolchain")
                .and_then(Value::as_str)
                .map(PathBuf::from)
        })
}

/// clang alone, found as [`toolchain`] finds it, for tools that need no
/// linker (the Metal compiler). banane's own clang shim is skipped.
pub fn clang() -> Result<PathBuf> {
    let (dir, search) = toolchain_search();
    let me = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::canonicalize(p).ok());
    for d in &search {
        for cand in [d.join("clang"), d.join("clang.exe")] {
            if cand.is_file() && (me.is_none() || std::fs::canonicalize(&cand).ok() != me) {
                return Ok(cand);
            }
        }
    }
    Err(anyhow!("clang was not found{}", where_(&dir)))
}

fn toolchain_search() -> (Option<PathBuf>, Vec<PathBuf>) {
    let dir = std::env::var_os("BANANE_TOOLCHAIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            load_config()
                .get("toolchain")
                .and_then(Value::as_str)
                .map(PathBuf::from)
        });
    let search: Vec<PathBuf> = match &dir {
        Some(d) => vec![d.join("bin")],
        None => std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default(),
    };
    (dir, search)
}

pub fn toolchain() -> Result<Toolchain> {
    let dir = std::env::var_os("BANANE_TOOLCHAIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            load_config()
                .get("toolchain")
                .and_then(Value::as_str)
                .map(PathBuf::from)
        });
    let search: Vec<PathBuf> = match &dir {
        Some(d) => vec![d.join("bin")],
        None => std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default(),
    };
    let find = |names: &[&str]| -> Option<PathBuf> {
        for d in &search {
            for n in names {
                for cand in [d.join(n), d.join(format!("{n}.exe"))] {
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
        None
    };
    let clang = find(&["clang"]).ok_or_else(|| anyhow!("clang was not found{}", where_(&dir)))?;
    // The linker skips Swift toolchains: their lld is built without Apple
    // platforms. They come first on the PATH a build phase sees, so a
    // banane run inside a build (expo-modules-jsi's build phase runs
    // xcodebuild under `env -i`) would otherwise pick theirs. It also skips
    // banane's own ld64.lld, which that PATH has too and which would run
    // itself.
    let me = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::canonicalize(p).ok());
    let not_me = |p: &Path| me.is_none() || std::fs::canonicalize(p).ok() != me;
    let ld_search: Vec<&PathBuf> = search
        .iter()
        .filter(|d| !(d.join("swift-frontend").is_file() || d.join("swift-frontend.exe").is_file()))
        .collect();
    let find_ld = |names: &[&str]| -> Option<PathBuf> {
        for d in &ld_search {
            for n in names {
                for cand in [d.join(n), d.join(format!("{n}.exe"))] {
                    if cand.is_file() && not_me(&cand) {
                        return Some(cand);
                    }
                }
            }
        }
        None
    };
    let ld = if let Some(p) = find_ld(&["ld64.lld"]) {
        (p, vec![])
    } else if let Some(p) = find_ld(&["lld"]) {
        (p, vec!["-flavor".into(), "darwin".into()])
    } else {
        // Distribution packages often version the name, e.g. ld64.lld-18.
        let versioned = ld_search.iter().find_map(|d| {
            std::fs::read_dir(d)
                .ok()?
                .flatten()
                .map(|e| e.path())
                .find(|p| {
                    p.file_name()
                        .and_then(|f| f.to_str())
                        .is_some_and(|f| f.starts_with("ld64.lld"))
                        && not_me(p)
                })
        });
        match versioned {
            Some(p) => (p, vec![]),
            None => bail!(
                "ld64.lld was not found{}. Install LLVM's lld.",
                where_(&dir)
            ),
        }
    };
    let swiftc = match swift_toolchain_dir() {
        Some(d) => [d.join("usr/bin"), d.join("bin")]
            .into_iter()
            .flat_map(|b| [b.join("swiftc"), b.join("swiftc.exe")])
            .find(|p| p.is_file()),
        None => find(&["swiftc"]),
    };
    Ok(Toolchain { clang, ld, swiftc })
}

fn where_(dir: &Option<PathBuf>) -> String {
    match dir {
        Some(d) => format!(" in toolchain {}", d.display()),
        None => " on PATH".into(),
    }
}

/// Apple's open-source ld64, which links 32-bit ARM (armv6, armv7); LLVM's
/// ld64.lld cannot. On Linux it comes from cctools-port, installed as
/// `ld64` or with a target prefix such as `arm-apple-darwin11-ld`.
/// `BANANE_LD64` or the config's `ld64` names it; otherwise PATH is searched.
pub fn apple_ld64() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("BANANE_LD64").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if let Some(p) = load_config().get("ld64").and_then(Value::as_str) {
        return Some(PathBuf::from(p));
    }
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    let exe = std::env::consts::EXE_SUFFIX;
    if let Some(p) = dirs
        .iter()
        .map(|d| d.join(format!("ld64{exe}")))
        .find(|p| p.is_file())
    {
        return Some(p);
    }
    dirs.iter().find_map(|d| {
        let mut found: Vec<PathBuf> = std::fs::read_dir(d)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name().and_then(|f| f.to_str()).is_some_and(|f| {
                    let f = f.strip_suffix(exe).unwrap_or(f);
                    f.starts_with("arm-apple-darwin") && f.ends_with("-ld")
                })
            })
            .collect();
        found.sort();
        found.pop()
    })
}

/// An LLVM tool such as `llvm-lipo`, next to clang or on PATH, versioned or
/// not (distributions install `llvm-lipo-18`; the highest version wins).
pub fn llvm_tool(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(tc) = toolchain() {
        if let Some(d) = tc.clang.parent() {
            dirs.push(d.to_path_buf());
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    if let Some(p) = dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file()) {
        return Some(p);
    }
    let prefix = format!("{name}-");
    let mut best: Option<(u32, PathBuf)> = None;
    for d in &dirs {
        let Ok(entries) = std::fs::read_dir(d) else {
            continue;
        };
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            let file = file
                .strip_suffix(std::env::consts::EXE_SUFFIX)
                .unwrap_or(&file);
            if let Some(v) = file
                .strip_prefix(&prefix)
                .and_then(|v| v.parse::<u32>().ok())
            {
                if best.as_ref().is_none_or(|(b, _)| v > *b) {
                    best = Some((v, e.path()));
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::strip_verbatim;
    use std::path::PathBuf;

    #[test]
    fn strips_verbatim_prefixes() {
        let s = |p: &str| strip_verbatim(PathBuf::from(p));
        assert_eq!(s(r"\\?\D:\a\cerise\sdk"), PathBuf::from(r"D:\a\cerise\sdk"));
        assert_eq!(
            s(r"\\?\UNC\server\share\x"),
            PathBuf::from(r"\\server\share\x")
        );
        assert_eq!(s(r"C:\plain"), PathBuf::from(r"C:\plain"));
        assert_eq!(s(r"\\?\Volume{abc}\x"), PathBuf::from(r"\\?\Volume{abc}\x"));
    }
}

#[cfg(test)]
mod tests {
    use super::is_apple_sdk_ref;

    #[test]
    fn sdkroot_ignores_non_apple_sdks() {
        let dir = std::env::temp_dir().join(format!("banane-sdkroot-{}", std::process::id()));
        let sdk = |name: &str, platform: &str| {
            let p = dir.join(name);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(
                p.join("SDKSettings.json"),
                format!(r#"{{"DefaultProperties": {{"PLATFORM_NAME": "{platform}"}}}}"#),
            )
            .unwrap();
            p.to_string_lossy().into_owned()
        };
        assert!(!is_apple_sdk_ref(&sdk("Windows.sdk", "windows")));
        assert!(is_apple_sdk_ref(&sdk("iPhoneOS.sdk", "iphoneos")));
        assert!(is_apple_sdk_ref("iphonesimulator"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
