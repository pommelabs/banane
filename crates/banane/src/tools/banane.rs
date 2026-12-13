//! The `banane` front command: setup tasks with no Xcode equivalent.

use crate::env;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const HELP: &str = "\
banane: Xcode-compatible iOS build tools for Linux and Windows.

Usage:
  banane install-tools [DIR]     Create the tool names (xcodebuild, xcrun, ...) in DIR
                                 (default: BANANE_HOME/bin). Put DIR on your PATH.
  banane sdk add PATH            Register an SDK (a cerise iPhoneOS.sdk directory)
  banane sdk list                List registered SDKs
  banane toolchain use DIR       Use the clang/ld64.lld in DIR/bin instead of PATH
  banane toolchain use-swift DIR Use the Swift toolchain in DIR (its root or usr/)
  banane toolchain use-swift-build DIR
                                 Build with Swift Build's swbuild in DIR
  banane toolchain show          Show the compiler and linker banane will use
  banane signing import FILE [--password PW]
                                 Install a signing identity (.p12, or a .cer with its key
                                 beside it, as fastlane match stores them) or a profile
  banane signing list            List signing identities and provisioning profiles
  banane doctor                  Check the setup
  banane TOOL [ARGS...]          Run a tool directly, e.g. `banane xcodebuild -list`

Tools: xcodebuild, xcrun, xcode-select, plutil, PlistBuddy, codesign, security
";

pub fn main(args: Vec<String>) -> Result<u8> {
    let rest: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    match args.first().map(String::as_str) {
        Some("install-tools") => install_tools(rest.first().map(PathBuf::from)),
        Some("sdk") => match rest.as_slice() {
            ["add", path] => sdk_add(Path::new(path)),
            ["list"] | [] => sdk_list(),
            _ => bail!("usage: banane sdk add PATH | banane sdk list"),
        },
        Some("toolchain") => match rest.as_slice() {
            ["use", dir] => {
                let mut cfg = env::load_config();
                let dir =
                    env::canonicalize(dir).with_context(|| format!("{dir} does not exist"))?;
                cfg["toolchain"] = json!(dir.to_string_lossy());
                env::save_config(&cfg)?;
                toolchain_show()
            }
            ["use-swift", dir] => {
                let mut cfg = env::load_config();
                let dir = env::canonicalize(dir)
                    .with_context(|| format!("{dir} does not exist"))?;
                cfg["swift_toolchain"] = json!(dir.to_string_lossy());
                env::save_config(&cfg)?;
                toolchain_show()
            }
            ["use-swift-build", dir] => {
                let mut cfg = env::load_config();
                let dir = env::canonicalize(dir)
                    .with_context(|| format!("{dir} does not exist"))?;
                if !dir.join(crate::engine::exe("swbuild")).is_file() {
                    bail!("{} has no swbuild", dir.display());
                }
                cfg["swift_build"] = json!(dir.to_string_lossy());
                env::save_config(&cfg)?;
                toolchain_show()
            }
            ["show"] | [] => toolchain_show(),
            _ => bail!(
                "usage: banane toolchain use DIR | banane toolchain use-swift DIR | banane toolchain use-swift-build DIR | banane toolchain show"
            ),
        },
        Some("signing") => signing(&rest),
        Some("doctor") => doctor(),
        Some("--version") | Some("version") => {
            println!("banane {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Some(other) => {
            eprint!("banane: unknown command '{other}'\n\n{HELP}");
            Ok(64)
        }
        None => {
            print!("{HELP}");
            Ok(0)
        }
    }
}

fn install_tools(dir: Option<PathBuf>) -> Result<u8> {
    let dir = dir.unwrap_or_else(|| env::home().join("bin"));
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let exe = std::env::current_exe().context("finding the banane executable")?;
    let windows: &[_] = if cfg!(windows) {
        crate::tools::WINDOWS_TOOLS
    } else {
        &[]
    };
    for (name, _) in crate::tools::TOOLS.iter().chain(windows) {
        let dest = dir.join(if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        });
        let _ = std::fs::remove_file(&dest);
        #[cfg(unix)]
        if *name == "xcrun" {
            if let Some(script) = crate::tools::xcrun::macos_launcher(&exe) {
                crate::tools::xcrun::write_launcher(&script, &dest)
                    .with_context(|| format!("creating {}", dest.display()))?;
                println!("{}", dest.display());
                continue;
            }
        }
        link_tool(&exe, &dest).with_context(|| format!("creating {}", dest.display()))?;
        println!("{}", dest.display());
    }
    println!("\nAdd {} to your PATH to use these tools.", dir.display());
    // Script phases call PlistBuddy by its macOS path, not from PATH.
    if cfg!(unix) && !Path::new("/usr/libexec/PlistBuddy").exists() {
        println!(
            "Scripts that run /usr/libexec/PlistBuddy also need:\n  sudo ln -s {} /usr/libexec/PlistBuddy",
            exe.display()
        );
    }
    // fastlane's gym runs /usr/bin/xcrun by its macOS path, and some build
    // phases (React Native's embed-flavored-frameworks.sh) sign with
    // /usr/bin/codesign when signing is on.
    if cfg!(unix) && !Path::new("/usr/bin/xcrun").exists() {
        println!(
            "fastlane (gym) also needs:\n  sudo ln -s {} /usr/bin/xcrun",
            dir.join("xcrun").display()
        );
    }
    if cfg!(unix) && !Path::new("/usr/bin/codesign").exists() {
        println!(
            "Device builds with a signing identity installed (banane signing import) may also need:\n  sudo ln -s {} /usr/bin/codesign",
            dir.join("codesign").display()
        );
    }
    Ok(0)
}

