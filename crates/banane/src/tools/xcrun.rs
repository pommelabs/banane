//! `xcrun`: locate SDKs and tools, or run a tool.

use crate::env;
use anyhow::{bail, Result};
use std::path::PathBuf;
use std::process::Command;

const USAGE: &str = "Usage: xcrun [options] <tool name> ... arguments ...\n\n  --sdk <sdk name>        find the tool for the given SDK name\n  --find <tool>           only find and print the tool path\n  --show-sdk-path         show selected SDK install path\n  --show-sdk-version      show selected SDK version\n  --show-sdk-build-version show selected SDK build version\n  --show-sdk-platform-path show selected SDK platform path\n  --show-sdk-platform-version show selected SDK platform version\n  -v, --verbose           show verbose logging output\n";

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut sdk_name: Option<String> = None;
    let mut i = 1;
    let mut verbose = false;
    let mut find = false;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--sdk" | "-sdk" => {
                sdk_name = args.get(i + 1).cloned();
                i += 2;
            }
            "-v" | "--verbose" | "-l" | "--log" | "-n" | "--no-cache" | "-k" | "--kill-cache" => {
                verbose |= a == "-v" || a == "--verbose";
                i += 1;
            }
            "--toolchain" => i += 2,
            "--show-sdk-path"
            | "--show-sdk-version"
            | "--show-sdk-build-version"
            | "--show-sdk-platform-path"
            | "--show-sdk-platform-version" => {
                let sdk = env::find_sdk(sdk_name.as_deref())?;
                match a {
                    "--show-sdk-path" => println!("{}", sdk.path.display()),
                    "--show-sdk-version" | "--show-sdk-platform-version" => {
                        println!("{}", sdk.version)
                    }
                    "--show-sdk-build-version" => println!("cerise-{}", sdk.version),
                    _ => println!(
                        "{}",
                        sdk.path
                            .parent()
                            .and_then(|p| p.parent())
                            .unwrap_or(&sdk.path)
                            .display()
                    ),
                }
                return Ok(0);
            }
            // A mode, not an option with a value: the tool is the first
            // operand, after any other options (`xcrun -find -sdk iphoneos
            // cc`, as React Native's ios-configure-glog.sh runs it).
            "-f" | "--find" | "-find" => {
                find = true;
                i += 1;
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(0);
            }
            "--version" => {
                println!("xcrun version 70 (banane {}).", env!("CARGO_PKG_VERSION"));
                return Ok(0);
            }
            _ if a.starts_with('-') => bail!("unrecognized option: {a}"),
            _ => break,
        }
    }
    let Some(tool) = args.get(i) else {
        if find {
            bail!("--find needs a tool name");
        }
        eprint!("{USAGE}");
        return Ok(64);
    };
    if find {
        let path = match tool.as_str() {
            "clang" | "cc" => clang_shim("clang")?,
            "clang++" | "c++" => clang_shim("clang++")?,
            _ => find_tool(tool)?,
        };
        println!("{}", path.display());
        return Ok(0);
    }
    let path = find_tool(tool)?;
    if verbose {
        eprintln!("xcrun: running {}", path.display());
    }
    let mut cmd = Command::new(&path);
    if path == std::env::current_exe()? {
        // A banane tool: run it under its own name.
        let mut sub = vec![tool.clone()];
        sub.extend(args[i + 1..].iter().cloned());
        let f = crate::tools::lookup(tool).expect("listed tool");
        return f(sub);
    }
    let mut rest: Vec<String> = args[i + 1..].to_vec();
    if tool == "clang" || tool == "clang++" || tool == "cc" || tool == "c++" {
        let sdk = env::find_sdk(sdk_name.as_deref());
        if let Ok(sdk) = &sdk {
            cmd.env("SDKROOT", &sdk.path);
        }
        let tc = env::toolchain()?;
        rest = apple_clang_args(rest, sdk_name.as_deref(), &tc.ld.0);
        // cerise has no macOS SDK. Tools that link a macOS stub (Expo's
        // create-stub-xcframework.sh makes an empty dylib that CocoaPods only
        // inspects) get one without libSystem rather than a link error.
        if sdk.is_err() && sdk_name.as_deref().is_some_and(|n| n.starts_with("macosx")) {
            rest.insert(0, "-nostdlib".into());
        }
    }
    // The Swift toolchain for Windows is an assertions build, and its
    // dsymutil's classic linker trips one on Flutter's DWARF (exiting
    // with a crash after writing an empty dSYM); the parallel linker
    // handles it.
    if cfg!(windows) && tool == "dsymutil" && !rest.iter().any(|a| a.starts_with("--linker")) {
        rest.splice(0..0, ["--linker".to_string(), "parallel".to_string()]);
    }
    let status = cmd.args(&rest).status()?;
    Ok(crate::tools::exit_code(status))
}

