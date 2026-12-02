//! The linker Swift Build runs (as `ld64.lld`, through clang): LLVM's
//! ld64.lld, plus the one thing it can't do yet, `ld -r`.
//!
//! Swift Build links each Swift package target into one relocatable object
//! (`ld -r`), which the app then links. ld64.lld has no `-r`, so banane
//! packs the objects into a static archive under the `.o` name instead, and
//! when an app's link gets such an archive, passes it with `-force_load`.
//! That keeps every object in the link, as a relocatable object would.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn main(args: Vec<String>) -> Result<u8> {
    let rest = &args[1..];
    if rest.iter().any(|a| a == "-r") {
        return relocatable(rest);
    }
    let (ld, lead) = real_linker()?;
    let mut out: Vec<String> = lead;
    let mut force: Vec<String> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if a == "-filelist" && i + 1 < rest.len() {
            let (list, dir) = split_filelist(&rest[i + 1]);
            let mut kept = Vec::new();
            let mut changed = false;
            for f in read_filelist(&list, dir.as_deref())? {
                if is_archive(&f) && f.extension().is_some_and(|e| e == "o") {
                    force.push(f.to_string_lossy().into_owned());
                    changed = true;
                } else {
                    kept.push(f.to_string_lossy().into_owned());
                }
            }
            out.push("-filelist".into());
            if changed {
                let new = PathBuf::from(format!("{}.banane", list.display()));
                std::fs::write(&new, kept.join("\n") + "\n")?;
                out.push(new.to_string_lossy().into_owned());
            } else {
                out.push(rest[i + 1].clone());
            }
            i += 2;
            continue;
        }
        if a.ends_with(".o") && is_archive(Path::new(a)) {
            force.push(a.clone());
        } else {
            out.push(a.clone());
        }
        i += 1;
    }
    for f in force {
        out.push("-force_load".into());
        out.push(f);
    }
    // The compiler runtime Xcode's clang links into every Apple image
    // (libclang_rt.<os>.a). Linux toolchains don't ship one, so banane
    // builds the part code needs from cerise's libSystem: the checks behind
    // `@available` and `#available`.
    if !rest.iter().any(|a| a == "-dylinker" || a == "-preload") {
        if let Some(rt) = compiler_rt(rest)? {
            out.push(rt.to_string_lossy().into_owned());
        }
    }
    let status = Command::new(&ld)
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .args(&out)
        .status()
        .with_context(|| format!("running {}", ld.display()))?;
    Ok(status.code().unwrap_or(1) as u8)
}

/// What `@available(iOS 17, *)` compiles to: a call that asks libSystem
/// whether the running OS is at least that version. Versions pack as
/// major << 16 | minor << 8 | patch, as in Mach-O build version commands.
const COMPILER_RT_C: &str = r#"
typedef unsigned int banane_u32;
struct banane_build_version { banane_u32 platform; banane_u32 version; };
extern _Bool _availability_version_check(banane_u32 count, struct banane_build_version *versions);

int __isPlatformVersionAtLeast(banane_u32 platform, banane_u32 major, banane_u32 minor, banane_u32 patch) {
    struct banane_build_version v = { platform, (major << 16) | ((minor & 0xff) << 8) | (patch & 0xff) };
    return _availability_version_check(1, &v);
}

int __isOSVersionAtLeast(int major, int minor, int patch) {
    return __isPlatformVersionAtLeast(BANANE_PLATFORM, (banane_u32)major, (banane_u32)minor, (banane_u32)patch);
}
"#;

/// The Mach-O platform number for a `-platform_version` name.
fn platform_number(name: &str) -> Option<u32> {
    Some(match name {
        "macos" => 1,
        "ios" => 2,
        "tvos" => 3,
        "watchos" => 4,
        "mac-catalyst" => 6,
        "ios-simulator" => 7,
        "tvos-simulator" => 8,
        "watchos-simulator" => 9,
        "xros" => 11,
        "xros-simulator" => 12,
        _ => return None,
    })
}

