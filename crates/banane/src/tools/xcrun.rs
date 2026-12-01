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
            "-f" | "--find" => {
                let Some(tool) = args.get(i + 1) else {
                    bail!("--find needs a tool name")
                };
                println!("{}", find_tool(tool)?.display());
                return Ok(0);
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
        eprint!("{USAGE}");
        return Ok(64);
    };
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
    if tool == "clang" || tool == "clang++" || tool == "cc" || tool == "c++" {
        if let Ok(sdk) = env::find_sdk(sdk_name.as_deref()) {
            cmd.env("SDKROOT", &sdk.path);
        }
    }
    let status = cmd.args(&args[i + 1..]).status()?;
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}

/// Finds a tool: banane's own tools, then the toolchain, then PATH.
pub fn find_tool(name: &str) -> Result<PathBuf> {
    if crate::tools::lookup(name).is_some() {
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