/// Finds a tool: banane's own tools, then the toolchain, then PATH.
pub fn find_tool(name: &str) -> Result<PathBuf> {
    // The toolchain's clang, not banane's `clang` shim (see clang_shim).
    let shim = matches!(name, "clang" | "clang++");
    if !shim && crate::tools::lookup(name).is_some() {
        return Ok(std::env::current_exe()?);
    }
    let tc = env::toolchain()?;
    match name {
        "clang" | "cc" | "clang++" | "c++" | "gcc" | "g++" => {
            let dir = tc.clang.parent().map(PathBuf::from).unwrap_or_default();
            let want = if name.ends_with("++") {
                "clang++"
            } else {
                "clang"
            };
            let p = dir.join(want);
            return Ok(if p.exists() { p } else { tc.clang });
        }
        "ld" | "ld64.lld" => return Ok(tc.ld.0),
        _ => {}
    }
    // llvm-* equivalents of the cctools names.
    let llvm_name = match name {
        "lipo" | "otool" | "nm" | "strip" | "ar" | "install_name_tool" | "size" | "objdump"
        | "dsymutil" | "libtool" => Some(format!("llvm-{name}")),
        _ => None,
    };
    let clang_dir = tc.clang.parent().map(PathBuf::from).unwrap_or_default();
    let mut dirs = vec![clang_dir];
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    for d in &dirs {
        for n in [Some(name.to_string()), llvm_name.clone()]
            .into_iter()
            .flatten()
        {
            for cand in [d.join(&n), d.join(format!("{n}.exe"))] {
                if cand.is_file() {
                    return Ok(cand);
                }
            }
        }
    }
    bail!("unable to find utility \"{name}\", not a developer tool or in PATH")
}

/// Apple's clang targets Darwin by default, so tools run `xcrun clang -arch
/// arm64 -miphoneos-version-min=15.0 ...` without a target; LLVM's clang
/// elsewhere targets the host. Adds the Apple target those flags describe,
/// and Apple's linker (ld64.lld) when linking.
fn apple_clang_args(
    mut args: Vec<String>,
    sdk_name: Option<&str>,
    ld: &std::path::Path,
) -> Vec<String> {
    let target = args.iter().enumerate().find_map(|(i, a)| {
        if a == "-target" {
            args.get(i + 1).cloned()
        } else {
            a.strip_prefix("--target=").map(str::to_string)
        }
    });
    if let Some(target) = target {
        // A Darwin target already named, as Dart's native_toolchain_c does
        // (`clang -target arm64-apple-ios ... -shared`): the link still needs
        // ld64.lld, where LLVM's clang would otherwise run the host's ld.
        if target.contains("-apple-")
            && links(&args)
            && !args.iter().any(|a| a.starts_with("-fuse-ld"))
        {
            args.splice(
                0..0,
                [
                    "-fuse-ld=lld".to_string(),
                    format!("--ld-path={}", ld.display()),
                ],
            );
        }
        return args;
    }
    let archs: Vec<String> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| *a == "-arch")
        .filter_map(|(i, _)| args.get(i + 1).cloned())
        .collect();
    // With no -arch, Apple's clang builds for the host, an arm64 Mac, or
    // for arm64 when an SDK is named.
    let arch = match (archs.first(), sdk_name) {
        (Some(a), _) => a.clone(),
        (None, Some(_)) => "arm64".to_string(),
        (None, None) => return args,
    };
    let mut os = if sdk_name.is_some_and(|n| n.starts_with("macosx")) {
        "macos"
    } else {
        "ios"
    };
    let mut version = String::new();
    let mut simulator = sdk_name.is_some_and(|n| n.contains("simulator"));
    let mut versioned = None;
    for (i, a) in args.iter().enumerate() {
        for (flag, o, sim) in [
            ("-miphonesimulator-version-min=", "ios", true),
            ("-mios-simulator-version-min=", "ios", true),
            ("-miphoneos-version-min=", "ios", false),
            ("-mios-version-min=", "ios", false),
            ("-mmacosx-version-min=", "macos", false),
            ("-mmacos-version-min=", "macos", false),
        ] {
            if let Some(v) = a.strip_prefix(flag) {
                os = o;
                version = v.to_string();
                simulator = sim;
                versioned = Some(i);
            }
        }
        if a.contains("iPhoneSimulator") && a.contains(".sdk") {
            simulator = true;
        }
    }
    // The version goes in the target; a separate -m*-version-min would clash.
    if let Some(i) = versioned {
        args.remove(i);
    }
    if archs.len() == 1 {
        if let Some(i) = args.iter().position(|a| a == "-arch") {
            args.drain(i..(i + 2).min(args.len()));
        }
    }
    let env = if simulator && os == "ios" {
        "-simulator"
    } else {
        ""
    };
    let mut out = vec![format!("--target={arch}-apple-{os}{version}{env}")];
    if links(&args) {
        // 32-bit ARM links with Apple's ld64, as banane's own link step
        // does: ld64.lld can't. Configure scripts that link a test program
        // with `$(xcrun -find cc) -arch armv7`, such as the one React
        // Native's glog pod runs at `pod install`, need it too.
        let ld64 = crate::arch::Arch::parse(&arch)
            .filter(|a| a.linker() == crate::arch::Linker::AppleLd64)
            .and_then(|_| env::apple_ld64());
        match ld64 {
            Some(ld64) => out.push(format!("-fuse-ld={}", ld64.display())),
            None => {
                out.push("-fuse-ld=lld".into());
                out.push(format!("--ld-path={}", ld.display()));
            }
        }
    }
    out.extend(args);
    out
}

