//! `metal` and `metallib`: compile Metal Shading Language to AIR and link
//! AIR into a `.metallib`, with banane's own compiler (the `msl` crate) on
//! top of clang. They take the command lines Swift Build's Metal compiler
//! and linker specs write:
//!
//! ```text
//! metal -c -target air64-apple-ios14.0 [-I dir] [-D x] [-MMD -MT t -MF dat]
//!       [-serialize-diagnostics dia] [ignored options] in.metal -o out.air
//! metal -target air64-apple-ios14.0 a.air b.air -o default.metallib
//! metallib a.air b.air -o default.metallib
//! ```
//!
//! `metal` without `-c` given `.metal` sources compiles and links them in
//! one go. Options that only tune Apple's optimiser, debug info or
//! indexing are accepted and ignored; see `docs/formats/air.md`.

use anyhow::{anyhow, bail, Context, Result};
use std::path::PathBuf;

#[derive(Default)]
struct Args {
    compile_only: bool,
    target: Option<String>,
    includes: Vec<PathBuf>,
    defines: Vec<String>,
    pp: Vec<String>,
    output: Option<PathBuf>,
    inputs: Vec<PathBuf>,
    min_version: Option<(String, String)>,
}

fn parse(args: &[String]) -> Result<Args> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        let mut value = |name: &str| -> Result<String> {
            it.next()
                .cloned()
                .ok_or_else(|| anyhow!("{name} needs a value"))
        };
        match x.as_str() {
            "-c" => a.compile_only = true,
            "-target" => a.target = Some(value("-target")?),
            "-o" => a.output = Some(PathBuf::from(value("-o")?)),
            "-I" => a.includes.push(value("-I")?.into()),
            "-D" => a.defines.push(value("-D")?),
            "-MMD" | "-MD" => a.pp.push(x.clone()),
            "-MT" | "-MF" | "-MQ" => {
                a.pp.push(x.clone());
                a.pp.push(value(x)?);
            }
            "-serialize-diagnostics" => {
                a.pp.push(x.clone());
                a.pp.push(value(x)?);
            }
            "-w" | "-Werror" => a.pp.push(x.clone()),
            // Search paths and options for Apple's own pipeline: debug
            // info, sources in the library, the module cache, optimisation
            // and math modes (banane always compiles with fast math, as
            // Metal does by default), indexing.
            "-isysroot" | "-F" | "-index-store-path" | "-fmodules-cache-path" | "-x" | "-arch" => {
                value(x)?;
            }
            _ if x.starts_with("-I") => a.includes.push(x[2..].into()),
            _ if x.starts_with("-D") => a.defines.push(x[2..].to_string()),
            _ if x.starts_with("-F")
                || x.starts_with("-std=")
                || x.starts_with("-O")
                || x.starts_with("-g")
                || x.starts_with("-fmetal-")
                || x.starts_with("-fmodules")
                || x.starts_with("-index-")
                || x.starts_with("-W")
                || x.starts_with("-fno-")
                || x.starts_with("-fdiagnostics")
                || x.starts_with("-fcolor")
                || x.starts_with("-fmessage")
                || x.starts_with("-fbuild-session")
                || x.starts_with("-fvalidate")
                || x == "-frecord-sources"
                || x == "-ffast-math"
                || x == "-fpreserve-invariance"
                || x == "-v" => {}
            _ if x.starts_with("-mios-version-min=")
                || x.starts_with("-miphoneos-version-min=") =>
            {
                a.min_version = Some(("ios".into(), x.split('=').nth(1).unwrap().into()));
            }
            _ if x.starts_with("-mios-simulator-version-min=") => {
                a.min_version = Some(("ios-simulator".into(), x.split('=').nth(1).unwrap().into()));
            }
            _ if x.starts_with("-mmacosx-version-min=")
                || x.starts_with("-mmacos-version-min=") =>
            {
                a.min_version = Some(("macosx".into(), x.split('=').nth(1).unwrap().into()));
            }
            _ if x.starts_with("-mtargetos=") => {
                let v = &x["-mtargetos=".len()..];
                let i = v.find(|c: char| c.is_ascii_digit()).unwrap_or(v.len());
                a.min_version = Some((v[..i].into(), v[i..].into()));
            }
            _ if x.starts_with('-') => bail!("unsupported option {x}"),
            _ => a.inputs.push(PathBuf::from(x)),
        }
    }
    Ok(a)
}

