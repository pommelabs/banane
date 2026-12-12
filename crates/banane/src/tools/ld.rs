//! The linker Swift Build runs (as `ld64.lld`, through clang): LLVM's
//! ld64.lld, plus the one thing it can't do yet, `ld -r`.
//!
//! Swift Build links each Swift package target into one relocatable object
//! (`ld -r`), which the app then links. ld64.lld has no `-r`, so banane
//! packs the objects into a static archive under the `.o` name instead, and
//! when an app's link gets such an archive (or, for a simulator, a universal
//! file of them), passes it with `-force_load`.
//! That keeps every object in the link, as a relocatable object would.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn main(args: Vec<String>) -> Result<u8> {
    let rest = &args[1..];
    if rest.iter().any(|a| a == "-r") {
        return relocatable(rest);
    }
    let (ld, lead) = match apple_ld64_for(rest)? {
        Some(ld64) => (ld64, Vec::new()),
        None => real_linker()?,
    };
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
        if a == "-o" && i + 1 < rest.len() {
            out.push("-o".into());
            out.push(output_path(&rest[i + 1]));
            i += 2;
            continue;
        }
        if a.ends_with(".o") && is_archive(Path::new(a)) {
            force.push(a.clone());
        } else if is_missing_profile_runtime(a) {
            // clang adds its coverage runtime for -fprofile-instr-generate,
            // and Linux toolchains don't ship the Apple one. It only
            // supplies symbols instrumented objects ask for, so leaving it
            // out changes nothing unless the code was instrumented; then
            // the link reports the missing __llvm_profile symbols.
        } else {
            out.push(a.clone());
        }
        i += 1;
    }
    for f in force {
        out.push("-force_load".into());
        out.push(f);
    }
    if let Some(xcent) = simulator_entitlements(rest) {
        out.extend([
            "-sectcreate".into(),
            "__TEXT".into(),
            "__entitlements".into(),
            xcent.to_string_lossy().into_owned(),
        ]);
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
    let mut run = link(&ld, &out)?;
    // Apple's ld64 also searches the libraries that linked libraries depend
    // on, when they live in a public place such as /usr/lib, and adds any it
    // takes symbols from to the image. That is how a Swift-only target
    // links a static library that holds C++: libswiftCore depends on
    // libc++, so ld64 finds operator delete there. ld64.lld doesn't, and
    // SDK stubs don't list dependencies, so when the link leaves symbols
    // undefined, banane links again with libc++ added and keeps that result
    // if it left fewer undefined. libc++ is linked only when the link
    // needs it, as with ld64.
    if run.code != 0 && !out.iter().any(|a| a == "-lc++") {
        let before = undefined_count(&run.stderr);
        if before > 0 {
            let mut with = out.clone();
            with.push("-lc++".into());
            let again = link(&ld, &with)?;
            if again.code == 0 || undefined_count(&again.stderr) < before {
                run = again;
            }
        }
    }
    use std::io::Write;
    std::io::stdout().write_all(&run.stdout)?;
    std::io::stderr().write_all(&run.stderr)?;
    Ok(run.code)
}

struct Linked {
    code: u8,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn link(ld: &Path, args: &[String]) -> Result<Linked> {
    let out = Command::new(ld)
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .args(args)
        .output()
        .with_context(|| format!("running {}", ld.display()))?;
    Ok(Linked {
        code: out.status.code().unwrap_or(1) as u8,
        stdout: out.stdout,
        stderr: out.stderr,
    })
}

/// How many `undefined symbol` errors ld64.lld reported.
fn undefined_count(stderr: &[u8]) -> usize {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter(|l| l.contains("error: undefined symbol: "))
        .count()
}

/// Whether `arg` is clang's coverage runtime (libclang_rt.profile_<os>.a)
/// and the toolchain doesn't have it.
fn is_missing_profile_runtime(arg: &str) -> bool {
    let p = Path::new(arg);
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("libclang_rt.profile_") && n.ends_with(".a"))
        && !p.exists()
}

