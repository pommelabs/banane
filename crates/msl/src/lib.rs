//! A Metal Shading Language compiler built on clang.
//!
//! `.metal` source is rewritten into C++ that clang understands (see
//! [`front`]), compiled against banane's own Metal standard library headers
//! (`include/`) to LLVM IR, then turned into AIR: typed-pointer LLVM
//! bitcode with Metal's address spaces, intrinsics and metadata ([`air`],
//! [`typed`], [`bitcode`]). [`metallib`] packs AIR into a `.metallib`.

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
    "metal_stdlib", "simd/simd.h", "metal_math", "metal_common", "metal_geometric", "metal_relational",
    "metal_texture", "metal_atomic", "metal_compute", "metal_graphics", "metal_matrix", "metal_integer",
    "metal_pack", "metal_types", "metal_assert",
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
    /// Keep clang's intermediate files next to this path, for debugging.
    pub keep_temps: Option<PathBuf>,
}

/// The AIR of one source file.
pub struct Compiled {
    /// The module with every entry point.
    pub bitcode: Vec<u8>,
    /// Each entry point with a module of its own, for a metallib.
    pub functions: Vec<metallib::Function>,
}

impl Compiled {
    /// The `.air` file banane writes: the module, then each function's own
    /// module after it (see [`metallib::air_file`]).
    pub fn air_file(&self) -> Vec<u8> {
        metallib::air_file(&self.bitcode, &self.functions)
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
    pp.args(["-E", "-P", "-x", "c++", "-std=c++17", "-nostdinc", "-D__METAL_VERSION__=230", "-D__METAL__=1"]);
    pp.arg("-I").arg(&stubs);
    for d in &opts.include_dirs {
        pp.arg("-I").arg(d);
    }
    for d in &opts.defines {
        pp.arg(format!("-D{d}"));
    }
    pp.arg(source);
    let pre = String::from_utf8(run(&mut pp, "clang -E")?)?;
    let front = front::rewrite(&pre).with_context(|| format!("{}", source.display()))?;
    let tmp = tempdir(&opts.cache)?;
    let cpp = tmp.join("src.cpp");
    let ll = tmp.join("src.ll");
    std::fs::write(&cpp, &front.source)?;
    let mut cc = Command::new(&opts.clang);
    cc.args([
        "-target", "spir64", "-x", "c++", "-std=c++17", "-O2", "-ffast-math", "-fno-builtin",
        "-ffreestanding", "-nostdinc", "-S", "-emit-llvm", "-Wno-c99-extensions", "-fno-exceptions", "-fno-rtti",
        "-D__METAL_VERSION__=230", "-D__METAL__=1",
    ]);
    cc.arg("-I").arg(&inc).args(["-include", "metal_stdlib", "-include", "simd/simd.h"]).arg("-o").arg(&ll).arg(&cpp);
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
    Ok(Compiled { bitcode: out.bitcode, functions })
}

fn tempdir(base: &Path) -> Result<PathBuf> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let d = base.join(format!("tmp-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}
