//! `ditto`: copies files and folders, as macOS's /usr/bin/ditto does.
//!
//! CocoaPods pods that build Swift run a "Copy generated compatibility
//! header" phase that copies the `-Swift.h` header, the module map and the
//! umbrella header with `ditto` (Expo's modules do). Linux and Windows have
//! no `ditto`.
//!
//! Supported: `ditto SRC DST` for a file or a folder, and
//! `ditto SRC... DST_DIR`. A folder's contents are merged into DST (with
//! `--keepParent`, the folder itself is), a file copied onto an existing
//! folder lands inside it, and missing parent folders are created.
//! A source given as a symbolic link is followed; links inside a copied
//! folder are copied as links. The flags that only change what
//! ditto prints or which metadata it keeps (`-V`, `-v`, `--rsrc`,
//! `--noextattr`, ...) are accepted and ignored.
//!
//! `ditto -c -k [--keepParent] SRC ARCHIVE.zip` writes a zip, the usual way
//! to hand a built `.app` to another machine. Executables keep their execute
//! bit in the archive, also when built on Windows, which has none (see
//! [`crate::archive`]). Other archive forms (`-x`, CPIO) are not supported.

use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut paths = Vec::new();
    let mut keep_parent = false;
    let (mut create, mut pkzip) = (false, false);
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--keepParent" => keep_parent = true,
            "-c" => create = true,
            "-k" => pkzip = true,
            "-x" | "-z" | "-j" => bail!("ditto: {a} archives are not supported"),
            // Flags that take a value.
            "--arch" | "--bom" | "--zlibCompressionLevel" => {
                it.next();
            }
            "-V"
            | "-v"
            | "-X"
            | "-h"
            | "--rsrc"
            | "--norsrc"
            | "--extattr"
            | "--noextattr"
            | "--qtn"
            | "--noqtn"
            | "--acl"
            | "--noacl"
            | "--cache"
            | "--nocache"
            | "--sequesterRsrc"
            | "--hfsCompression"
            | "--nohfsCompression"
            | "--preserveHFSCompression"
            | "--nopreserveHFSCompression"
            | "--clone"
            | "--noclone" => {}
            _ if a.starts_with('-') && a.len() > 1 => bail!("ditto: unsupported option {a}"),
            _ => paths.push(PathBuf::from(a)),
        }
    }
    if paths.len() < 2 {
        bail!("usage: ditto [--keepParent] src [... src] dst");
    }
    if create || pkzip {
        if !(create && pkzip) || paths.len() != 2 {
            bail!("usage: ditto -c -k [--keepParent] src archive.zip");
        }
        return archive(&paths[0], &paths[1], keep_parent);
    }
    let dst = paths.pop().unwrap();
    if paths.len() > 1 {
        std::fs::create_dir_all(&dst).with_context(|| format!("creating {}", dst.display()))?;
    }
    for src in &paths {
        copy(src, &dst, keep_parent || paths.len() > 1 && !src.is_dir())?;
    }
    Ok(0)
}

/// `ditto -c -k`: zips the folder (or file) `src` into `dest`.
fn archive(src: &Path, dest: &Path, keep_parent: bool) -> Result<u8> {
    let meta = std::fs::metadata(src)
        .with_context(|| format!("ditto: {}: no such file or directory", src.display()))?;
    let name = src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if meta.is_dir() {
        let prefix = if keep_parent { name.as_str() } else { "" };
        crate::archive::zip_tree(src, prefix, dest)?;
    } else {
        // A single file: archive the folder holding just it.
        let tmp = dest.with_extension("banane-ditto");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp)?;
        std::fs::copy(src, tmp.join(&name))?;
        let r = crate::archive::zip_tree(&tmp, "", dest);
        let _ = std::fs::remove_dir_all(&tmp);
        r?;
    }
    Ok(0)
}

/// Copies `src` to `dst`. With `into`, `src` goes inside the folder `dst`.
fn copy(src: &Path, dst: &Path, into: bool) -> Result<()> {
    // A source named on the command line is followed when it is a link:
    // CocoaPods' Headers/Public files are relative links, and a copy of the
    // link would dangle.
    let meta = std::fs::metadata(src)
        .with_context(|| format!("ditto: {}: no such file or directory", src.display()))?;
    let name = || {
        src.file_name()
            .ok_or_else(|| anyhow!("ditto: {} has no name", src.display()))
    };
    if meta.is_dir() {
        let dst = if into {
            dst.join(name()?)
        } else {
            dst.to_path_buf()
        };
        merge_dir(src, &dst)
    } else {
        let dst = if into || dst.is_dir() {
            dst.join(name()?)
        } else {
            dst.to_path_buf()
        };
        copy_entry(src, &dst, &meta)
    }
}

/// Merges the contents of the folder `src` into the folder `dst`.
fn merge_dir(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst).with_context(|| format!("creating {}", dst.display()))?;
    for entry in std::fs::read_dir(src).with_context(|| format!("reading {}", src.display()))? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&from)?;
        if meta.is_dir() {
            merge_dir(&from, &to)?;
        } else {
            copy_entry(&from, &to, &meta)?;
        }
    }
    Ok(())
}