fn target(a: &Args) -> Result<msl::Target> {
    let triple = match (&a.target, &a.min_version) {
        (Some(t), _) => t.clone(),
        (None, Some((os, v))) => match os.strip_suffix("-simulator") {
            Some(os) => format!("air64-apple-{os}{v}-simulator"),
            None => format!("air64-apple-{os}{v}"),
        },
        // Linking .air files without a target: the one the first was
        // compiled for, as Apple's metallib does.
        (None, None) => a
            .inputs
            .iter()
            .filter(|p| is_air(p))
            .find_map(|p| std::fs::read(p).ok())
            .and_then(|d| msl::metallib::air_target(&d).ok().flatten())
            .unwrap_or_else(|| "air64-apple-ios14.0".into()),
    };
    msl::parse_target(&triple)
}

fn options(a: &Args, keep: Option<PathBuf>) -> Result<msl::Options> {
    let clang = crate::env::clang()?;
    Ok(msl::Options {
        clang,
        cache: crate::env::home().join("cache").join("metal"),
        include_dirs: a.includes.clone(),
        defines: a.defines.clone(),
        preprocess_args: a.pp.clone(),
        target: target(a)?,
        keep_temps: keep,
    })
}

fn is_air(p: &std::path::Path) -> bool {
    p.extension().and_then(|e| e.to_str()) == Some("air")
}

fn write(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    if let Some(d) = path.parent() {
        if !d.as_os_str().is_empty() {
            std::fs::create_dir_all(d)?;
        }
    }
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

fn link(inputs: &[PathBuf], target: &msl::Target) -> Result<Vec<u8>> {
    let mut functions = Vec::new();
    for p in inputs {
        let d = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
        functions.extend(msl::metallib::read_air(&d).with_context(|| p.display().to_string())?);
    }
    msl::metallib::write(&functions, target)
}

pub fn main(args: Vec<String>) -> Result<u8> {
    let a = parse(&args[1..]).map_err(|e| anyhow!("metal: {e}"))?;
    if a.inputs.is_empty() {
        if args[1..].iter().any(|x| x == "-v" || x == "--version") {
            println!(
                "banane metal {} (AIR 2.3, Metal 2.3)",
                env!("CARGO_PKG_VERSION")
            );
            return Ok(0);
        }
        bail!("metal: no input files");
    }
    let keep = std::env::var_os("BANANE_METAL_KEEP").map(|_| a.output.clone().unwrap_or_default());
    let opts = options(&a, keep)?;
    if a.compile_only {
        let [input] = a.inputs.as_slice() else {
            bail!("metal: -c takes one source file");
        };
        let out = a
            .output
            .clone()
            .unwrap_or_else(|| input.with_extension("air"));
        let c = match msl::compile_file(input, &opts) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{}: error: {e:#}", input.display());
                return Ok(1);
            }
        };
        write(&out, &c.air_file()?)?;
        return Ok(0);
    }
    // Compile any sources, then link everything into a library.
    let mut airs = Vec::new();
    let mut extra = Vec::new();
    for input in &a.inputs {
        if is_air(input) {
            airs.push(input.clone());
        } else {
            match msl::compile_file(input, &opts) {
                Ok(c) => extra.extend(c.functions),
                Err(e) => {
                    eprintln!("{}: error: {e:#}", input.display());
                    return Ok(1);
                }
            }
        }
    }
    let mut functions = extra;
    for p in &airs {
        let d = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
        functions.extend(msl::metallib::read_air(&d).with_context(|| p.display().to_string())?);
    }
    let out = a
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from("default.metallib"));
    write(&out, &msl::metallib::write(&functions, &opts.target)?)?;
    Ok(0)
}

/// `metallib a.air ... -o out.metallib`.
pub fn metallib_main(args: Vec<String>) -> Result<u8> {
    let a = parse(&args[1..]).map_err(|e| anyhow!("metallib: {e}"))?;
    if a.inputs.is_empty() {
        bail!("metallib: no input files");
    }
    let out = a
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from("default.metallib"));
    let t = target(&a)?;
    write(&out, &link(&a.inputs, &t)?)?;
    Ok(0)
}
