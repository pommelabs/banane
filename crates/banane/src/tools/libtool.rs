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
    let mut dep_info = None;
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
            "-dependency_info" => dep_info = it.next().cloned(),
            "-arch_only" | "-syslibroot" | "-framework" | "-weak_framework" => {
                it.next();
            }
            o if o.starts_with("-L") || o.starts_with("-l") => {}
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
    if status.success() {
        if let Some(path) = dep_info {
            // Swift Build reads this back, so it must exist. ld64's format:
            // records of an opcode byte and a NUL-terminated string.
            let mut d = vec![0x00];
            d.extend_from_slice(b"banane-libtool\0");
            for i in &inputs {
                d.push(0x10);
                d.extend_from_slice(i.as_bytes());
                d.push(0);
            }
            d.push(0x40);
            d.extend_from_slice(out.as_bytes());
            d.push(0);
            std::fs::write(&path, d).with_context(|| format!("writing {path}"))?;
        }
    }
    Ok(status.code().unwrap_or(1) as u8)
}

#[cfg(test)]
mod tests {
    #[test]
    fn llvm_ar_fallback_writes_dependency_info() {
        if crate::env::llvm_tool("llvm-ar").is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("banane-libtool-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let obj = dir.join("a.o");
        std::fs::write(&obj, b"not really an object").unwrap();
        let list = dir.join("list");
        std::fs::write(&list, format!("{}\n", obj.display())).unwrap();
        let out = dir.join("liba.a");
        let dep = dir.join("dep.dat");
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let args: Vec<String> = [
            "-static",
            "-arch_only",
            "arm64",
            "-D",
            "-framework",
            "Foundation",
            "-filelist",
            &s(&list),
            "-dependency_info",
            &s(&dep),
            "-o",
            &s(&out),
        ]
        .iter()
        .map(|a| a.to_string())
        .collect();
        assert_eq!(super::static_with_llvm_ar(&args).unwrap(), 0);
        assert!(out.is_file());
        let d = std::fs::read(&dep).unwrap();
        assert_eq!(d[0], 0);
        assert!(d
            .windows(obj.as_os_str().len())
            .any(|w| w == s(&obj).as_bytes()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
