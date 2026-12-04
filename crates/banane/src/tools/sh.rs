//! `sh`: the shell for Run Script phases on Windows. Swift Build runs every
//! script phase as `/bin/sh -c <script file>`, and llbuild passes that path
//! to CreateProcess as the program: `\bin\sh`, with no `.exe`, on the
//! current drive. A copy of banane there, named `sh`, hands the script to
//! Git for Windows' bash.
//!
//! Build settings reach the script as `C:\...` paths, which Unix scripts
//! can't walk: `dirname` never gets to `/`, so a loop up to the root never
//! ends. They are handed over as `/c/...`, which bash walks, and which it
//! turns back into Windows paths for the native programs it starts.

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
    let mut cmd = Command::new(&real);
    for (k, v) in std::env::vars() {
        if let Some(p) = unix_path(&k, &v) {
            cmd.env(k, p);
        }
    }
    let status = cmd
        // Swift Build on Windows starts tools without a usable stdin.
        .stdin(std::process::Stdio::null())
        .args(&rest)
        .status()
        .with_context(|| format!("running {}", real.display()))?;
    if status.success() {
        fix_module_maps();
    }
    Ok(status.code().unwrap_or(1) as u8)
}

/// The script saw build-setting paths as `/c/...`, and some write them into
/// files that clang reads: CocoaPods' "Copy generated compatibility header"
/// phase appends `header "/c/.../Pod-Swift.h"` to a module map, which clang
/// on Windows can't open. Module maps among the phase's declared outputs get
/// those paths back as `C:/...`.
fn fix_module_maps() {
    let count: usize = std::env::var("SCRIPT_OUTPUT_FILE_COUNT")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    for i in 0..count {
        let Ok(path) = std::env::var(format!("SCRIPT_OUTPUT_FILE_{i}")) else {
            continue;
        };
        if !path.ends_with(".modulemap") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let fixed = windows_quoted_paths(&text);
        if fixed != text {
            let _ = std::fs::write(&path, fixed);
        }
    }
}

/// `"/c/dir/file"` as `"C:/dir/file"` wherever a quoted string starts with a
/// drive written the MSYS way.
fn windows_quoted_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("\"/") {
        out.push_str(&rest[..i + 1]);
        rest = &rest[i + 1..];
        let b = rest.as_bytes();
        if b.len() > 2 && b[1].is_ascii_alphabetic() && b[2] == b'/' {
            out.push((b[1] as char).to_ascii_uppercase());
            out.push(':');
            rest = &rest[2..];
        }
    }
    out.push_str(rest);
    out
}

/// `C:\dir\file` as `/c/dir/file`, for a variable that holds one
/// absolute Windows path and isn't one of Windows' own.
fn unix_path(key: &str, value: &str) -> Option<String> {
    const WINDOWS: &[&str] = &[
        "PATH",
        "TEMP",
        "TMP",
        "HOME",
        "SYSTEMROOT",
        "WINDIR",
        "SYSTEMDRIVE",
        "COMSPEC",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "PROGRAMW6432",
        "PROGRAMDATA",
        "COMMONPROGRAMFILES",
        "COMMONPROGRAMFILES(X86)",
        "COMMONPROGRAMW6432",
        "ALLUSERSPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "USERPROFILE",
        "PUBLIC",
        "HOMEDRIVE",
        "HOMEPATH",
        "DRIVERDATA",
    ];
    let up = key.to_ascii_uppercase();
    if WINDOWS.contains(&up.as_str()) || up.starts_with("BANANE_") {
        return None;
    }
    let b = value.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || !matches!(b[2], b'\\' | b'/') {
        return None;
    }
    // A list of paths (`;`-separated, or a second drive further on) stays.
    let rest = &value[2..];
    if rest.contains(';') || rest.contains(":\\") || rest.contains(":/") {
        return None;
    }
    Some(format!(
        "/{}{}",
        (b[0] as char).to_ascii_lowercase(),
        rest.replace('\\', "/")
    ))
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

#[cfg(test)]
mod tests {
    use super::{unix_path, windows_quoted_paths};

    #[test]
    fn module_map_paths_become_windows_paths() {
        assert_eq!(
            windows_quoted_paths(
                "module P.Swift {\n  header \"/c/dd/P/Swift Compatibility Header/P-Swift.h\"\n}\n"
            ),
            "module P.Swift {\n  header \"C:/dd/P/Swift Compatibility Header/P-Swift.h\"\n}\n"
        );
        assert_eq!(
            windows_quoted_paths("umbrella header \"P-umbrella.h\" \"/usr/x\""),
            "umbrella header \"P-umbrella.h\" \"/usr/x\""
        );
    }

    #[test]
    fn paths_become_unix_paths() {
        assert_eq!(
            unix_path("SRCROOT", r"C:\dev\app\ios").as_deref(),
            Some("/c/dev/app/ios")
        );
        assert_eq!(unix_path("X", r"D:/a b/c").as_deref(), Some("/d/a b/c"));
        assert_eq!(unix_path("SystemRoot", r"C:\Windows"), None);
        assert_eq!(unix_path("HEADER_SEARCH_PATHS", r"C:\a C:\b"), None);
        assert_eq!(unix_path("X", r"C:\a;C:\b"), None);
        assert_eq!(unix_path("ARCHS", "arm64"), None);
        assert_eq!(unix_path("X", "C:"), None);
    }
}
