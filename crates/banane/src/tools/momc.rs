//! `momc`: compiles a Core Data model, as Xcode's momc does:
//! `momc [options] <Name>.xcdatamodel <out>`, where `<out>` is the `.mom`
//! file or a directory to write `<Name>.mom` into. banane's compiles Xcode 3
//! models (see `crate::momc`).

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut paths = Vec::new();
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            // Options that name the SDK, deployment target or module
            // change nothing in an Xcode 3 model's output.
            "--sdkroot"
            | "--iphoneos-deployment-target"
            | "--macosx-deployment-target"
            | "--module"
            | "--xcode-version" => {
                it.next();
            }
            "--no-warnings" | "--print-diagnostic-categories" => {}
            _ if a.starts_with("--") && a.contains('=') => {}
            _ if a.starts_with('-') => bail!("momc: unsupported option {a}"),
            _ => paths.push(PathBuf::from(a)),
        }
    }
    let [input, output] = paths.as_slice() else {
        bail!("usage: momc <model>.xcdatamodel <output>");
    };
    let mom = crate::momc::compile_xcdatamodel(input)?;
    let out = if output.is_dir() {
        output.join(mom_name(input))
    } else {
        output.clone()
    };
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out, mom).with_context(|| format!("momc: writing {}", out.display()))?;
    Ok(0)
}

/// `<Name>.mom` for `<Name>.xcdatamodel`.
pub fn mom_name(model: &Path) -> String {
    let stem = model
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("model");
    format!("{stem}.mom")
}
