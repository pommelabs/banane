//! `libtool`: Apple's static-library tool, which Swift Build runs to make
//! `.a` files (CocoaPods builds each pod as one). banane forwards to LLVM's
//! `llvm-libtool-darwin`, which takes the same options.

use anyhow::{anyhow, Context, Result};
use std::path::PathBuf;
use std::process::Command;

pub fn main(args: Vec<String>) -> Result<u8> {
    if args.len() == 2 && args[1] == "-V" {
        // Swift Build reads the version from this line, and only accepts
        // the format Apple's cctools print.
        // The format Apple's cctools print, which is the only one Swift
        // Build accepts for Apple platforms; the line must end in the
        // version. banane's own version goes to stderr.
        eprintln!(
            "banane {} libtool, using llvm-libtool-darwin",
            env!("CARGO_PKG_VERSION")
        );
        println!("Apple Inc. version cctools-1010.6");
        return Ok(0);
    }
    let Some(tool) = find() else {
        return static_with_llvm_ar(&args[1..]);
    };
    let status = Command::new(&tool)
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .args(&args[1..])
        .status()
        .with_context(|| format!("running {}", tool.display()))?;
    Ok(status.code().unwrap_or(1) as u8)
}

/// `llvm-libtool-darwin`, next to clang or on PATH.
pub(crate) fn find() -> Option<PathBuf> {
    crate::env::llvm_tool("llvm-libtool-darwin")
}

/// `libtool -static` with `llvm-ar`, for LLVM builds without
/// `llvm-libtool-darwin` (such as LLVM's and Swift's for Windows). Handles
/// the options Swift Build and banane pass: `-o`, `-filelist`, and options
/// that don't change a single-architecture archive.
fn static_with_llvm_ar(args: &[String]) -> Result<u8> {
    let ar = crate::env::llvm_tool("llvm-ar").ok_or_else(|| {
        anyhow!("neither llvm-libtool-darwin nor llvm-ar was found; install LLVM")
    })?;
    let mut out = None;
    let mut inputs: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-static" | "-D" | "-no_warning_for_no_symbols" | "-c" | "-s" | "-a" => {}
            "-o" => out = it.next().cloned(),
            "-filelist" => {
                let f = it.next().ok_or_else(|| anyhow!("-filelist needs a file"))?;
                let list = f.split(',').next().unwrap_or(f);
                let text =
                    std::fs::read_to_string(list).with_context(|| format!("reading {list}"))?;
                inputs.extend(text.lines().filter(|l| !l.is_empty()).map(String::from));
            }
            "-arch_only" | "-syslibroot" | "-dependency_info" => {
                it.next();
            }
            o if o.starts_with("-L") || o.starts_with("-l") || o.starts_with("-framework") => {}
            o if o.starts_with('-') => {
                anyhow::bail!("libtool option {o} is not supported without llvm-libtool-darwin")
            }
            _ => inputs.push(a.clone()),
        }
    }
    let out = out.ok_or_else(|| anyhow!("libtool needs -o"))?;
    let _ = std::fs::remove_file(&out);
    let status = Command::new(&ar)
        .stdin(std::process::Stdio::null())
        .args(["rcsD", "--format=darwin"])
        .arg(&out)
        .args(&inputs)
        .status()
        .with_context(|| format!("running {}", ar.display()))?;
    Ok(status.code().unwrap_or(1) as u8)
}
