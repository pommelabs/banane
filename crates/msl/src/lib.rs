//! A Metal Shading Language compiler built on clang.
//!
//! `.metal` source is rewritten into C++ that clang understands (see
//! [`front`]), compiled against banane's own Metal standard library headers
//! (`include/`) to LLVM IR, then turned into AIR: typed-pointer LLVM
//! bitcode with Metal's address spaces, intrinsics and metadata ([`air`],
//! [`typed`], [`bitcode`]). [`metallib`] packs AIR into a `.metallib`.

#![allow(
    clippy::needless_range_loop,
    clippy::type_complexity,
    clippy::collapsible_if,
    clippy::collapsible_match,
    clippy::len_without_is_empty,
    clippy::while_let_loop
)]

pub mod air;
pub mod bitcode;
pub mod front;
pub mod ir;
pub mod ll;
pub mod metallib;
pub mod typed;

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

pub use air::Target;

/// The Metal standard library headers, written to disk once per version.
const HEADERS: &[(&str, &str)] = &[
    ("metal_stdlib", include_str!("../include/metal_stdlib")),
    ("simd/simd.h", include_str!("../include/simd/simd.h")),
];

/// Headers that the first pass (`clang -E`, which expands only the user's
/// own includes and macros) sees as empty: the second pass includes the
/// real standard library ahead of the rewritten source.
const STUBS: &[&str] = &[
    "metal_stdlib",
    "simd/simd.h",
    "metal_math",
    "metal_common",
    "metal_geometric",
    "metal_relational",
    "metal_texture",
    "metal_atomic",
    "metal_compute",
    "metal_graphics",
    "metal_matrix",
    "metal_integer",
    "metal_pack",
    "metal_types",
    "metal_assert",
];

fn write_if_changed(p: &Path, text: &str) -> Result<()> {
    if std::fs::read_to_string(p).ok().as_deref() != Some(text) {
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(p, text)?;
    }
    Ok(())
}

/// Writes the headers under `dir` and returns the include directory and
/// the directory of empty stand-ins for the first pass.
pub fn install_headers(dir: &Path) -> Result<(PathBuf, PathBuf)> {
    let root = dir.join(format!("msl-{}", env!("CARGO_PKG_VERSION")));
    let inc = root.join("include");
    let stubs = root.join("stubs");
    for (name, text) in HEADERS {
        write_if_changed(&inc.join(name), text)?;
    }
    for name in STUBS {
        write_if_changed(&stubs.join(name), "")?;
    }
    Ok((inc, stubs))
}

pub struct Options {
    pub clang: PathBuf,
    /// Where the standard library headers are written.
    pub cache: PathBuf,
    pub include_dirs: Vec<PathBuf>,
    pub defines: Vec<String>,
    pub target: Target,
    /// Extra arguments for the first pass, which sees the source as
    /// written: `-MMD -MF`, `-serialize-diagnostics`, `-w` and the like.
    pub preprocess_args: Vec<String>,
    /// Keep clang's intermediate files next to this path, for debugging.
    pub keep_temps: Option<PathBuf>,
}

/// The AIR of one source file.
pub struct Compiled {
    /// The module with every entry point.
    pub bitcode: Vec<u8>,
    /// Each entry point with a module of its own, for a metallib.
    pub functions: Vec<metallib::Function>,
    /// The target it was compiled for, which `metallib` links for when
    /// it isn't given one.
    pub target: Target,
}

impl Compiled {
    /// The `.air` file banane writes: the module, then each function's own
    /// module after it (see [`metallib::air_file`]).
    pub fn air_file(&self) -> anyhow::Result<Vec<u8>> {
        metallib::air_file(&self.bitcode, &self.functions, &self.target)
    }
}