/// banane's compiler runtime archive for the link's arch and platform,
/// built once into `BANANE_HOME/compiler-rt`. None when the link names no
/// platform it knows.
fn compiler_rt(args: &[String]) -> Result<Option<PathBuf>> {
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (Some(arch), Some(platform)) = (value("-arch"), value("-platform_version")) else {
        return Ok(None);
    };
    let Some(number) = platform_number(&platform) else {
        return Ok(None);
    };
    let dir = crate::env::home()
        .join("compiler-rt")
        .join(concat!("v", env!("CARGO_PKG_VERSION")))
        .join(format!("{arch}-{platform}"));
    let lib = dir.join("libbanane_rt.a");
    if lib.is_file() {
        return Ok(Some(lib));
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let tc = crate::env::toolchain()?;
    let target = match platform.as_str() {
        "mac-catalyst" => format!("{arch}-apple-ios-macabi"),
        p => format!("{arch}-apple-{p}"),
    };
    let tmp = tempdir_in(&dir)?;
    let src = tmp.join("rt.c");
    let obj = tmp.join("os_version_check.o");
    std::fs::write(&src, COMPILER_RT_C)?;
    let status = Command::new(&tc.clang)
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .args(["-target", &target, "-O2", "-fPIC", "-c"])
        .arg(format!("-DBANANE_PLATFORM={number}"))
        .arg(&src)
        .arg("-o")
        .arg(&obj)
        .status()
        .with_context(|| format!("running {}", tc.clang.display()))?;
    if !status.success() {
        bail!("building banane's compiler runtime for {target} failed");
    }
    let libtool = crate::tools::libtool::find()
        .ok_or_else(|| anyhow!("building banane's compiler runtime needs llvm-libtool-darwin"))?;
    let staged = tmp.join("libbanane_rt.a");
    let status = Command::new(&libtool)
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .arg("-static")
        .arg("-o")
        .arg(&staged)
        .arg(&obj)
        .status()
        .with_context(|| format!("running {}", libtool.display()))?;
    if !status.success() {
        bail!("llvm-libtool-darwin failed on banane's compiler runtime");
    }
    // Rename into place, so parallel links never see half an archive.
    std::fs::rename(&staged, &lib)?;
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(Some(lib))
}

fn tempdir_in(dir: &Path) -> Result<PathBuf> {
    let t = dir.join(format!(".tmp-{}", std::process::id()));
    std::fs::create_dir_all(&t).with_context(|| format!("creating {}", t.display()))?;
    Ok(t)
}

/// `ld -r`: the inputs packed into a static archive at the output path.
fn relocatable(args: &[String]) -> Result<u8> {
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut output = None;
    let mut dep_info = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let next = args.get(i + 1);
        match a {
            "-o" => {
                output = next.cloned();
                i += 2;
                continue;
            }
            "-dependency_info" => {
                dep_info = next.cloned();
                i += 2;
                continue;
            }
            "-filelist" => {
                let (list, dir) =
                    split_filelist(next.ok_or_else(|| anyhow!("-filelist needs a path"))?);
                inputs.extend(read_filelist(&list, dir.as_deref())?);
                i += 2;
                continue;
            }
            _ => {}
        }
        if !a.starts_with('-') && (a.ends_with(".o") || a.ends_with(".a")) && Path::new(a).is_file()
        {
            inputs.push(PathBuf::from(a));
        }
        i += 1;
    }
    let output = output.ok_or_else(|| anyhow!("ld -r: no -o"))?;
    let libtool = crate::tools::libtool::find()
        .ok_or_else(|| anyhow!("ld -r needs llvm-libtool-darwin, which was not found"))?;
    let _ = std::fs::remove_file(&output);
    let status = Command::new(&libtool)
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .arg("-static")
        .arg("-o")
        .arg(&output)
        .args(&inputs)
        .status()
        .with_context(|| format!("running {}", libtool.display()))?;
    if !status.success() {
        bail!("ld -r: llvm-libtool-darwin failed");
    }
    if let Some(d) = dep_info {
        let info = crate::tools::dependency_info(
            concat!("banane-ld-", env!("CARGO_PKG_VERSION")),
            &inputs,
            &[PathBuf::from(&output)],
        );
        std::fs::write(&d, info)?;
    }
    Ok(0)
}

/// `-filelist path[,dir]`.
fn split_filelist(arg: &str) -> (PathBuf, Option<PathBuf>) {
    match arg.split_once(',') {
        Some((p, d)) => (PathBuf::from(p), Some(PathBuf::from(d))),
        None => (PathBuf::from(arg), None),
    }
}

fn read_filelist(list: &Path, dir: Option<&Path>) -> Result<Vec<PathBuf>> {
    let text =
        std::fs::read_to_string(list).with_context(|| format!("reading {}", list.display()))?;
    Ok(text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| match dir {
            Some(d) => d.join(l),
            None => PathBuf::from(l),
        })
        .collect())
}

fn is_archive(p: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 8];
    std::fs::File::open(p)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && &magic == b"!<arch>\n"
}

/// The real ld64.lld: from `BANANE_REAL_LD`, which the engine sets, else
/// the toolchain's.
fn real_linker() -> Result<(PathBuf, Vec<String>)> {
    if let Some(ld) = std::env::var_os("BANANE_REAL_LD").filter(|v| !v.is_empty()) {
        let lead = std::env::var("BANANE_REAL_LD_ARGS")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| s.split('\u{1f}').map(str::to_string).collect())
            .unwrap_or_default();
        return Ok((PathBuf::from(ld), lead));
    }
    let tc = crate::env::toolchain()?;
    let me = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::canonicalize(p).ok());
    if std::fs::canonicalize(&tc.ld.0).ok() == me {
        bail!("BANANE_REAL_LD is not set, and the ld64.lld on PATH is banane itself");
    }
    Ok(tc.ld)
}
