//! `cmd`: stands in for cmd.exe (through `ComSpec`) in Swift Build's
//! environment on Windows. Swift Build touches each app bundle with
//! `cmd /c copy /b <bundle> +,,`, which rewrites every file in the bundle
//! and fails on some of them ("Access is denied"). banane sets the bundle's
//! modification time instead, as `touch -c` does on other systems, and
//! passes anything else on to the real cmd.exe.

use anyhow::{Context, Result};

pub fn main(args: Vec<String>) -> Result<u8> {
    if let [_, c, copy, b, path, plus] = args.as_slice() {
        if c.eq_ignore_ascii_case("/c")
            && copy.eq_ignore_ascii_case("copy")
            && b.eq_ignore_ascii_case("/b")
            && plus == "+,,"
        {
            touch(std::path::Path::new(path))?;
            return Ok(0);
        }
    }
    forward(&args[1..])
}

#[cfg(windows)]
fn touch(path: &std::path::Path) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    if !path.exists() {
        return Ok(());
    }
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    // Lets a directory be opened, which Windows needs to set its times.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let f = std::fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    f.set_modified(std::time::SystemTime::now())
        .with_context(|| format!("touching {}", path.display()))
}

#[cfg(not(windows))]
fn touch(path: &std::path::Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    f.set_modified(std::time::SystemTime::now())
        .with_context(|| format!("touching {}", path.display()))
}

/// Runs the real cmd.exe with the same arguments.
fn forward(args: &[String]) -> Result<u8> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let real = std::path::Path::new(&root).join("System32").join("cmd.exe");
    let mut cmd = std::process::Command::new(&real);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // cmd.exe parses its own command line; pass the arguments as given.
        cmd.env("ComSpec", &real);
        for a in args {
            cmd.raw_arg(a);
        }
    }
    #[cfg(not(windows))]
    cmd.args(args);
    let status = cmd
        .status()
        .with_context(|| format!("running {}", real.display()))?;
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}