/// The `-o` path, with `/` separators on Windows. ld64.lld names the ad hoc
/// signature it writes after the output file, taking what follows the last
/// `/`; with `\` separators the identifier would be the whole Windows path
/// instead of the binary's name. Windows accepts either separator.
fn output_path(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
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
        // The suffix changes with the sources, so cached archives are rebuilt.
        .join(concat!("v", env!("CARGO_PKG_VERSION"), "-2"))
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
    // One member each, so a link pulls in only what it references.
    let sources = [
        ("os_version_check", COMPILER_RT_C),
        ("int128_fp", crate::rt::INT128_FP),
    ];
    let mut objects = Vec::new();
    for (name, text) in sources {
        let src = tmp.join(format!("{name}.c"));
        let obj = tmp.join(format!("{name}.o"));
        std::fs::write(&src, text)?;
        let status = Command::new(&tc.clang)
            // Swift Build on Windows starts tools without a usable stdin.
            .stdin(std::process::Stdio::null())
            // Swift for Windows sets SDKROOT to its Windows SDK.
            .env_remove("SDKROOT")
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
        objects.push(obj.to_string_lossy().into_owned());
    }
    let staged = tmp.join("libbanane_rt.a");
    // banane's libtool, which falls back to llvm-ar without llvm-libtool-darwin.
    let mut libtool = vec![
        "libtool".into(),
        "-static".into(),
        "-o".into(),
        staged.to_string_lossy().into_owned(),
    ];
    libtool.extend(objects);
    let code = crate::tools::libtool::main(libtool)?;
    if code != 0 {
        bail!("libtool failed on banane's compiler runtime");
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
    // libtool falls back to llvm-ar where llvm-libtool-darwin is missing
    // (LLVM for Windows).
    let mut largs = vec![
        "libtool".to_string(),
        "-static".into(),
        "-o".into(),
        output.clone(),
    ];
    largs.extend(inputs.iter().map(|p| p.to_string_lossy().into_owned()));
    if crate::tools::libtool::main(largs)? != 0 {
        bail!("ld -r: libtool failed");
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

/// Whether `p` is a static archive, or a universal file of archives: for a
/// simulator, Swift Build `lipo`s the per-arch objects of a package target
/// (banane's archives) into one file.
fn is_archive(p: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(p) else {
        return false;
    };
    let mut head = [0u8; 8];
    if f.read_exact(&mut head).is_err() {
        return false;
    }
    if &head == b"!<arch>\n" {
        return true;
    }
    // fat_header (big-endian): magic, nfat_arch, then fat_arch entries of
    // cputype, cpusubtype, offset, size, align (offset and size are 64-bit
    // in fat_arch_64). Checks the first slice.
    let magic = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let offset = match magic {
        0xcafe_babe => {
            let mut e = [0u8; 20];
            if f.read_exact(&mut e).is_err() {
                return false;
            }
            u32::from_be_bytes([e[8], e[9], e[10], e[11]]) as u64
        }
        0xcafe_babf => {
            let mut e = [0u8; 32];
            if f.read_exact(&mut e).is_err() {
                return false;
            }
            u64::from_be_bytes([e[8], e[9], e[10], e[11], e[12], e[13], e[14], e[15]])
        }
        _ => return false,
    };
    let mut slice = [0u8; 8];
    f.seek(SeekFrom::Start(offset)).is_ok()
        && f.read_exact(&mut slice).is_ok()
        && &slice == b"!<arch>\n"
}

/// The entitlements to link into this executable, when it's a simulator
/// app's or extension's: `<BANANE_SIMULATOR_ENTITLEMENTS>/<output name>.xcent`
/// (see xcodebuild's `simulator_entitlements`). Libraries and bundles get none.
fn simulator_entitlements(args: &[String]) -> Option<PathBuf> {
    let dir = std::env::var_os("BANANE_SIMULATOR_ENTITLEMENTS").filter(|d| !d.is_empty())?;
    if args.iter().any(|a| a == "-dylib" || a == "-bundle") {
        return None;
    }
    let output = args
        .iter()
        .position(|a| a == "-o")
        .and_then(|i| args.get(i + 1))?;
    let name = Path::new(output).file_name()?.to_str()?;
    let xcent = Path::new(&dir).join(format!("{name}.xcent"));
    xcent.is_file().then_some(xcent)
}

/// Apple's ld64, when the link is for an architecture ld64.lld can't link
/// (32-bit ARM). Swift Build links every architecture through clang with
/// `-fuse-ld=lld`; clang passes ld64-style arguments, which ld64 takes too.
fn apple_ld64_for(args: &[String]) -> Result<Option<PathBuf>> {
    let arch = args
        .iter()
        .position(|a| a == "-arch")
        .and_then(|i| args.get(i + 1))
        .and_then(|a| crate::arch::Arch::parse(a));
    let Some(arch) = arch.filter(|a| a.linker() == crate::arch::Linker::AppleLd64) else {
        return Ok(None);
    };
    match crate::env::apple_ld64() {
        Some(ld64) => Ok(Some(ld64)),
        None => bail!(
            "linking {arch} needs Apple's ld64 (scripts/build-ld64.sh); set BANANE_LD64 to it"
        ),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_undefined_symbols() {
        let err = b"ld64.lld: error: undefined symbol: operator delete(void*)\n>>> referenced by a.o\nld64.lld: error: undefined symbol: _foo\nld64.lld: warning: x\n";
        assert_eq!(undefined_count(err), 2);
        assert_eq!(undefined_count(b""), 0);
    }

    #[test]
    fn skips_only_a_missing_profile_runtime() {
        assert!(is_missing_profile_runtime(
            "/nowhere/lib/clang/21/lib/darwin/libclang_rt.profile_ios.a"
        ));
        assert!(!is_missing_profile_runtime("/nowhere/libfoo.a"));
        let dir = std::env::temp_dir().join(format!("banane-ld-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rt = dir.join("libclang_rt.profile_ios.a");
        std::fs::write(&rt, b"!<arch>\n").unwrap();
        assert!(!is_missing_profile_runtime(rt.to_str().unwrap()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn fat(slice: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(0xcafe_babe_u32.to_be_bytes());
        v.extend(1u32.to_be_bytes());
        v.extend(0x0100_000c_u32.to_be_bytes()); // arm64
        v.extend(0u32.to_be_bytes());
        v.extend(64u32.to_be_bytes()); // offset
        v.extend((slice.len() as u32).to_be_bytes());
        v.extend(6u32.to_be_bytes());
        v.resize(64, 0);
        v.extend(slice);
        v
    }

    #[test]
    fn recognizes_archives_and_universal_archives() {
        let d = std::env::temp_dir().join(format!("banane-ld-archive-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let ar = d.join("a.o");
        std::fs::write(&ar, b"!<arch>\n").unwrap();
        let universal = d.join("u.o");
        std::fs::write(&universal, fat(b"!<arch>\n")).unwrap();
        let object = d.join("o.o");
        std::fs::write(&object, fat(&[0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0])).unwrap();
        assert!(is_archive(&ar));
        assert!(is_archive(&universal));
        assert!(!is_archive(&object));
        let _ = std::fs::remove_dir_all(&d);
    }
}
