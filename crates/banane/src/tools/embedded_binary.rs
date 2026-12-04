//! `embeddedBinaryValidationUtility`: checks an app extension or watch app
//! embedded in an app, which Swift Build runs as `ValidateEmbeddedBinary`:
//!
//! ```text
//! embeddedBinaryValidationUtility <embedded bundle> -info-plist-path <app Info.plist>
//! ```
//!
//! It applies the rules Apple documents for app extensions: the embedded
//! bundle's identifier must start with the app's identifier and a dot, and
//! its version numbers should match the app's. A mismatched identifier is an
//! error, as in Xcode; mismatched versions are warnings.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut bundle: Option<PathBuf> = None;
    let mut info: Option<PathBuf> = None;
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "-info-plist-path" => info = it.next().map(PathBuf::from),
            // Signing and platform options don't change these checks.
            "-signing-cert" | "-sdk" | "-platform" => {
                it.next();
            }
            _ if a.starts_with('-') => {}
            _ => bundle = Some(PathBuf::from(a)),
        }
    }
    let (Some(bundle), Some(info)) = (bundle, info) else {
        bail!("usage: embeddedBinaryValidationUtility <bundle> -info-plist-path <Info.plist>");
    };
    let app = read(&info)?;
    let embedded = read(&bundle.join("Info.plist"))?;
    let get = |d: &plist::Dictionary, k: &str| {
        d.get(k)
            .and_then(plist::Value::as_string)
            .map(str::to_owned)
    };
    let mut code = 0;
    if let (Some(parent), Some(child)) = (
        get(&app, "CFBundleIdentifier"),
        get(&embedded, "CFBundleIdentifier"),
    ) {
        if !child.starts_with(&format!("{parent}.")) {
            eprintln!(
                "error: Embedded binary's bundle identifier is not prefixed with the parent app's bundle identifier.\n\n\tEmbedded Binary Bundle Identifier:\t{child}\n\tParent App Bundle Identifier:\t{parent}\n"
            );
            code = 1;
        }
    }
    for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
        if let (Some(parent), Some(child)) = (get(&app, key), get(&embedded, key)) {
            if parent != child {
                eprintln!(
                    "warning: The {key} of an app extension ('{child}') must match that of its containing parent app ('{parent}')."
                );
            }
        }
    }
    Ok(code)
}

fn read(path: &Path) -> Result<plist::Dictionary> {
    plist::Value::from_file(path)
        .with_context(|| format!("reading {}", path.display()))?
        .into_dictionary()
        .with_context(|| format!("{} is not a dictionary", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, id: &str) {
        let mut d = plist::Dictionary::new();
        d.insert("CFBundleIdentifier".into(), id.into());
        d.insert("CFBundleVersion".into(), "1".into());
        plist::Value::Dictionary(d).to_file_xml(path).unwrap();
    }

    #[test]
    fn checks_the_bundle_identifier_prefix() {
        let dir = std::env::temp_dir().join(format!("banane-ebv-{}", std::process::id()));
        let appex = dir.join("Share.appex");
        std::fs::create_dir_all(&appex).unwrap();
        write(&dir.join("Info.plist"), "org.example.app");
        let run = || {
            main(vec![
                "embeddedBinaryValidationUtility".into(),
                appex.display().to_string(),
                "-info-plist-path".into(),
                dir.join("Info.plist").display().to_string(),
            ])
            .unwrap()
        };
        write(&appex.join("Info.plist"), "org.example.app.share");
        assert_eq!(run(), 0);
        write(&appex.join("Info.plist"), "org.example.other");
        assert_eq!(run(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
