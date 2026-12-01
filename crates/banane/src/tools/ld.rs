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
    let status = Command::new(&ld)
        .args(&out)
        .status()
        .with_context(|| format!("running {}", ld.display()))?;
    Ok(status.code().unwrap_or(1) as u8)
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
