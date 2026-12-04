//! `cp` and `rsync`: the few copies React Native's tooling runs by absolute
//! Unix path (`/bin/cp -R`, `/usr/bin/rsync -a --delete`), for Windows,
//! where those paths don't exist. A copy of banane under the expected name
//! answers them: `\bin\cp.exe` on the build's drive for Node, which resolves
//! `/bin/cp` there, and `rsync.exe` in Git for Windows' `usr\bin` for
//! script phases (React Native's, and Flutter's framework copies). Only
//! what those callers use is supported.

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

/// `rsync -a [--delete] [--exclude=PAT | --filter '- PAT'] SRC/ DEST/`:
/// DEST becomes a copy of SRC's contents. Patterns are plain names; one
/// starting with `/` only matches at the top of SRC, and `*/NAME/*` matches
/// what's inside a NAME directory anywhere. Options that only set output,
/// permissions or name encoding (`-v`, `--chmod`, `-8`) are ignored.
///
/// `rsync -r [--no-relative] --files-from=FILE SRC DEST`, as CocoaPods'
/// "[CP] Copy Pods Resources" phase runs it, copies each path FILE lists
/// (relative to SRC) into DEST: to DEST/PATH, or with `--no-relative` to
/// DEST/<its last component>.
///
/// Links are always copied as what they point to (`-L`, `--copy-links`):
/// Windows has no cheap equivalent to keep them as links.
pub fn rsync(args: Vec<String>) -> Result<u8> {
    let mut delete = false;
    let mut relative = true;
    let mut files_from = None;
    let mut excludes = Vec::new();
    let mut paths = Vec::new();
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--delete" => delete = true,
            "--archive" | "--verbose" | "--quiet" | "--recursive" | "--links" | "--times"
            | "--perms" | "--8-bit-output" | "--copy-links" => {}
            "--no-relative" | "--no-R" => relative = false,
            "--relative" => relative = true,
            o if o.starts_with("--chmod=") => {}
            o if o.starts_with("--files-from=") => files_from = Some(o[13..].to_string()),
            "--files-from" => {
                files_from = Some(
                    it.next()
                        .ok_or_else(|| anyhow!("rsync: --files-from needs a file"))?
                        .clone(),
                )
            }
            o if o.starts_with("--exclude=") => excludes.push(Exclude::new(&o[10..])),
            "--exclude" => excludes.push(Exclude::new(
                it.next()
                    .ok_or_else(|| anyhow!("rsync: --exclude needs a pattern"))?,
            )),
            "--filter" | "-f" => {
                let rule = it
                    .next()
                    .ok_or_else(|| anyhow!("rsync: {a} needs a rule"))?;
                match rule.strip_prefix("- ") {
                    Some(pat) => excludes.push(Exclude::new(pat)),
                    None => bail!("rsync: filter rule {rule:?} is not supported"),
                }
            }
            o if o.starts_with("--") => bail!("rsync: option {o} is not supported"),
            o if o.len() > 1 && o.starts_with('-') => {
                if let Some(c) = o[1..].chars().find(|c| !"avqrltp8goDL".contains(*c)) {
                    bail!("rsync: option -{c} is not supported");
                }
            }
            _ => paths.push(a.clone()),
        }
    }
    let [src, dest] = paths.as_slice() else {
        bail!("rsync: expected SRC DEST");
    };
    if let Some(list) = files_from {
        let text = std::fs::read_to_string(&list).with_context(|| format!("reading {list}"))?;
        for line in text.lines().map(str::trim_end) {
            if line.is_empty() || line.starts_with(['#', ';']) {
                continue;
            }
            let from = listed_path(src, line);
            if excluded(&excludes, &from, true) {
                continue;
            }
            let to = if relative {
                Path::new(dest).join(line.trim_start_matches(['/', '\\']))
            } else {
                Path::new(dest).join(
                    from.file_name()
                        .ok_or_else(|| anyhow!("rsync: bad path {line:?} in {list}"))?,
                )
            };
            if from.is_dir() {
                copy_tree_excluding(&from, &to, &excludes, false)?;
            } else {
                copy_file(&from, &to)?;
            }
        }
        return Ok(0);
    }
    // Without a trailing slash, rsync copies the directory itself into DEST.
    let src_path = Path::new(src.trim_end_matches(['/', '\\']));
    let dest = if src.ends_with(['/', '\\']) || !src_path.is_dir() {
        PathBuf::from(dest)
    } else {
        Path::new(dest).join(src_path.file_name().unwrap_or_default())
    };
    if delete && dest.exists() {
        remove_extra(src_path, &dest, &excludes, true)?;
    }
    if src_path.is_dir() {
        copy_tree_excluding(src_path, &dest, &excludes, true)?;
    } else {
        copy_file(src_path, &dest)?;
    }
    Ok(0)
}