fn run(cmd: &mut Command, what: &str) -> Result<Vec<u8>> {
    let out = cmd.output().with_context(|| format!("running {what}"))?;
    if !out.status.success() {
        bail!("{what} failed:\n{}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(out.stdout)
}

/// Compiles a `.metal` file to AIR bitcode.
pub fn compile_file(source: &Path, opts: &Options) -> Result<Compiled> {
    let (inc, stubs) = install_headers(&opts.cache)?;
    let mut pp = Command::new(&opts.clang);
    pp.args([
        "-E",
        "-x",
        "c++",
        "-std=c++17",
        "-nostdinc",
        "-D__METAL_VERSION__=230",
        "-D__METAL__=1",
    ]);
    pp.arg("-I").arg(&stubs);
    for d in &opts.include_dirs {
        pp.arg("-I").arg(d);
    }
    for d in &opts.defines {
        pp.arg(format!("-D{d}"));
    }
    pp.args(&opts.preprocess_args);
    pp.arg(source);
    let pre = String::from_utf8(run(&mut pp, "clang -E")?)?;
    let front = front::rewrite(&pre).with_context(|| format!("{}", source.display()))?;
    let tmp = tempdir(&opts.cache)?;
    let cpp = tmp.join("src.cpp");
    let ll = tmp.join("src.ll");
    std::fs::write(&cpp, &front.source)?;
    let mut cc = Command::new(&opts.clang);
    cc.args([
        "-target",
        "spir64",
        "-x",
        "c++",
        "-std=c++17",
        "-O2",
        "-ffast-math",
        // Metal has no double: an unsuffixed literal such as 8.0 is a
        // float, so `fract(x * 8.0)` picks the float overload.
        "-Xclang",
        "-cl-single-precision-constant",
        "-Wno-unknown-warning-option",
        "-Wno-nan-infinity-disabled",
        "-fno-builtin",
        "-ffreestanding",
        "-nostdinc",
        "-S",
        "-emit-llvm",
        "-Wno-c99-extensions",
        "-fno-exceptions",
        "-fno-rtti",
        "-D__METAL_VERSION__=230",
        "-D__METAL__=1",
    ]);
    cc.arg("-I")
        .arg(&inc)
        .args(["-include", "metal_stdlib", "-include", "simd/simd.h"])
        .arg("-o")
        .arg(&ll)
        .arg(&cpp);
    run(&mut cc, "clang")?;
    let text = std::fs::read_to_string(&ll)?;
    if let Some(keep) = &opts.keep_temps {
        std::fs::write(keep.with_extension("cpp"), &front.source)?;
        std::fs::write(keep.with_extension("ll"), &text)?;
    }
    let _ = std::fs::remove_dir_all(&tmp);
    let m = ll::parse(&text).context("reading clang's IR")?;
    let name = source.to_string_lossy();
    let out = air::compile(m, &front, &opts.target, &name)?;
    let functions = out
        .entries
        .into_iter()
        .zip(out.modules)
        .map(|(info, module)| metallib::Function { info, module })
        .collect();
    Ok(Compiled {
        bitcode: out.bitcode,
        functions,
        target: opts.target.clone(),
    })
}

fn tempdir(base: &Path) -> Result<PathBuf> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let d = base.join(format!(
        "tmp-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// The AIR target for a `-target` triple such as `air64-apple-ios14.0`,
/// `air64-apple-ios17.0-simulator` or `air64-apple-macosx14.0`. banane
/// writes AIR 2.3 (Metal 2.3), which needs iOS 14 or macOS 11; older
/// deployment targets are raised to those.
pub fn parse_target(triple: &str) -> anyhow::Result<Target> {
    let mut parts = triple.split('-');
    let arch = parts.next().unwrap_or("");
    if !arch.starts_with("air64") {
        bail!("unsupported Metal target {triple} (expected air64-apple-<os><version>)");
    }
    let _vendor = parts.next();
    let os_ver = parts.next().unwrap_or("");
    let simulator = parts.next() == Some("simulator");
    let split = os_ver
        .find(|c: char| c.is_ascii_digit())
        .unwrap_or(os_ver.len());
    let (os, ver) = os_ver.split_at(split);
    let mut v: Vec<u32> = ver.split('.').filter_map(|x| x.parse().ok()).collect();
    v.resize(3, 0);
    let os = match os {
        "ios" | "iphoneos" => "ios",
        "macos" | "macosx" => "macosx",
        "tvos" => "tvos",
        "xros" | "visionos" => "xros",
        "" => bail!("Metal target {triple} names no OS"),
        o => bail!("unsupported Metal target OS {o}"),
    };
    let min = match os {
        "macosx" => [11, 0, 0],
        "xros" => [1, 0, 0],
        _ => [14, 0, 0],
    };
    if v[..] < min[..] {
        v = min.to_vec();
    }
    Ok(Target {
        os: os.into(),
        simulator,
        version: (v[0], v[1], v[2]),
        air: (2, 3),
        language: (2, 3),
    })
}
