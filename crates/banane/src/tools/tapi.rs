//! `tapi`, the text-based stub tool Xcode ships. Swift Build runs
//! `tapi stubify` to write a `.tbd` for each dynamic framework a target
//! links, so that dependents can link before the framework itself is
//! linked (eager linking). LLVM's `llvm-readtapi --stubify` does the same.

use anyhow::{anyhow, bail, Context, Result};
use std::process::Command;

/// What `tapi --version` prints. Swift Build reads the version in the
/// parentheses.
const VERSION: &str = "Apple TAPI version 16.0.0 (tapi-1600.0.11.8)";

/// `tapi stubify` options that only say where to look for the input's
/// dependencies, which a stub doesn't need.
const SEARCH_FLAGS: &[&str] = &["-isysroot", "-F", "-L"];

pub fn main(args: Vec<String>) -> Result<u8> {
    let rest = &args[1..];
    match rest.first().map(String::as_str) {
        Some("--version") | Some("-v") | Some("-version") => {
            println!("{VERSION}");
            Ok(0)
        }
        Some("stubify") => stubify(&rest[1..]),
        other => bail!("tapi: banane supports only `tapi stubify` (got {other:?})"),
    }
}

fn stubify(args: &[String]) -> Result<u8> {
    let (input, output) = stubify_args(args)?;
    let tool = crate::env::llvm_tool("llvm-readtapi").ok_or_else(|| {
        anyhow!("tapi stubify needs llvm-readtapi (part of LLVM), which was not found")
    })?;
    let status = Command::new(&tool)
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .args(["-stubify", &input, "-o", &output])
        .status()
        .with_context(|| format!("running {}", tool.display()))?;
    Ok(crate::tools::exit_code(status))
}

/// The input library and the `-o` path of a `tapi stubify` command line.
fn stubify_args(args: &[String]) -> Result<(String, String)> {
    let mut input = None;
    let mut output = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-o" {
            output = args.get(i + 1).cloned();
            i += 2;
            continue;
        }
        if SEARCH_FLAGS.contains(&a) {
            i += 2;
            continue;
        }
        if SEARCH_FLAGS.iter().any(|f| a.starts_with(f)) || a.starts_with('-') {
            i += 1;
            continue;
        }
        input = Some(a.to_string());
        i += 1;
    }
    match (input, output) {
        (Some(i), Some(o)) => Ok((i, o)),
        _ => bail!("tapi stubify: expected an input library and -o <output>"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn reads_swift_builds_stubify_command_line() {
        let args = s(&[
            "-isysroot",
            "/sdk",
            "-F/a",
            "-F/b",
            "-L/c",
            "/p/X.framework/X",
            "-o",
            "/t/X.tbd",
        ]);
        assert_eq!(
            stubify_args(&args).unwrap(),
            ("/p/X.framework/X".to_string(), "/t/X.tbd".to_string())
        );
        assert!(stubify_args(&s(&["-o", "/t/X.tbd"])).is_err());
    }

    #[test]
    fn version_is_what_swift_build_parses() {
        assert!(VERSION.starts_with("Apple TAPI version"));
        assert!(VERSION.contains("(tapi-1600.0.11.8)"));
    }
}
