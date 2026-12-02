//! `sh`: the shell for Run Script phases on Windows. Swift Build runs every
//! script phase as `/bin/sh -c <script file>`, and llbuild passes that path
//! to CreateProcess as the program: `\bin\sh`, with no `.exe`, on the
//! current drive. A copy of banane there, named `sh`, hands the script to
//! Git for Windows' bash.

use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn main(args: Vec<String>) -> Result<u8> {
    // Debugging: with an `sh.log` next to the executable, log each run.
    let log = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("sh.log")))
        .filter(|l| l.is_file());
    if let Some(l) = &log {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(l) {
            let _ = writeln!(
                f,
                "args={args:?} cwd={:?} real={:?} env={}",
                std::env::current_dir(),
                std::env::var_os("BANANE_REAL_SH"),
                std::env::vars().count()
            );
        }
    }
    let real = std::env::var_os("BANANE_REAL_SH")
        .map(PathBuf::from)
        .or_else(find)
        .ok_or_else(|| anyhow!("Run Script phases need Git for Windows' bash; install Git"))?;
    let mut rest: Vec<String> = args[1..].to_vec();
    if let [c, script, ..] = rest.as_slice() {
        if c == "-c" && Path::new(script).is_file() {
            let script = script.replace('\\', "/");
            rest.remove(0);
            rest[0] = script;
        }
    }
    let status = Command::new(&real)
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .args(&rest)
        .status()
        .with_context(|| format!("running {}", real.display()))?;
    Ok(status.code().unwrap_or(1) as u8)
}

/// Git for Windows' bash, found from git on PATH (not System32's bash,
/// which is WSL's).
pub fn find() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if !dir.join("git.exe").is_file() && !dir.join("git").is_file() {
            continue;
        }
        for root in dir.ancestors().take(3) {
            let bash = root.join("bin").join(crate::engine::exe("bash"));
            if bash.is_file() {
                return Some(bash);
            }
        }
    }
    let default = PathBuf::from(r"C:\Program Files\Git\bin\bash.exe");
    default.is_file().then_some(default)
}
