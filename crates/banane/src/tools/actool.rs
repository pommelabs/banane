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
    let xml = super::wants_xml(&args);
    if args.iter().any(|a| a == "--version") {
        super::print_version("actool", xml)?;
        return Ok(0);
    }
    if args.iter().any(|a| a == "--print-asset-tag-combinations") {
        // On-demand resource tags aren't supported, so there are no tag
        // combinations. Swift Build asks for these before planning.
        let mut top = plist::Dictionary::new();
        top.insert(
            "com.apple.actool.asset-tag-combinations".into(),
            plist::Value::Array(Vec::new()),
        );
        plist::Value::Dictionary(top).to_writer_xml(std::io::stdout())?;
        println!();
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
        std::fs::write(&p, dependency_info(&o.catalogs, &out.files))?;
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

/// The `--export-dependency-info` file, in ld64's binary dependency-info
/// format: records of one opcode byte and a NUL-terminated string. 0x00 is
/// the tool version, 0x10 an input and 0x40 an output. Xcode and Swift Build
/// read it for incremental builds, and reject an empty file.
fn dependency_info(inputs: &[PathBuf], outputs: &[PathBuf]) -> Vec<u8> {
    let mut d = Vec::new();
    let mut record = |op: u8, s: &str| {
        d.push(op);
        d.extend_from_slice(s.as_bytes());
        d.push(0);
    };
    record(0x00, concat!("banane-actool-", env!("CARGO_PKG_VERSION")));
    for i in inputs {
        record(0x10, &i.to_string_lossy());
    }
    for o in outputs {
        record(0x40, &o.to_string_lossy());
    }
    d
}
