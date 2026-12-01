//! `actool`: compiles asset catalogs (`.xcassets`) into `Assets.car`, plus the
//! loose app icon files and the partial Info.plist that Xcode merges.

use crate::actool::{compile, Options};
use anyhow::{bail, Context, Result};
use build_gaps::{Gap, Kind};
use std::path::PathBuf;

/// Flags that take a value. Anything else starting with `--` is a switch.
const VALUE_FLAGS: &[&str] = &[
    "--compile",
    "--platform",
    "--minimum-deployment-target",
    "--app-icon",
    "--accent-color",
    "--target-device",
    "--output-partial-info-plist",
    "--output-format",
    "--export-dependency-info",
    "--enable-on-demand-resources",
    "--development-region",
    "--product-type",
    "--filter-for-device-model",
    "--filter-for-device-os-version",
    "--filter-for-thinning-device-configuration",
    "--standalone-icon-behavior",
    "--bundle-identifier",
    "--asset-pack-output-specifications",
    "--generate-swift-asset-symbols",
    "--generate-objc-asset-symbols",
    "--generate-asset-symbol-index",
    "--sticker-pack-identifier-prefix",
    "--leaderboard-identifier-prefix",
    "--leaderboard-set-identifier-prefix",
    "--launch-image",
    "--alternate-app-icon",
    "--optimization",
];

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut o = Options {
        catalogs: Vec::new(),
        output_dir: PathBuf::new(),
        platform: "iphoneos".into(),
        deployment_target: "15.0".into(),
        app_icon: None,
        accent_color: None,
        target_devices: Vec::new(),
    };
    let mut partial: Option<PathBuf> = None;
    let mut deps: Option<PathBuf> = None;
    let mut it = args.into_iter().skip(1);
    while let Some(a) = it.next() {
        if a == "--version" {
            println!("{}", version_plist());
            return Ok(0);
        }
        if a.starts_with("--") {
            if !VALUE_FLAGS.contains(&a.as_str()) {
                continue;
            }
            let v = it.next().with_context(|| format!("{a} needs a value"))?;
            match a.as_str() {
                "--compile" => o.output_dir = v.into(),
                "--platform" => o.platform = v,
                "--minimum-deployment-target" => o.deployment_target = v,
                "--app-icon" => o.app_icon = Some(v),
                "--accent-color" => o.accent_color = Some(v),
                "--target-device" => o.target_devices.push(v),
                "--output-partial-info-plist" => partial = Some(v.into()),
                "--export-dependency-info" => deps = Some(v.into()),
                _ => {}
            }
        } else {
            o.catalogs.push(a.into());
        }
    }
    if o.output_dir.as_os_str().is_empty() || o.catalogs.is_empty() {
        bail!("usage: actool <catalog.xcassets>... --compile <output-dir> [--app-icon NAME] [--accent-color NAME] [--target-device iphone|ipad] [--minimum-deployment-target VERSION] [--output-partial-info-plist PATH]");
    }
    let out = compile(&o)?;
    if let Some(p) = partial {
        plist::Value::Dictionary(out.info_plist.clone()).to_file_xml(&p)?;
    }
    if let Some(p) = deps {
        // Xcode reads this for incremental builds; an empty file means
        // "no extra dependencies".
        std::fs::write(&p, [])?;
    }
    for (subject, message) in &out.unsupported {
        let g = Gap::new(
            Kind::UnsupportedFeature,
            "actool",
            "compile-assets",
            "banane:actool",
            subject,
            message,
        );
        eprintln!("error: {message}");
        build_gaps::record(&[g]);
    }
    println!("/* com.apple.actool.compilation-results */");
    for f in &out.files {
        println!("{}", f.display());
    }
    Ok(if out.unsupported.is_empty() { 0 } else { 1 })
}

fn version_plist() -> String {
    format!(
        "/* com.apple.actool.version */\n{{\n    \"bundle-version\" = \"{0}\";\n    \"short-bundle-version\" = \"{0}\";\n}}",
        env!("CARGO_PKG_VERSION")
    )
}