fn signing(args: &[&str]) -> Result<u8> {
    match args {
        ["import", files @ ..] if !files.is_empty() => {
            let mut password = None;
            let mut paths = Vec::new();
            let mut i = 0;
            while i < files.len() {
                if files[i] == "--password" {
                    i += 1;
                    password = files.get(i).copied();
                } else {
                    paths.push(files[i]);
                }
                i += 1;
            }
            for p in paths {
                println!("{}", crate::provisioning::import(Path::new(p), password)?);
            }
            Ok(0)
        }
        ["list"] | [] => {
            let ids = crate::provisioning::identities();
            println!(
                "Identities ({}):",
                crate::provisioning::keychain_dir().display()
            );
            for i in &ids {
                println!(
                    "  {} \"{}\"{}",
                    i.sha1,
                    i.name,
                    if i.is_valid() { "" } else { " (expired)" }
                );
            }
            println!("Provisioning profiles:");
            for p in crate::provisioning::profiles() {
                println!(
                    "  {} \"{}\" {} {:?} team {}{}",
                    p.uuid,
                    p.name,
                    p.app_id(),
                    p.kind(),
                    p.team(),
                    if p.is_expired() { " (expired)" } else { "" }
                );
            }
            Ok(0)
        }
        _ => bail!("usage: banane signing import FILE... [--password PW] | banane signing list"),
    }
}

#[cfg(unix)]
fn link_tool(exe: &Path, dest: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(exe, dest)
}

#[cfg(windows)]
fn link_tool(exe: &Path, dest: &Path) -> std::io::Result<()> {
    // Hard links need no special privileges on NTFS; fall back to a copy.
    std::fs::hard_link(exe, dest).or_else(|_| std::fs::copy(exe, dest).map(|_| ()))
}

