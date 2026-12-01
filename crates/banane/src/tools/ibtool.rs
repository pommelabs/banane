//! `ibtool`: compiles storyboards into `.storyboardc` bundles.

use crate::ibtool::{as_unsupported, compile_storyboard};
use anyhow::{bail, Context, Result};
use build_gaps::{Gap, Kind};
use std::path::PathBuf;

const VALUE_FLAGS: &[&str] = &[
    "--compile",
    "--module",
    "--output-partial-info-plist",
    "--target-device",
    "--minimum-deployment-target",
    "--output-format",
    "--compilation-directory",
    "--link",
    "--flatten",
    "--sdk",
];

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut output: Option<PathBuf> = None;
    let mut compilation_dir: Option<PathBuf> = None;
    let mut link: Option<PathBuf> = None;
    let mut partial: Option<PathBuf> = None;
    let mut module = String::new();
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut it = args.into_iter().skip(1);
    while let Some(a) = it.next() {
        if a == "--version" {
            println!("/* com.apple.ibtool.version */\n{{\n    \"bundle-version\" = \"{0}\";\n    \"short-bundle-version\" = \"{0}\";\n}}", env!("CARGO_PKG_VERSION"));
            return Ok(0);
        }
        if a.starts_with("--") {
            if !VALUE_FLAGS.contains(&a.as_str()) {
                continue;
            }
            let v = it.next().with_context(|| format!("{a} needs a value"))?;
            match a.as_str() {
                "--compile" => output = Some(v.into()),
                "--compilation-directory" => compilation_dir = Some(v.into()),
                "--link" => link = Some(v.into()),
                "--module" => module = v,
                "--output-partial-info-plist" => partial = Some(v.into()),
                _ => {}
            }
        } else {
            inputs.push(v_path(a));
        }
    }
    if let Some(dest) = link {
        // Linking copies compiled storyboards into the product.
        for i in &inputs {
            let name = i.file_name().context("input without a name")?;
            crate::tools::xcodebuild::copy_tree(i, &dest.join(name))?;
        }
        return Ok(0);
    }
    let [input] = inputs.as_slice() else {
        bail!("usage: ibtool --compile <out.storyboardc> <in.storyboard> (or --compilation-directory <dir>)");
    };
    let out = match (output, compilation_dir) {
        (Some(o), _) => o,
        (None, Some(d)) => d.join(format!(
            "{}.storyboardc",
            input.file_stem().and_then(|s| s.to_str()).unwrap_or("Main")
        )),
        _ => bail!("ibtool needs --compile or --compilation-directory"),
    };
    if input.extension().and_then(|e| e.to_str()) != Some("storyboard") {
        let g = Gap::new(
            Kind::UnsupportedFeature,
            "ibtool",
            "compile-interface",
            "banane:ibtool",
            "interface builder .xib",
            &format!("compiling {}", input.display()),
        );
        eprintln!(
            "error: {}: only storyboards are supported by banane yet",
            input.display()
        );
        build_gaps::record(&[g]);
        return Ok(1);
    }
    if let Some(p) = partial {
        plist::Value::Dictionary(plist::Dictionary::new()).to_file_xml(p)?;
    }
    match compile_storyboard(input, &out, &module) {
        Ok(()) => {
            println!("/* com.apple.ibtool.document.notices */");
            Ok(0)
        }
        Err(e) => match as_unsupported(&e) {
            Some(u) => {
                let g = Gap::new(
                    Kind::UnsupportedFeature,
                    "ibtool",
                    "compile-interface",
                    "banane:ibtool",
                    &u.0,
                    &u.1,
                );
                eprintln!(
                    "{}: error: {} (not supported by banane yet)",
                    input.display(),
                    u.1
                );
                build_gaps::record(&[g]);
                Ok(1)
            }
            None => Err(e),
        },
    }
}

fn v_path(a: String) -> PathBuf {
    PathBuf::from(a)
}
