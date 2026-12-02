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
        // cmd.exe parses its own command line, so it gets ours as it came
        // (Node quotes `cmd /d /s /c "..."` for cmd's rules, not the C
        // runtime's, which splitting and rejoining the arguments would undo).
        cmd.env("ComSpec", &real);
        match raw_tail() {
            Some(tail) => {
                cmd.raw_arg(tail);
            }
            None => {
                for a in args {
                    cmd.raw_arg(a);
                }
            }
        }
    }
    #[cfg(not(windows))]
    cmd.args(args);
    let status = cmd
        .status()
        .with_context(|| format!("running {}", real.display()))?;
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}

/// This process's command line after the program name, as Windows gave it.
#[cfg(windows)]
fn raw_tail() -> Option<std::ffi::OsString> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCommandLineW() -> *const u16;
    }
    // SAFETY: GetCommandLineW returns a NUL-terminated string that lives as
    // long as the process.
    let line: Vec<u16> = unsafe {
        let p = GetCommandLineW();
        if p.is_null() {
            return None;
        }
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        std::slice::from_raw_parts(p, n).to_vec()
    };
    Some(std::ffi::OsString::from_wide(skip_program(&line)))
}

/// Skips the program name (quoted or not) and the blanks after it, as the
/// C runtime does.
#[cfg_attr(not(windows), allow(dead_code))]
fn skip_program(line: &[u16]) -> &[u16] {
    let (quote, space, tab) = (b'"' as u16, b' ' as u16, b'\t' as u16);
    let mut i = 0;
    if line.first() == Some(&quote) {
        i = 1;
        while i < line.len() && line[i] != quote {
            i += 1;
        }
        i += 1;
    } else {
        while i < line.len() && line[i] != space && line[i] != tab {
            i += 1;
        }
    }
    while i < line.len() && (line[i] == space || line[i] == tab) {
        i += 1;
    }
    &line[i.min(line.len())..]
}

#[cfg(test)]
mod tests {
    use super::skip_program;

    fn tail(s: &str) -> String {
        let w: Vec<u16> = s.encode_utf16().collect();
        String::from_utf16(skip_program(&w)).unwrap()
    }

    #[test]
    fn keeps_the_rest_of_the_line_as_given() {
        assert_eq!(
            tail(r#""C:\b c\cmd.exe" /d /s /c ""C:\x y\node.exe" a""#),
            r#"/d /s /c ""C:\x y\node.exe" a""#
        );
        assert_eq!(tail("cmd.exe  /c dir"), "/c dir");
        assert_eq!(tail("cmd.exe"), "");
    }
}
