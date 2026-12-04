//! Zip archives of bundles, as `ditto -c -k` and `xcodebuild -exportArchive`
//! write them.
//!
//! A zip entry carries Unix permissions, and an app's executable must come
//! out of the archive with its execute bit, or the simulator or device
//! refuses to run it. Windows file systems have no execute bit, so a file
//! there counts as executable when its contents say so: a Mach-O image or
//! a script starting with `#!`. On Unix the file's own mode decides, and
//! the same contents check covers a file that lost its bit on the way.

use anyhow::{Context, Result};
use std::io::{Read, Write};
use std::path::Path;

/// Writes the folder `root` to the zip file `dest`. Entry names start with
/// `prefix` (`App.app/...` for `ditto --keepParent`), or are relative to
/// `root` when it is empty.
pub fn zip_tree(root: &Path, prefix: &str, dest: &Path) -> Result<()> {
    let file =
        std::fs::File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut zip = zip::ZipWriter::new(file);
    let mut entries = Vec::new();
    if !prefix.is_empty() {
        entries.push((root.to_path_buf(), true));
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).with_context(|| format!("reading {}", d.display()))? {
            let p = e?.path();
            if p.is_dir() {
                entries.push((p.clone(), true));
                stack.push(p);
            } else {
                entries.push((p, false));
            }
        }
    }
    entries.sort();
    for (p, is_dir) in entries {
        let rel = p.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
        let name = match (prefix.is_empty(), rel.is_empty()) {
            (true, _) => rel,
            (false, true) => prefix.to_string(),
            (false, false) => format!("{prefix}/{rel}"),
        };
        let mode = if is_dir || is_executable(&p) {
            0o755
        } else {
            0o644
        };
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(
                std::fs::metadata(&p)
                    .map(|m| m.len() >= 1 << 32)
                    .unwrap_or(false),
            )
            .unix_permissions(mode);
        if is_dir {
            zip.add_directory(format!("{name}/"), opts)?;
        } else {
            zip.start_file(name, opts)?;
            let data = std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?;
            zip.write_all(&data)?;
        }
    }
    zip.finish()?;
    Ok(())
}

/// Whether `p` should be executable once unpacked.
pub fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0) {
            return true;
        }
    }
    let mut head = [0u8; 4];
    let Ok(mut f) = std::fs::File::open(p) else {
        return false;
    };
    match f.read(&mut head) {
        Ok(n) if n >= 2 && head[..2] == *b"#!" => true,
        Ok(4) => looks_like_mach_o(head),
        _ => false,
    }
}

/// Mach-O images (32- or 64-bit, either byte order) and universal files.
fn looks_like_mach_o(head: [u8; 4]) -> bool {
    matches!(
        u32::from_be_bytes(head),
        0xfeedface | 0xfeedfacf | 0xcefaedfe | 0xcffaedfe | 0xcafebabe | 0xcafebabf
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executables_are_found_by_their_contents() {
        let d = std::env::temp_dir().join(format!("banane-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("App.app")).unwrap();
        std::fs::write(d.join("App.app/App"), [0xcf, 0xfa, 0xed, 0xfe, 7, 0, 0, 1]).unwrap();
        std::fs::write(d.join("App.app/run.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(d.join("App.app/PkgInfo"), "APPL????").unwrap();
        let zip_path = d.join("App.zip");
        zip_tree(&d.join("App.app"), "App.app", &zip_path).unwrap();
        let mut z = zip::ZipArchive::new(std::fs::File::open(&zip_path).unwrap()).unwrap();
        let mode = |z: &mut zip::ZipArchive<std::fs::File>, n: &str| {
            z.by_name(n).unwrap().unix_mode().unwrap() & 0o777
        };
        assert_eq!(mode(&mut z, "App.app/App"), 0o755);
        assert_eq!(mode(&mut z, "App.app/run.sh"), 0o755);
        assert_eq!(mode(&mut z, "App.app/PkgInfo"), 0o644);
        assert!(z.by_name("App.app/").unwrap().is_dir());
        let _ = std::fs::remove_dir_all(&d);
    }
}
