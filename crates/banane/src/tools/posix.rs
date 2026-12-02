//! `cp` and `rsync`: the few copies React Native's tooling runs by absolute
//! Unix path (`/bin/cp -R`, `/usr/bin/rsync -a --delete`), for Windows,
//! where those paths don't exist. A copy of banane under the expected name
//! answers them: `\bin\cp.exe` on the build's drive for Node, which resolves
//! `/bin/cp` there, and `rsync.exe` in Git for Windows' `usr\bin` for
//! script phases. Only what those callers use is supported.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};

/// `cp [-R|-r] [-p] [-f] SRC... DEST`.
pub fn cp(args: Vec<String>) -> Result<u8> {
    let mut recursive = false;
    let mut paths = Vec::new();
    for a in &args[1..] {
        match a.as_str() {
            "-R" | "-r" | "-a" | "-Rp" | "-pR" | "-rp" | "-pr" => recursive = true,
            "-p" | "-f" | "-P" | "-L" => {}
            o if o.starts_with('-') && o.len() > 1 => bail!("cp: option {o} is not supported"),
            _ => paths.push(PathBuf::from(a)),
        }
    }
    let dest = paths
        .pop()
        .ok_or_else(|| anyhow!("cp: missing destination"))?;
    if paths.is_empty() {
        bail!("cp: missing source");
    }
    for src in &paths {
        // Like cp: into DEST when it is an existing directory.
        let target = if dest.is_dir() {
            dest.join(
                src.file_name()
                    .ok_or_else(|| anyhow!("cp: bad source {}", src.display()))?,
            )
        } else {
            dest.clone()
        };
        if src.is_dir() {
            if !recursive {
                bail!("cp: {} is a directory (not copied)", src.display());
            }
            copy_tree(src, &target)?;
        } else {
            copy_file(src, &target)?;
        }
    }
    Ok(0)
}

/// `rsync -a [--delete] SRC/ DEST/`: DEST becomes a copy of SRC's contents.
pub fn rsync(args: Vec<String>) -> Result<u8> {
    let mut delete = false;
    let mut paths = Vec::new();
    for a in &args[1..] {
        match a.as_str() {
            "--delete" => delete = true,
            "-a" | "--archive" | "-v" | "-q" | "-r" | "-l" | "-t" | "-p" => {}
            o if o.starts_with('-') => bail!("rsync: option {o} is not supported"),
            _ => paths.push(a.clone()),
        }
    }
    let [src, dest] = paths.as_slice() else {
        bail!("rsync: expected SRC DEST");
    };
    // Without a trailing slash, rsync copies the directory itself into DEST.
    let src_path = Path::new(src.trim_end_matches(['/', '\\']));
    let dest = if src.ends_with(['/', '\\']) || !src_path.is_dir() {
        PathBuf::from(dest)
    } else {
        Path::new(dest).join(src_path.file_name().unwrap_or_default())
    };
    if delete && dest.exists() {
        remove_extra(src_path, &dest)?;
    }
    if src_path.is_dir() {
        copy_tree(src_path, &dest)?;
    } else {
        copy_file(src_path, &dest)?;
    }
    Ok(0)
}

fn copy_file(src: &Path, dest: &Path) -> Result<()> {
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::copy(src, dest)
        .with_context(|| format!("copying {} to {}", src.display(), dest.display()))?;
    Ok(())
}

/// Copies a directory tree, following symbolic links (Windows has no cheap
/// equivalent to keep them as links).
fn copy_tree(src: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for e in std::fs::read_dir(src).with_context(|| format!("reading {}", src.display()))? {
        let e = e?;
        let from = e.path();
        let to = dest.join(e.file_name());
        if from.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            copy_file(&from, &to)?;
        }
    }
    Ok(())
}

/// Removes what's in `dest` but not in `src`, as `--delete` does.
fn remove_extra(src: &Path, dest: &Path) -> Result<()> {
    if !dest.is_dir() {
        return Ok(());
    }
    for e in std::fs::read_dir(dest)? {
        let e = e?;
        let d = e.path();
        let s = src.join(e.file_name());
        if !s.exists() || s.is_dir() != d.is_dir() {
            if d.is_dir() {
                std::fs::remove_dir_all(&d)?;
            } else {
                std::fs::remove_file(&d)?;
            }
        } else if d.is_dir() {
            remove_extra(&s, &d)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("banane-posix-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn cp_r_into_existing_dir() {
        let d = tmp("cp");
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/b/f"), "x").unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let s = |p: &str| d.join(p).to_string_lossy().into_owned();
        cp(argv(&["cp", "-R", &s("a"), &s("out")])).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("out/a/b/f")).unwrap(), "x");
        cp(argv(&["cp", "-R", &s("a"), &s("new")])).unwrap();
        assert!(d.join("new/b/f").is_file());
    }

    #[test]
    fn rsync_mirrors_with_delete() {
        let d = tmp("rsync");
        std::fs::create_dir_all(d.join("src/sub")).unwrap();
        std::fs::write(d.join("src/sub/f"), "new").unwrap();
        std::fs::create_dir_all(d.join("dst/old")).unwrap();
        std::fs::write(d.join("dst/stale"), "x").unwrap();
        let src = format!("{}/", d.join("src").display());
        let dst = format!("{}/", d.join("dst").display());
        rsync(argv(&["rsync", "-a", "--delete", &src, &dst])).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("dst/sub/f")).unwrap(), "new");
        assert!(!d.join("dst/stale").exists());
        assert!(!d.join("dst/old").exists());
    }
}