/// Whether a clang command line links, rather than only compiling,
/// preprocessing or printing something.
fn links(args: &[String]) -> bool {
    !args.iter().any(|a| {
        a == "-c"
            || a == "-S"
            || a == "-E"
            || a == "-M"
            || a == "-MM"
            || a == "--version"
            || a == "-v"
    })
}

/// `clang` and `clang++` as `xcrun --find` reports them: banane, under those
/// names, in its developer directory's default toolchain, where Xcode's are.
/// Tools that look clang up with `xcrun --find clang` and then run it
/// themselves (Flutter's native-asset builds, through Dart's
/// native_toolchain_c) get the Apple target and linker defaults that
/// `xcrun clang` adds.
fn clang_shim(name: &str) -> Result<PathBuf> {
    let dir = env::home().join("developer/Toolchains/XcodeDefault.xctoolchain/usr/bin");
    std::fs::create_dir_all(&dir)?;
    let shim = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let exe = env::canonicalize(&std::env::current_exe()?)?;
    if env::canonicalize(&shim).ok().as_deref() != Some(exe.as_path()) {
        let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&exe, &tmp)?;
        #[cfg(not(unix))]
        if std::fs::hard_link(&exe, &tmp).is_err() {
            std::fs::copy(&exe, &tmp)?;
        }
        std::fs::rename(&tmp, &shim)?;
    }
    Ok(shim)
}

/// The shim's entry point: runs the toolchain's clang (or clang++) as
/// `xcrun clang` would.
pub fn clang_main(args: Vec<String>) -> Result<u8> {
    let name = if args
        .first()
        .is_some_and(|a| a.trim_end_matches(".exe").ends_with("++"))
    {
        "clang++"
    } else {
        "clang"
    };
    let mut sub = vec!["xcrun".to_string(), name.to_string()];
    sub.extend(args.into_iter().skip(1));
    main(sub)
}

#[cfg(test)]
mod tests {
    use super::apple_clang_args;
    use std::path::Path;

    fn v(s: &str) -> Vec<String> {
        s.split(' ').map(str::to_string).collect()
    }