/// Copies one file or symbolic link, replacing what is at `dst`.
fn copy_entry(src: &Path, dst: &Path, meta: &std::fs::Metadata) -> Result<()> {
    if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    if std::fs::symlink_metadata(dst).is_ok_and(|m| !m.is_dir()) {
        std::fs::remove_file(dst).with_context(|| format!("replacing {}", dst.display()))?;
    }
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(src)?;
        return link(&target, dst).with_context(|| format!("linking {}", dst.display()));
    }
    std::fs::copy(src, dst)
        .with_context(|| format!("copying {} to {}", src.display(), dst.display()))?;
    Ok(())
}

#[cfg(unix)]
fn link(target: &Path, dst: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, dst)
}

#[cfg(windows)]
fn link(target: &Path, dst: &Path) -> std::io::Result<()> {
    // Windows needs no links for an iOS build; copy what the link points to.
    let resolved = dst.parent().unwrap_or(Path::new(".")).join(target);
    std::fs::copy(resolved, dst).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh scratch folder for one test, removed when dropped.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new(name: &str) -> Scratch {
            let d =
                std::env::temp_dir().join(format!("banane-ditto-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Scratch(d)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn run(args: &[&str]) -> Result<u8> {
        let mut v = vec!["ditto".to_string()];
        v.extend(args.iter().map(|s| s.to_string()));
        main(v)
    }

    #[test]
    fn copies_a_file_creating_parents() {
        let t = Scratch::new("file");
        let src = t.path().join("a.h");
        std::fs::write(&src, "x").unwrap();
        let dst = t.path().join("out/Swift Compatibility Header/a.h");
        run(&[src.to_str().unwrap(), dst.to_str().unwrap()]).unwrap();
        assert_eq!(std::fs::read_to_string(dst).unwrap(), "x");
    }

    #[test]
    fn copies_a_file_into_an_existing_folder() {
        let t = Scratch::new("into");
        let src = t.path().join("a.h");
        std::fs::write(&src, "x").unwrap();
        let dir = t.path().join("dir");
        std::fs::create_dir(&dir).unwrap();
        run(&["-V", src.to_str().unwrap(), dir.to_str().unwrap()]).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.h")).unwrap(), "x");
    }

    #[test]
    fn replaces_an_existing_file() {
        let t = Scratch::new("replace");
        let src = t.path().join("a");
        let dst = t.path().join("b");
        std::fs::write(&src, "new").unwrap();
        std::fs::write(&dst, "old").unwrap();
        run(&[src.to_str().unwrap(), dst.to_str().unwrap()]).unwrap();
        assert_eq!(std::fs::read_to_string(dst).unwrap(), "new");
    }

    #[test]
    fn merges_folder_contents_or_keeps_the_parent() {
        let t = Scratch::new("merge");
        let src = t.path().join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/f"), "1").unwrap();
        let dst = t.path().join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("keep"), "2").unwrap();
        run(&[src.to_str().unwrap(), dst.to_str().unwrap()]).unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("sub/f")).unwrap(), "1");
        assert!(dst.join("keep").exists());
        run(&["--keepParent", src.to_str().unwrap(), dst.to_str().unwrap()]).unwrap();
        assert!(dst.join("src/sub/f").exists());
    }

    #[cfg(unix)]
    #[test]
    fn follows_a_linked_source() {
        let t = Scratch::new("link");
        std::fs::create_dir(t.path().join("real")).unwrap();
        std::fs::write(t.path().join("real/m.modulemap"), "module M {}").unwrap();
        std::fs::create_dir(t.path().join("public")).unwrap();
        std::os::unix::fs::symlink("../real/m.modulemap", t.path().join("public/m.modulemap"))
            .unwrap();
        let dst = t.path().join("out/m.modulemap");
        run(&[
            t.path().join("public/m.modulemap").to_str().unwrap(),
            dst.to_str().unwrap(),
        ])
        .unwrap();
        assert!(!std::fs::symlink_metadata(&dst)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(dst).unwrap(), "module M {}");
    }

    #[test]
    fn zips_a_bundle_with_its_parent() {
        let t = Scratch::new("zip");
        let app = t.path().join("App.app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("App"), [0xcf, 0xfa, 0xed, 0xfe]).unwrap();
        let zip_path = t.path().join("App.zip");
        let args = [
            "-c",
            "-k",
            "--sequesterRsrc",
            "--keepParent",
            app.to_str().unwrap(),
            zip_path.to_str().unwrap(),
        ];
        run(&args).unwrap();
        let mut z = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
        assert_eq!(
            z.by_name("App.app/App").unwrap().unix_mode().unwrap() & 0o777,
            0o755
        );
    }

    #[test]
    fn rejects_other_archives() {
        assert!(run(&["-x", "-k", "a.zip", "b"]).is_err());
        assert!(run(&["-c", "a", "b.cpio"]).is_err());
    }
}
