//! `ibtool`: compiles storyboards into `.storyboardc` bundles and xibs into
//! `.nib` files.

use crate::ibtool::{as_unsupported, compile_storyboard, compile_xib_file};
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
    if args.iter().any(|a| a == "--version") {
        super::print_version("ibtool", super::wants_xml(&args))?;
        return Ok(0);
    }
    let mut it = args.into_iter().skip(1);
    while let Some(a) = it.next() {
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
        // Linking copies compiled storyboards into the product, keeping a
        // localization directory (`Base.lproj/Main.storyboardc`).
        for i in &inputs {
            let name = i.file_name().context("input without a name")?;
            let lproj = i
                .parent()
                .and_then(|p| p.file_name())
                .filter(|p| p.to_string_lossy().ends_with(".lproj"));
            let to = match lproj {
                Some(l) => dest.join(l).join(name),
                None => dest.join(name),
            };
            crate::tools::xcodebuild::copy_tree(i, &to)?;
        }
        return Ok(0);
    }
    let [input] = inputs.as_slice() else {
        bail!("usage: ibtool --compile <out.storyboardc> <in.storyboard> (or --compilation-directory <dir>)");
    };
    let is_xib = input.extension().and_then(|e| e.to_str()) == Some("xib");
    let out = match (output, compilation_dir) {
        (Some(o), _) => o,
        (None, Some(d)) => d.join(format!(
            "{}.{}",
            input.file_stem().and_then(|s| s.to_str()).unwrap_or("Main"),
            if is_xib { "nib" } else { "storyboardc" }
        )),
        _ => bail!("ibtool needs --compile or --compilation-directory"),
    };
    if !is_xib && input.extension().and_then(|e| e.to_str()) != Some("storyboard") {
        let g = Gap::new(
            Kind::UnsupportedFeature,
            "ibtool",
            "compile-interface",
            "banane:ibtool",
            "interface builder document",
            &format!("compiling {}", input.display()),
        );
        eprintln!(
            "error: {}: only storyboards and xibs are supported by banane yet",
            input.display()
        );
        build_gaps::record(&[g]);
        return Ok(1);
    }
    if let Some(p) = partial {
        plist::Value::Dictionary(plist::Dictionary::new()).to_file_xml(p)?;
    }
    let result = if is_xib {
        compile_xib_file(input, &out, &module)
    } else {
        compile_storyboard(input, &out, &module)
    };
    match result {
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

#[cfg(test)]
mod tests {
    #[test]
    fn link_keeps_the_lproj_directory() {
        let d = std::env::temp_dir().join(format!("banane-ibtool-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let sb = d.join("build/Base.lproj/Main.storyboardc");
        std::fs::create_dir_all(&sb).unwrap();
        std::fs::write(sb.join("Info.plist"), "x").unwrap();
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let app = d.join("Runner.app");
        let args = ["ibtool", "--link", &s(&app), &s(&sb)];
        super::main(args.iter().map(|a| a.to_string()).collect()).unwrap();
        assert!(app.join("Base.lproj/Main.storyboardc/Info.plist").is_file());
    }
}
