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
    let tool = find().ok_or_else(|| {
        anyhow!("llvm-libtool-darwin was not found; install LLVM (it comes with lld and clang)")
    })?;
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