    #[test]
    fn adds_the_apple_target() {
        let ld = Path::new("/llvm/bin/ld64.lld");
        assert_eq!(
            apple_clang_args(v("-x c -arch arm64 a.c -dynamiclib -miphonesimulator-version-min=15.0 -o App"), None, ld),
            v("--target=arm64-apple-ios15.0-simulator -fuse-ld=lld --ld-path=/llvm/bin/ld64.lld -x c a.c -dynamiclib -o App")
        );
        assert_eq!(
            apple_clang_args(
                v("-arch arm64 -miphoneos-version-min=13.0 -c a.S -o a.o"),
                None,
                ld
            ),
            v("--target=arm64-apple-ios13.0 -c a.S -o a.o")
        );
        assert_eq!(
            apple_clang_args(
                v("-arch arm64 -isysroot /s/iPhoneSimulator.sdk -c a.c"),
                None,
                ld
            ),
            v("--target=arm64-apple-ios-simulator -isysroot /s/iPhoneSimulator.sdk -c a.c")
        );
        // Already targeted, or no -arch: unchanged.
        assert_eq!(
            apple_clang_args(v("-target x -c a.c"), None, ld),
            v("-target x -c a.c")
        );
        assert_eq!(
            apple_clang_args(v("-target arm64-apple-ios -c a.c"), None, ld),
            v("-target arm64-apple-ios -c a.c")
        );
        // An Apple target that links: ld64.lld, not the host's ld.
        assert_eq!(
            apple_clang_args(v("-shared -target arm64-apple-ios a.o -o a.dylib"), None, ld),
            v("-fuse-ld=lld --ld-path=/llvm/bin/ld64.lld -shared -target arm64-apple-ios a.o -o a.dylib")
        );
        assert_eq!(
            apple_clang_args(v("--target=x86_64-linux-gnu a.o -o a"), None, ld),
            v("--target=x86_64-linux-gnu a.o -o a")
        );
        assert_eq!(apple_clang_args(v("--version"), None, ld), v("--version"));
        // No -arch but an SDK: arm64 for that SDK's platform.
        assert_eq!(
            apple_clang_args(v("-x c - -dynamiclib -o stub"), Some("macosx"), ld),
            v("--target=arm64-apple-macos -fuse-ld=lld --ld-path=/llvm/bin/ld64.lld -x c - -dynamiclib -o stub")
        );
        assert_eq!(
            apple_clang_args(v("-c a.c"), Some("iphonesimulator"), ld),
            v("--target=arm64-apple-ios-simulator -c a.c")
        );
    }
}

/// On macOS, `xcrun` in banane's tool directories is a small bash script
/// that runs banane, not a link to it. Flutter runs `/usr/bin/arch -arm64e
/// xcrun ...` on Apple silicon, and `arch` refuses an executable without an
/// arm64e slice ("Bad CPU type in executable"); banane is built for arm64,
/// while /bin/bash has one. The script passes its own path as argv[0], as
/// a link would, so banane still picks the tool by that name and finds the
/// banane home it is installed in. Elsewhere this returns `None` and
/// callers link the tool as usual.
#[cfg(unix)]
pub fn macos_launcher(exe: &std::path::Path) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    // The executable itself: on macOS current_exe() can be the link banane
    // was run by (`xcodebuild`).
    let exe = env::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let quoted = exe.to_string_lossy().replace('\'', "'\\''");
    Some(format!(
        "#!/bin/bash\n# banane (a script so that `arch -arm64e xcrun` can run it)\nexec -a \"$0\" '{quoted}' \"$@\"\n"
    ))
}

/// Writes `script` to `dest` as an executable, replacing whatever is there
/// with a rename so `dest` is never missing while another banane reads it.
/// A script that is already right is left alone.
#[cfg(unix)]
pub fn write_launcher(script: &str, dest: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::symlink_metadata(dest).is_ok_and(|m| m.file_type().is_file())
        && std::fs::read_to_string(dest).is_ok_and(|s| s == script)
    {
        return Ok(());
    }
    let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("xcrun");
    let tmp = dest.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, script)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

#[cfg(test)]
mod launcher_tests {
    #[test]
    #[cfg(target_os = "macos")]
    fn launcher_quotes_the_executable() {
        // A path that doesn't exist is used as given.
        let s = super::macos_launcher(std::path::Path::new("/a b/it's/banane")).unwrap();
        assert!(s.starts_with("#!/bin/bash\n"));
        assert!(s.ends_with("exec -a \"$0\" '/a b/it'\\''s/banane' \"$@\"\n"));
    }

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn launcher_runs_under_arch_arm64e() {
        // This test binary, like banane, has no arm64e slice, so `arch
        // -arm64e` refuses it; through the launcher it runs (`--list` makes
        // the test harness list its tests).
        let me = std::env::current_exe().unwrap();
        let arch = |p: &std::path::Path| {
            std::process::Command::new("/usr/bin/arch")
                .arg("-arm64e")
                .arg(p)
                .arg("--list")
                .output()
                .unwrap()
                .status
                .success()
        };
        assert!(!arch(&me));
        let dir = std::env::temp_dir().join(format!("banane-launcher-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("xcrun");
        let script = super::macos_launcher(&me).unwrap();
        super::write_launcher(&script, &dest).unwrap();
        super::write_launcher(&script, &dest).unwrap();
        assert!(arch(&dest));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