/// A path from a `--files-from` list: relative to SRC. On Windows, script
/// phases run in Git's bash, which lists `/c/dir/file` for `C:\dir\file`
/// and hands a SRC of `/` over as Git's own directory, so a path that starts
/// with a drive written that way is taken as that drive's path.
fn listed_path(src: &str, line: &str) -> PathBuf {
    if cfg!(windows) {
        if let Some(p) = msys_drive_path(line) {
            return p;
        }
    }
    Path::new(src).join(line.trim_start_matches(['/', '\\']))
}

/// `/c/dir/file` as `C:/dir/file`; None for any other path.
fn msys_drive_path(p: &str) -> Option<PathBuf> {
    let b = p.as_bytes();
    let drive = b.get(1).filter(|c| c.is_ascii_alphabetic())?;
    if b[0] != b'/' || !matches!(b.get(2), Some(b'/') | None) {
        return None;
    }
    Some(PathBuf::from(format!(
        "{}:/{}",
        (*drive as char).to_ascii_uppercase(),
        p.get(3..).unwrap_or("")
    )))
}

/// An rsync exclude pattern: a file or directory name.
struct Exclude {
    name: String,
    top_only: bool,
    dir_only: bool,
}

impl Exclude {
    fn new(pat: &str) -> Self {
        // `*/NAME/*`, everything inside a NAME directory anywhere: skipping
        // the directory itself skips it all.
        if let Some(name) = pat
            .strip_prefix("*/")
            .and_then(|p| p.strip_suffix("/*"))
            .filter(|n| !n.contains('/'))
        {
            return Exclude {
                name: name.to_string(),
                top_only: false,
                dir_only: true,
            };
        }
        let top_only = pat.starts_with('/');
        let dir_only = pat.ends_with('/');
        let name = pat
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_string();
        Exclude {
            name,
            top_only,
            dir_only,
        }
    }
}

fn excluded(excludes: &[Exclude], path: &Path, top: bool) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    excludes
        .iter()
        .any(|x| x.name == name && (top || !x.top_only) && (!x.dir_only || path.is_dir()))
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
    copy_tree_excluding(src, dest, &[], true)
}

fn copy_tree_excluding(src: &Path, dest: &Path, excludes: &[Exclude], top: bool) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for e in std::fs::read_dir(src).with_context(|| format!("reading {}", src.display()))? {
        let e = e?;
        let from = e.path();
        if excluded(excludes, &from, top) {
            continue;
        }
        let to = dest.join(e.file_name());
        if from.is_dir() {
            copy_tree_excluding(&from, &to, excludes, false)?;
        } else {
            copy_file(&from, &to)?;
        }
    }
    Ok(())
}

