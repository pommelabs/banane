//! The binary tools macOS has in /usr/bin (otool, nm, strip, size,
//! install_name_tool, lipo), as LLVM's equivalents. Scripts that come with
//! projects, such as React Native's, run them by their cctools names.

use anyhow::{anyhow, Context, Result};
use std::path::Path;
use std::process::Command;

/// cctools name and the LLVM tool that stands in for it.
pub const NAMES: &[(&str, &str)] = &[
    ("otool", "llvm-otool"),
    ("nm", "llvm-nm"),
    ("strip", "llvm-strip"),
    ("size", "llvm-size"),
    ("install_name_tool", "llvm-install-name-tool"),
    ("lipo", "llvm-lipo"),
];

/// Options of Apple's `strip` that llvm-strip doesn't take and that change
/// nothing in what LLVM's linkers write. Swift Build strips embedded
/// frameworks with `strip -D -S -no_atom_info`; there is no atom info
/// section to remove.
const STRIP_IGNORED: &[&str] = &["-no_atom_info", "-no_code_signature_warning"];

pub fn main(args: Vec<String>) -> Result<u8> {
    let name = args
        .first()
        .and_then(|a| Path::new(a).file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let llvm = NAMES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, l)| *l)
        .ok_or_else(|| anyhow!("{name} is not a tool banane forwards"))?;
    let tool = crate::env::llvm_tool(llvm)
        .or_else(|| by_alias(llvm))
        .ok_or_else(|| anyhow!("{name} needs {llvm} (part of LLVM), which was not found"))?;
    let rest: Vec<&String> = args[1..]
        .iter()
        .filter(|a| !(name == "strip" && STRIP_IGNORED.contains(&a.as_str())))
        .collect();
    if name == "lipo" {
        if let Some(code) = lipo_copy(&tool, &rest)? {
            return Ok(code);
        }
    }
    let out = Command::new(&tool)
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .args(&rest)
        .stdout(std::process::Stdio::inherit())
        .output()
        .with_context(|| format!("running {}", tool.display()))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if name == "strip" && !out.status.success() && stderr.contains("unsupported load command") {
        // Binaries from Xcode 15 and later carry load commands LLVM's
        // objcopy can't rewrite yet (LC_ATOM_INFO). Stripping only makes
        // them smaller, so they are copied as they are.
        if let (Some(input), Some(output)) = (strip_input(&rest), flag_value(&rest, "-o")) {
            eprintln!("warning: {name}: not stripping {input}: {}", stderr.trim());
            if input != output {
                std::fs::copy(input, output)
                    .with_context(|| format!("copying {input} to {output}"))?;
            }
            return Ok(0);
        }
    }
    eprint!("{stderr}");
    Ok(crate::tools::exit_code(out.status))
}

fn flag_value<'a>(args: &[&'a String], flag: &str) -> Option<&'a str> {
    let i = args.iter().position(|a| *a == flag)?;
    args.get(i + 1).map(|s| s.as_str())
}

/// The file a `strip` command line strips: its one operand that isn't an
/// option or an option's value.
fn strip_input<'a>(args: &[&'a String]) -> Option<&'a str> {
    let mut files = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-o" || a == "-s" || a == "-R" {
            i += 2;
            continue;
        }
        if !a.starts_with('-') {
            files.push(a);
        }
        i += 1;
    }
    match files.as_slice() {
        [one] => Some(one),
        _ => None,
    }
}

/// Apple's lipo copies a thin file that already is what was asked for:
/// `lipo in -output out` with no operation, or `-extract`/`-thin` of the
/// file's only architecture. Swift Build copies stub executables that way.
/// llvm-lipo refuses both. Returns None when the command is for llvm-lipo.
fn lipo_copy(tool: &Path, args: &[&String]) -> Result<Option<u8>> {
    let Some(output) = flag_value(args, "-output") else {
        return Ok(None);
    };
    let mut wanted: Vec<&str> = Vec::new();
    let mut inputs: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-output" => i += 1,
            "-extract" | "-thin" => {
                if let Some(a) = args.get(i + 1) {
                    wanted.push(a);
                }
                i += 1;
            }
            a if a.starts_with('-') => return Ok(None),
            a => inputs.push(a),
        }
        i += 1;
    }
    let [input] = inputs.as_slice() else {
        return Ok(None);
    };
    let archs = Command::new(tool)
        .args(["-archs", input])
        .output()
        .with_context(|| format!("running {}", tool.display()))?;
    let have: Vec<String> = String::from_utf8_lossy(&archs.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let thin = archs.status.success() && have.len() == 1;
    if !thin || !wanted.iter().all(|w| have.iter().any(|h| h == w)) {
        return Ok(None);
    }
    std::fs::copy(input, output).with_context(|| format!("copying {input} to {output}"))?;
    Ok(Some(0))
}

/// LLVM tools that are another tool run under a different name. LLVM for
/// Windows ships only the base tools, so banane makes the alias itself.
const ALIASES: &[(&str, &str)] = &[
    ("llvm-otool", "llvm-objdump"),
    ("llvm-strip", "llvm-objcopy"),
    ("llvm-install-name-tool", "llvm-objcopy"),
];

/// A copy of the base tool under the alias's name, which is how LLVM's
/// multi-call tools pick their mode. Kept in banane's home.
fn by_alias(llvm: &str) -> Option<std::path::PathBuf> {
    let (_, base) = ALIASES.iter().find(|(a, _)| *a == llvm)?;
    let base = crate::env::llvm_tool(base)?;
    let dir = crate::env::home().join("llvm-aliases");
    let alias = dir.join(format!("{llvm}{}", std::env::consts::EXE_SUFFIX));
    let fresh = |a: &Path| {
        let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(&base)) else {
            return false;
        };
        x.len() == y.len() && x.modified().ok() >= y.modified().ok()
    };
    if !fresh(&alias) {
        std::fs::create_dir_all(&dir).ok()?;
        let _ = std::fs::remove_file(&alias);
        if std::fs::hard_link(&base, &alias).is_err() {
            std::fs::copy(&base, &alias).ok()?;
        }
    }
    Some(alias)
}