fn sdk_add(path: &Path) -> Result<u8> {
    let path =
        env::canonicalize(path).with_context(|| format!("{} does not exist", path.display()))?;
    let sdk = env::Sdk::load(&path)?;
    let mut cfg = env::load_config();
    let mut list: Vec<Value> = cfg
        .get("sdks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let p = json!(path.to_string_lossy());
    if !list.contains(&p) {
        list.push(p);
    }
    cfg["sdks"] = Value::Array(list);
    env::save_config(&cfg)?;
    println!(
        "Registered {} ({}) at {}",
        sdk.display_name,
        sdk.canonical_name,
        path.display()
    );
    Ok(0)
}

fn sdk_list() -> Result<u8> {
    let sdks = env::installed_sdks();
    if sdks.is_empty() {
        println!("No SDKs registered. Use `banane sdk add <path-to-iPhoneOS.sdk>`.");
    }
    for s in sdks {
        println!(
            "{:<24} {:<16} {}",
            s.display_name,
            s.canonical_name,
            s.path.display()
        );
    }
    Ok(0)
}

fn toolchain_show() -> Result<u8> {
    let tc = env::toolchain()?;
    println!("clang: {}", tc.clang.display());
    println!("ld:    {} {}", tc.ld.0.display(), tc.ld.1.join(" "));
    match &tc.swiftc {
        Some(p) => println!("swiftc: {}", p.display()),
        None => println!("swiftc: not found (needed only for Swift sources)"),
    }
    match crate::engine::swift_build_dir() {
        Some(d) => println!(
            "engine: Swift Build ({})",
            d.join(crate::engine::exe("swbuild")).display()
        ),
        None => println!("engine: banane's own build steps"),
    }
    Ok(0)
}

/// The LLVM major version `ld64.lld --version` reports ("LLD 18.1.3 ...").
fn lld_major(ld: &Path) -> Option<u32> {
    let out = std::process::Command::new(ld)
        .arg("--version")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let rest = &text[text.find("LLD ")? + 4..];
    rest.split('.').next()?.trim().parse().ok()
}

fn doctor() -> Result<u8> {
    let mut ok = true;
    println!("banane {}", env!("CARGO_PKG_VERSION"));
    println!("home: {}", env::home().display());
    match env::toolchain() {
        Ok(tc) => {
            println!(
                "ok    toolchain: {} and {}",
                tc.clang.display(),
                tc.ld.0.display()
            );
            if let Some(v) = lld_major(&tc.ld.0) {
                if v < 19 {
                    println!(
                        "warn  ld64.lld: LLVM {v}'s lld links Objective-C stubs (objc_msgSend$...) \
                         from prebuilt libraries with wrong selectors; use LLVM 19 or later"
                    );
                }
            }
            // Swift is optional: only apps with Swift sources need it.
            match tc.swiftc.as_deref().map(env::swift_version) {
                Some(Ok(v)) if v == env::SWIFT_VERSION => {
                    println!("ok    swiftc: Swift {v}")
                }
                Some(Ok(v)) => println!(
                    "warn  swiftc: Swift {v}, but cerise needs Swift {}",
                    env::SWIFT_VERSION
                ),
                Some(Err(e)) => println!("warn  swiftc: {e}"),
                None => println!(
                    "warn  swiftc: not found; Swift apps need Swift {} (banane toolchain use-swift DIR)",
                    env::SWIFT_VERSION
                ),
            }
        }
        Err(e) => {
            ok = false;
            println!("FAIL  toolchain: {e}");
        }
    }
    match env::find_sdk(None) {
        Ok(s) => println!("ok    SDK: {} at {}", s.display_name, s.path.display()),
        Err(e) => {
            ok = false;
            println!("FAIL  SDK: {e}");
        }
    }
    // On a Mac, /bin/sh is bash, and scripts that come with projects rely on
    // it: CocoaPods' generated scripts use `set -o pipefail`, React Native's
    // use `source`. Swift Build runs them as they are.
    if cfg!(unix) && !cfg!(target_os = "macos") {
        let sh = std::fs::canonicalize("/bin/sh").ok();
        if sh
            .as_ref()
            .is_some_and(|p| p.file_name().is_some_and(|n| n != "bash"))
        {
            println!(
                "warn  /bin/sh is {}, not bash as on a Mac; CocoaPods and React Native script phases need bash there",
                sh.map(|p| p.display().to_string()).unwrap_or_default()
            );
        }
    }
    Ok(if ok { 0 } else { 1 })
}