/// Removes what's in `dest` but not in `src`, as `--delete` does. Like
/// rsync, it leaves excluded files alone.
fn remove_extra(src: &Path, dest: &Path, excludes: &[Exclude], top: bool) -> Result<()> {
    if !dest.is_dir() {
        return Ok(());
    }
    for e in std::fs::read_dir(dest)? {
        let e = e?;
        let d = e.path();
        if excluded(excludes, &d, top) {
            continue;
        }
        let s = src.join(e.file_name());
        if !s.exists() || s.is_dir() != d.is_dir() {
            if d.is_dir() {
                std::fs::remove_dir_all(&d)?;
            } else {
                std::fs::remove_file(&d)?;
            }
        } else if d.is_dir() {
            remove_extra(&s, &d, excludes, false)?;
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

    #[test]
    fn rsync_takes_flutters_options() {
        let d = tmp("rsync-flutter");
        std::fs::create_dir_all(d.join("src/App.framework/.DS_Store")).unwrap();
        std::fs::create_dir_all(d.join("src/example")).unwrap();
        std::fs::write(d.join("src/App.framework/App"), "bin").unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        let s = |p: &str| d.join(p).to_string_lossy().into_owned();
        let (fw, out) = (s("src/App.framework"), s("out"));
        let args = ["rsync", "-8", "-av", "--delete", "--filter", "- .DS_Store/"];
        rsync(argv(
            &[&args[..], &["--chmod=Du=rwx,Fu=rw", &fw, &out]].concat(),
        ))
        .unwrap();
        assert!(d.join("out/App.framework/App").is_file());
        assert!(!d.join("out/App.framework/.DS_Store").exists());
        let src = format!("{}/", s("src"));
        rsync(argv(&[
            "rsync",
            "-av",
            "--exclude=/example/",
            &src,
            &s("out2"),
        ]))
        .unwrap();
        assert!(d.join("out2/App.framework/App").is_file());
        assert!(!d.join("out2/example").exists());
        assert!(rsync(argv(&["rsync", "-az", &src, &s("out3")])).is_err());
    }
    #[test]
    fn rsync_takes_cocoapods_resources_options() {
        // Pods-*-resources.sh: rsync -avr --copy-links --no-relative
        //   --exclude '*/.svn/*' --files-from="$RESOURCES_TO_COPY" / DEST
        let d = tmp("rsync-pods");
        std::fs::create_dir_all(d.join("p/A.bundle/.svn")).unwrap();
        std::fs::create_dir_all(d.join("p/A.bundle/sub")).unwrap();
        std::fs::write(d.join("p/A.bundle/sub/f.png"), "png").unwrap();
        std::fs::write(d.join("p/A.bundle/.svn/entries"), "x").unwrap();
        std::fs::create_dir_all(d.join("q")).unwrap();
        std::fs::write(d.join("q/b.storyboardc"), "sb").unwrap();
        let s = |p: &str| d.join(p).to_string_lossy().into_owned();
        let list = d.join("list");
        std::fs::write(
            &list,
            format!("{}\n\n{}\n", s("p/A.bundle"), s("q/b.storyboardc")),
        )
        .unwrap();
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let args = ["rsync", "-avr", "--copy-links", "--no-relative"];
        let files_from = format!("--files-from={}", list.display());
        rsync(argv(
            &[
                &args[..],
                &["--exclude", "*/.svn/*", &files_from, root, &s("out")],
            ]
            .concat(),
        ))
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("out/A.bundle/sub/f.png")).unwrap(),
            "png"
        );
        assert_eq!(
            std::fs::read_to_string(d.join("out/b.storyboardc")).unwrap(),
            "sb"
        );
        assert!(!d.join("out/A.bundle/.svn").exists());
        // Without --no-relative, each path keeps its directories under DEST.
        let rel = d.join("rel");
        std::fs::write(&rel, "q/b.storyboardc\n").unwrap();
        let files_from = format!("--files-from={}", rel.display());
        rsync(argv(&[
            "rsync",
            "-a",
            "-L",
            &files_from,
            &s(""),
            &s("out2"),
        ]))
        .unwrap();
        assert!(d.join("out2/q/b.storyboardc").is_file());
    }

    #[test]
    fn msys_drive_paths() {
        assert_eq!(msys_drive_path("/c/dev/x"), Some(PathBuf::from("C:/dev/x")));
        assert_eq!(msys_drive_path("/d"), Some(PathBuf::from("D:/")));
        assert_eq!(msys_drive_path("/usr/lib"), None);
        assert_eq!(msys_drive_path("c/dev"), None);
        assert_eq!(listed_path("/", "a/b"), Path::new("/").join("a/b"));
    }
}
