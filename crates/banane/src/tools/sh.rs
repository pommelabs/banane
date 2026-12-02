//! `banane-sh`: the shell for Run Script phases on Windows, where a
//! project's `/bin/sh` does not exist. Swift Build runs
//! `<shellPath> -c <script file>`; a POSIX shell would read the Windows
//! path's backslashes as escapes, so banane passes the script to Git for
//! Windows' bash as a file, with forward slashes.

use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn main(args: Vec<String>) -> Result<u8> {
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
