//! `tar` on Windows: Windows' own bsdtar, with the symbolic links it
//! extracts replaced by copies.
//!
//! React Native and Expo unpack Apple frameworks with `tar`. Git for
//! Windows' GNU tar reads `C:\...` as a remote host, so bsdtar is the one
//! to use, but it makes every link a file link, even one to a directory
//! (`Resources -> Versions/Current/Resources`), and Node then fails to
//! `stat` it (EPERM). After extracting into `-C DIR`, banane replaces each
//! link under DIR with a copy of what it points to, as Windows needs no
//! links for an iOS build. Installed on PATH only on Windows.

use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn main(args: Vec<String>) -> Result<u8> {
    let real = real_tar().ok_or_else(|| anyhow!("tar: Windows' tar.exe was not found"))?;
    let status = Command::new(&real)
        .args(&args[1..])
        .status()
        .with_context(|| format!("running {}", real.display()))?;
    if status.success() && extracts(&args[1..]) {
        if let Some(dir) = target_dir(&args[1..]) {
            replace_links(&dir)?;
        }
    }
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}

fn real_tar() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("SYSTEMROOT"))?;
    let p = Path::new(&root).join("System32").join("tar.exe");
    p.is_file().then_some(p)
}

/// Whether the command extracts: `-x...`, `x...` (old style) or `--extract`.
fn extracts(args: &[String]) -> bool {
    args.iter().enumerate().any(|(i, a)| {
        a == "--extract"
            || (a.starts_with('-') && !a.starts_with("--") && a.contains('x'))
            || (i == 0 && !a.starts_with('-') && a.contains('x'))
    })
}

/// The `-C DIR` / `--directory=DIR` to extract into.
fn target_dir(args: &[String]) -> Option<PathBuf> {
    let mut dir = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "-C" || a == "--directory" {
            dir = it.next().map(PathBuf::from);
        } else if let Some(d) = a.strip_prefix("--directory=") {
            dir = Some(PathBuf::from(d));
        }
    }
    dir
}

/// Replaces every symbolic link under `dir` with a copy of its target.
/// Links can point through other links (`Versions/Current/...`), so this
/// repeats until a pass makes no progress.
pub fn replace_links(dir: &Path) -> Result<()> {
    loop {
        let mut links = Vec::new();
        find_links(dir, &mut links)?;
        if links.is_empty() {
            return Ok(());
        }
        let mut progress = false;
        for link in &links {
            let Ok(target) = std::fs::read_link(link) else {
                continue;
            };
            let target = link.parent().unwrap_or(dir).join(target);
            // Resolvable once no link is left on the way to the target.
            let Ok(meta) = std::fs::metadata(&target) else {
                continue;
            };
            if std::fs::symlink_metadata(&target)?.file_type().is_symlink() {
                continue;
            }
            remove_link(link)?;
            if meta.is_dir() {
                copy_tree(&target, link)?;
            } else {
                std::fs::copy(&target, link)
                    .with_context(|| format!("copying {}", target.display()))?;
            }
            progress = true;
        }
        if !progress {
            // Dangling links: drop them, as nothing can use them.
            for link in &links {
                remove_link(link)?;
            }
            return Ok(());
        }
    }
}

fn find_links(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_symlink() {
            out.push(e.path());
        } else if t.is_dir() {
            find_links(&e.path(), out)?;
        }
    }
    Ok(())
}

fn remove_link(link: &Path) -> Result<()> {
    // A Windows link to a directory is removed as a directory.
    std::fs::remove_file(link)
        .or_else(|_| std::fs::remove_dir(link))
        .with_context(|| format!("removing {}", link.display()))
}

fn copy_tree(src: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let to = dest.join(e.file_name());
        if std::fs::metadata(e.path())?.is_dir() {
            copy_tree(&e.path(), &to)?;
        } else {
            std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn links_become_copies() {
        use std::os::unix::fs::symlink;
        let d = std::env::temp_dir().join(format!("banane-tar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let fw = d.join("hermesvm.framework");
        std::fs::create_dir_all(fw.join("Versions/A/Resources")).unwrap();
        std::fs::write(fw.join("Versions/A/Resources/Info.plist"), "p").unwrap();
        std::fs::write(fw.join("Versions/A/hermesvm"), "bin").unwrap();
        symlink("A", fw.join("Versions/Current")).unwrap();
        symlink("Versions/Current/Resources", fw.join("Resources")).unwrap();
        symlink("Versions/Current/hermesvm", fw.join("hermesvm")).unwrap();
        symlink("nowhere", fw.join("dangling")).unwrap();
        super::replace_links(&d).unwrap();
        assert_eq!(
            std::fs::read_to_string(fw.join("Resources/Info.plist")).unwrap(),
            "p"
        );
        assert_eq!(std::fs::read_to_string(fw.join("hermesvm")).unwrap(), "bin");
        assert!(!std::fs::symlink_metadata(fw.join("Versions/Current"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(std::fs::symlink_metadata(fw.join("dangling")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
