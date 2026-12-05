//! `actool`: compiles asset catalogs (`.xcassets`) and Icon Composer icons (`.icon`) into `Assets.car`, plus the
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
    "--widget-background-color",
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
    "--generate-swift-asset-symbol-extensions",
    "--generate-swift-asset-symbol-framework-support",
    "--generate-objc-asset-symbols",
    "--generate-asset-symbol-index",
    "--sticker-pack-identifier-prefix",
    "--stickers-icon-role",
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
        widget_background_color: None,
        target_devices: Vec::new(),
    };
    let mut partial: Option<PathBuf> = None;
    let mut deps: Option<PathBuf> = None;
    let mut swift_symbols: Option<PathBuf> = None;
    let mut objc_symbols: Option<PathBuf> = None;
    let mut symbol_index: Option<PathBuf> = None;
    // actool makes the extensions unless told not to; Swift Build passes
    // `--generate-swift-asset-symbol-extensions NO` when the setting is off.
    let mut symbol_extensions = true;
    let mut symbol_frameworks: Vec<String> = Vec::new();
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
                "--widget-background-color" => o.widget_background_color = Some(v),
                "--target-device" => o.target_devices.push(v),
                "--output-partial-info-plist" => partial = Some(v.into()),
                "--export-dependency-info" => deps = Some(v.into()),
                "--generate-swift-asset-symbols" => swift_symbols = Some(v.into()),
                "--generate-objc-asset-symbols" => objc_symbols = Some(v.into()),
                "--generate-asset-symbol-index" => symbol_index = Some(v.into()),
                "--generate-swift-asset-symbol-extensions" => symbol_extensions = v != "NO",
                "--generate-asset-symbol-framework-support" => symbol_frameworks.push(v),
                _ => {}
            }
        } else {
            o.catalogs.push(a.into());
        }
    }
    // Swift Build generates asset symbols in a step of its own, with no
    // --compile directory.
    let symbols_only =
        o.output_dir.as_os_str().is_empty() && (swift_symbols.is_some() || objc_symbols.is_some());
    if symbols_only {
        o.output_dir = std::env::temp_dir().join(format!("banane-actool-{}", std::process::id()));
    }
    if o.output_dir.as_os_str().is_empty() || o.catalogs.is_empty() {
        bail!("usage: actool <catalog.xcassets>... --compile <output-dir> [--app-icon NAME] [--accent-color NAME] [--target-device iphone|ipad] [--minimum-deployment-target VERSION] [--output-partial-info-plist PATH]");
    }
    let out = compile(&o)?;
    for (path, text) in [
        (
            &swift_symbols,
            crate::actool::swift_symbols(
                &out,
                &crate::actool::SymbolOptions {
                    extensions: symbol_extensions,
                    skip: o.accent_color.iter().cloned().collect(),
                    frameworks: symbol_frameworks,
                    back_deploy: crate::actool::needs_back_deployment(
                        &o.platform,
                        &o.deployment_target,
                    ),
                },
            ),
        ),
        (&objc_symbols, crate::actool::objc_symbols(&out)),
    ] {
        if let Some(p) = path {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(p, text).with_context(|| format!("writing {}", p.display()))?;
        }
    }
    if let Some(p) = &symbol_index {
        // Which asset names the symbols stand for, by kind.
        let names = |v: &Vec<String>| {
            plist::Value::Array(v.iter().cloned().map(plist::Value::from).collect())
        };
        let mut d = plist::Dictionary::new();
        d.insert("colors".into(), names(&out.colors));
        d.insert("images".into(), names(&out.images));
        plist::Value::Dictionary(d).to_file_xml(p)?;
    }
    if symbols_only {
        let _ = std::fs::remove_dir_all(&o.output_dir);
    }
    if let Some(p) = partial {
        plist::Value::Dictionary(out.info_plist.clone()).to_file_xml(&p)?;
    }
    if let Some(p) = deps {
        std::fs::write(
            &p,
            crate::tools::dependency_info(
                concat!("banane-actool-", env!("CARGO_PKG_VERSION")),
                &o.catalogs,
                &out.files,
            ),
        )?;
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
