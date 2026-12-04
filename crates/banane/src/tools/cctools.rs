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
    let status = Command::new(&tool)
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .args(rest)
        .status()
        .with_context(|| format!("running {}", tool.display()))?;
    Ok(crate::tools::exit_code(status))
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
