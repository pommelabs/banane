//! `xcodebuild`: build, archive and export Xcode projects.
//!
//! Supported so far: `-project`/`-workspace`, `-scheme`/`-target`,
//! `-configuration`, `-sdk`, `-derivedDataPath`, `SETTING=value` overrides,
//! the `build`, `clean` and `archive` actions, `-exportArchive`, `-list`,
//! `-showBuildSettings`, `-showsdks` and `-version`, for Objective-C and C
//! application targets, and `-create-xcframework` (in `xcframework.rs`).
//! Anything else is reported as a gap.

use crate::arch::{Arch, Linker};
use crate::diag::{gaps_from_clang, gaps_from_linker, gaps_from_swiftc};
use crate::env::{self, Sdk, Toolchain};
use crate::provisioning::{self, Profile};
use crate::sign::{read_signature, sign, Nested, SignRequest};
use anyhow::{anyhow, bail, Context, Result};
use build_gaps::{Gap, Kind};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use xcodeproj::{expand, settings::split_list, BuildPhase, FileRef, Project, Settings, Target};

const TOOL: &str = "xcodebuild";
const APP_PRODUCT: &str = "com.apple.product-type.application";

#[derive(Debug, Default)]
struct Opts {
    project: Option<PathBuf>,
    workspace: Option<PathBuf>,
    scheme: Option<String>,
    targets: Vec<String>,
    all_targets: bool,
    configuration: Option<String>,
    sdk: Option<String>,
    destination_simulator: Option<bool>,
    derived_data: Option<PathBuf>,
    archive_path: Option<PathBuf>,
    export_archive: bool,
    export_path: Option<PathBuf>,
    export_options: Option<PathBuf>,
    list: bool,
    dump_pif: Option<PathBuf>,
    show_build_settings: bool,
    resolve_packages: bool,
    show_sdks: bool,
    version: bool,
    quiet: bool,
    json: bool,
    /// `-IDEBuildingContinueBuildingAfterErrors=YES`: keep building
    /// independent steps after one fails, as Xcode's setting does.
    continue_after_errors: bool,
    overrides: Vec<(String, String)>,
    actions: Vec<String>,
}

/// Writes a script phase's (or scheme action's) script to `file` and returns
/// the shell it names and the program to run it with.
fn write_script(shell: &str, script: &str, file: &Path) -> Result<(String, String)> {
    // On macOS, /bin/sh is bash, and scripts rely on it (Flutter's
    // xcode_backend.sh uses `set -o pipefail`). Where /bin/sh is another
    // shell, such as dash on Debian and Ubuntu, use bash instead, for the
    // phase and for `/bin/sh` commands in it.
    let (shell, script) = match xcodeproj::shell::bash_for_sh(shell) {
        Some(bash) => (bash.clone(), xcodeproj::shell::sh_to_bash(script, &bash)),
        None => (shell.to_string(), script.to_string()),
    };
    std::fs::write(file, format!("#!{shell}\n{script}"))?;
    // Use the named shell if it exists here, else fall back to sh from PATH.
    let program = if Path::new(&shell).exists() {
        shell.clone()
    } else {
        Path::new(&shell)
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("sh")
            .to_string()
    };
    Ok((shell, program))
}

/// Runs a scheme's pre-action script before a build, as Xcode does: with
/// the build settings of the target it names in its environment, and
/// without failing the build when it fails (Xcode only logs that).
fn run_pre_action(
    script: &xcodeproj::SchemeScript,
    settings: Option<&Settings>,
    tc: &Toolchain,
) -> Result<()> {
    let dir = settings
        .map(|s| PathBuf::from(s.get("OBJROOT")))
        .unwrap_or_else(std::env::temp_dir)
        .join("banane-scheme-actions");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(format!(
        "PreAction-{}.sh",
        script
            .title
            .replace(|c: char| !c.is_ascii_alphanumeric(), "_")
    ));
    let (shell, program) = write_script(&script.shell, &script.script, &file)?;
    println!("Run pre-action {} ({shell})\n", script.title);
    let mut cmd = Command::new(&program);
    cmd.arg(&file);
    if let Some(s) = settings {
        cmd.current_dir(s.get("SRCROOT"));
        for k in s.keys() {
            cmd.env(&k, s.get(&k));
        }
    }
    cmd.env("PATH", crate::engine::script_path(tc)?);
    // On a Mac, /usr/bin/git and the other command-line shims run the tool
    // from DEVELOPER_DIR's Xcode (through its xcrun). banane's DEVELOPER_DIR
    // setting isn't one, so they would fail ("invalid DEVELOPER_DIR path"),
    // or, pointed at banane's developer directory, run banane's xcrun, which
    // finds the shim again. Leave it unset so they use the selected Xcode or
    // command-line tools; banane's own tools come from PATH.
    if cfg!(target_os = "macos") {
        cmd.env_remove("DEVELOPER_DIR");
    }
    match cmd.status() {
        Ok(st) if st.success() => {}
        Ok(st) => eprintln!("warning: pre-action '{}' exited with {st}", script.title),
        Err(e) => eprintln!("warning: running pre-action '{}': {e}", script.title),
    }
    Ok(())
}

/// Where `archive` writes the archive. Like Xcode, `-archivePath` gets
/// `.xcarchive` added when it has another extension or none (Flutter passes
/// `build/ios/archive/Runner` and reads `Runner.xcarchive`).
fn archive_path(o: &Opts, first_target: &str) -> PathBuf {
    match &o.archive_path {
        Some(p) if p.extension().is_some_and(|e| e == "xcarchive") => p.clone(),
        Some(p) => {
            let mut s = p.clone().into_os_string();
            s.push(".xcarchive");
            s.into()
        }
        None => PathBuf::from(format!(
            "{}.xcarchive",
            o.scheme.as_deref().unwrap_or(first_target)
        )),
    }
}

fn parse_args(args: &[String]) -> Result<Opts> {
    let mut o = Opts::default();
    let mut i = 1;
    let next = |i: &mut usize| -> Result<String> {
        *i += 1;
        args.get(*i)
            .cloned()
            .ok_or_else(|| anyhow!("option {} requires an argument", args[*i - 1]))
    };
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-project" => o.project = Some(next(&mut i)?.into()),
            "-workspace" => o.workspace = Some(next(&mut i)?.into()),
            "-scheme" => o.scheme = Some(next(&mut i)?),
            "-target" => o.targets.push(next(&mut i)?),
            "-alltargets" => o.all_targets = true,
            "-configuration" => o.configuration = Some(next(&mut i)?),
            "-sdk" => o.sdk = Some(next(&mut i)?),
            "-arch" => {
                let arch = next(&mut i)?;
                if Arch::parse(&arch).is_none() {
                    let names: Vec<&str> = Arch::ALL.iter().map(|a| a.name()).collect();
                    bail!(
                        "architecture {arch} is not supported; use one of {}",
                        names.join(", ")
                    );
                }
                o.overrides.push(("ARCHS".into(), arch));
            }
            "-destination" => {
                // generic/platform=iOS or generic/platform=iOS Simulator (or a
                // specific simulator) picks the SDK when -sdk is not given.
                let d = next(&mut i)?;
                o.destination_simulator = Some(d.contains("Simulator"));
            }
            "-derivedDataPath" => o.derived_data = Some(next(&mut i)?.into()),
            "-archivePath" => o.archive_path = Some(next(&mut i)?.into()),
            "-exportArchive" => o.export_archive = true,
            "-exportPath" => o.export_path = Some(next(&mut i)?.into()),
            "-exportOptionsPlist" => o.export_options = Some(next(&mut i)?.into()),
            "-list" => o.list = true,
            "-showBuildSettings" => o.show_build_settings = true,
            "-resolvePackageDependencies" => o.resolve_packages = true,
            "-dumpPIF" => o.dump_pif = Some(next(&mut i)?.into()),
            "-showsdks" => o.show_sdks = true,
            "-version" => o.version = true,
            "-quiet" => o.quiet = true,
            // Xcode reads its user defaults from the command line too; this
            // is the one that changes a build.
            _ if a.starts_with("-IDEBuildingContinueBuildingAfterErrors") => {
                let v = match a.split_once('=') {
                    Some((_, v)) => v.to_string(),
                    None => next(&mut i)?,
                };
                o.continue_after_errors =
                    matches!(v.to_ascii_uppercase().as_str(), "YES" | "TRUE" | "1");
            }
            "-json" => o.json = true,
            "-resultBundlePath"
            | "-resultBundleVersion"
            | "-xcconfig"
            | "-toolchain"
            | "-destination-timeout"
            | "-jobs"
            | "-parallelizeTargets"
            | "-testPlan"
            | "-clonedSourcePackagesDirPath"
            | "-packageCachePath" => {
                if a == "-xcconfig" {
                    let p = next(&mut i)?;
                    for (k, v) in xcodeproj::settings::read_xcconfig(Path::new(&p))? {
                        o.overrides.push((k, v));
                    }
                } else if a != "-parallelizeTargets" {
                    i += 1;
                }
            }
            "-allowProvisioningUpdates"
            | "-allowProvisioningDeviceRegistration"
            | "-skipPackagePluginValidation"
            | "-skipPackageSignatureValidation"
            | "-skipMacroValidation"
            | "-hideShellScriptEnvironment"
            | "-verbose"
            | "-skipPackageUpdates"
            | "-disableAutomaticPackageResolution"
            | "-onlyUsePackageVersionsFromResolvedFile" => {}
            "build" | "clean" | "archive" | "analyze" | "test" | "build-for-testing"
            | "install" | "installsrc" => o.actions.push(a.to_string()),
            _ if a.starts_with('-') => bail!("invalid option '{a}'"),
            _ => match a.split_once('=') {
                Some((k, v))
                    if !k.is_empty()
                        && k.chars().all(|c| {
                            c.is_ascii_alphanumeric()
                                || c == '_'
                                || c == '['
                                || c == ']'
                                || c == '='
                                || c == '*'
                        }) =>
                {
                    o.overrides.push((k.to_string(), v.to_string()))
                }
                _ => bail!("unknown action or argument '{a}'"),
            },
        }
        i += 1;
    }
    Ok(o)
}

pub fn main(args: Vec<String>) -> Result<u8> {
    if args.iter().skip(1).any(|a| a == "-create-xcframework") {
        return super::xcframework::main(&args);
    }
    let o = parse_args(&args)?;
    if o.version {
        let sdk_version = env::find_sdk(o.sdk.as_deref())
            .map(|s| s.version)
            .unwrap_or_else(|_| "26.0".into());
        println!(
            "Xcode {sdk_version}\nBuild version banane-{}",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(0);
    }
    if o.show_sdks {
        println!("iOS SDKs:");
        for s in env::installed_sdks() {
            println!("\t{:<24}\t-sdk {}", s.display_name, s.canonical_name);
        }
        return Ok(0);
    }
    if o.export_archive {
        return export_archive(&o);
    }

    if o.project.is_none()
        && o.workspace.is_none()
        && xcodeproj::find_project_in(Path::new(".")).is_err()
        && Path::new("Package.swift").is_file()
    {
        return build_package(&o);
    }

    let project = open_project(&o)?;
    if let Some(out) = &o.dump_pif {
        // Swift Build runs `xcodebuild -dumpPIF PATH -project P` to read an
        // .xcodeproj, so this is how it reaches banane's converter.
        let pif = project.to_pif()?;
        std::fs::write(out, serde_json::to_vec_pretty(&pif)?)
            .with_context(|| format!("writing {}", out.display()))?;
        return Ok(0);
    }
    if o.list {
        return list(&project, o.json);
    }

    let scheme = match &o.scheme {
        Some(name) => Some(xcodeproj::find_scheme(&project, name)?),
        None => None,
    };
    // The action that picks a scheme's targets: archive and test build
    // their own entries.
    let scheme_action = ["archive", "test", "build-for-testing"]
        .into_iter()
        .find(|a| o.actions.iter().any(|x| x == a))
        .unwrap_or("build");
    let target_names: Vec<String> = if let Some(s) = &scheme {
        s.targets_for(&project, scheme_action)
    } else if o.all_targets {
        project.targets()?.into_iter().map(|t| t.name).collect()
    } else if !o.targets.is_empty() {
        o.targets.clone()
    } else {
        project
            .targets()?
            .into_iter()
            .next()
            .map(|t| vec![t.name])
            .unwrap_or_default()
    };
    if target_names.is_empty() {
        bail!("no targets to build");
    }
    let actions = if o.actions.is_empty() {
        vec!["build".to_string()]
    } else {
        o.actions.clone()
    };
    let archiving = actions.iter().any(|a| a == "archive");
    let configuration = o
        .configuration
        .clone()
        .or_else(|| {
            scheme.as_ref().and_then(|s| {
                if archiving {
                    s.archive_configuration.clone()
                } else {
                    s.launch_configuration.clone()
                }
            })
        })
        .map(Ok)
        .unwrap_or_else(|| {
            if archiving {
                Ok("Release".to_string())
            } else {
                project.default_configuration()
            }
        })?;

    let sdk_name = o.sdk.clone().or_else(|| {
        o.destination_simulator.map(|sim| {
            if sim {
                "iphonesimulator".into()
            } else {
                "iphoneos".into()
            }
        })
    });
    let sdk = env::find_sdk(sdk_name.as_deref())?;

    if o.show_build_settings {
        for name in &target_names {
            let target = project.target(name)?;
            let s = settings_for(
                &project,
                &target,
                &configuration,
                &sdk,
                &o,
                actions.first().map(String::as_str).unwrap_or("build"),
            )?;
            if o.json {
                let map: serde_json::Map<String, serde_json::Value> = s
                    .keys()
                    .into_iter()
                    .map(|k| (k.clone(), serde_json::Value::String(s.get(&k))))
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!([{"action": "build", "target": name, "buildSettings": map}])
                    )?
                );
            } else {
                println!(
                    "Build settings for action {} and target {name}:",
                    actions.first().map(String::as_str).unwrap_or("build")
                );
                for k in s.keys() {
                    println!("    {k} = {}", s.get(&k));
                }
                println!();
            }
        }
        return Ok(0);
    }

    // As Xcode does before a build (fastlane's gym runs it first): fetch the
    // workspace's Swift packages and write Package.resolved.
    if o.resolve_packages {
        let (ws_path, _, others) = workspace_of(&o, &project)?;
        let mut projects: Vec<&Project> = vec![&project];
        projects.extend(others.iter().filter(|p| p.path != project.path));
        let any = projects
            .iter()
            .any(|p| p.package_references().is_ok_and(|r| !r.is_empty()));
        if any {
            let tc = env::toolchain()?;
            let derived = o.derived_data.clone().map(|d| abs(&d)).unwrap_or_else(|| {
                let first = project.target(&target_names[0]).ok();
                first
                    .and_then(|t| {
                        settings_for(&project, &t, &configuration, &sdk, &o, "build").ok()
                    })
                    .map(|s| PathBuf::from(s.get("OBJROOT")).join("SwiftBuild"))
                    .unwrap_or_else(|| PathBuf::from("build/SwiftBuild"))
            });
            crate::spm::resolve(
                &projects,
                &ws_path.join("xcshareddata/swiftpm/Package.resolved"),
                &derived.join("SourcePackages"),
                &tc,
                o.quiet,
            )?;
        }
        println!("Resolved source packages:");
        return Ok(0);
    }

    let tc = env::toolchain()?;
    // The scheme's pre-actions, once, before the build.
    if let Some(scheme) = &scheme {
        let action = if archiving { "archive" } else { "build" };
        let mut scripts = Vec::new();
        if actions.iter().any(|a| a == "build" || a == "archive") {
            scripts.extend(scheme.build_pre_actions.iter());
        }
        if archiving {
            scripts.extend(scheme.archive_pre_actions.iter());
        }
        for script in scripts {
            let settings = match &script.settings_from {
                Some(name) => Some(settings_for(
                    &project,
                    &project.target(name)?,
                    &configuration,
                    &sdk,
                    &o,
                    action,
                )?),
                None => None,
            };
            run_pre_action(script, settings.as_ref(), &tc)?;
        }
    }

    let mut gaps: Vec<Gap> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut code = 0u8;
    for action in &actions {
        match action.as_str() {
            "clean" => {
                for name in &target_names {
                    let target = project.target(name)?;
                    let s = settings_for(&project, &target, &configuration, &sdk, &o, "clean")?;
                    for d in [
                        s.get("TARGET_TEMP_DIR"),
                        format!(
                            "{}/{}",
                            s.get("CONFIGURATION_BUILD_DIR"),
                            s.get("WRAPPER_NAME")
                        ),
                    ] {
                        let _ = std::fs::remove_dir_all(d);
                    }
                }
                println!("** CLEAN SUCCEEDED **\n");
            }
            "build" | "archive"
                if crate::engine::swift_build_dir().is_some()
                    && !target_names.iter().any(|n| {
                        project
                            .target(n)
                            .and_then(|t| {
                                settings_for(&project, &t, &configuration, &sdk, &o, action)
                            })
                            .is_ok_and(|s| needs_own_steps(&s))
                    }) =>
            {
                // Swift Build, also for armv6 and armv7 from iOS 6 (see
                // needs_own_steps).
                let dir = crate::engine::swift_build_dir().expect("checked");
                let first = project.target(&target_names[0])?;
                let s0 = settings_for(&project, &first, &configuration, &sdk, &o, action)?;
                let objroot = s0.get("OBJROOT");
                let derived = o
                    .derived_data
                    .clone()
                    .map(|d| abs(&d))
                    .unwrap_or_else(|| PathBuf::from(&objroot).join("SwiftBuild"));
                // Every project in the workspace goes into the PIF, so Swift
                // Build can find dependencies across them (CocoaPods' Pods
                // project), along with any Swift packages.
                let (ws_path, ws_name, others) = workspace_of(&o, &project)?;
                let mut projects: Vec<&Project> = vec![&project];
                projects.extend(others.iter().filter(|p| p.path != project.path));
                let packages = crate::spm::resolve(
                    &projects,
                    &ws_path.join("xcshareddata/swiftpm/Package.resolved"),
                    &derived.join("SourcePackages"),
                    &tc,
                    o.quiet,
                )?;
                let pif = xcodeproj::pif::workspace(&ws_name, &ws_path, &projects, &packages)?;
                let guids = target_names
                    .iter()
                    .map(|n| project.target_guid(n))
                    .collect::<Result<Vec<_>>>()?;
                for name in &target_names {
                    println!("=== BUILD TARGET {name} OF PROJECT {} WITH CONFIGURATION {configuration} ===\n", project.name);
                }
                let ents = simulator_entitlements(
                    &project,
                    &configuration,
                    &sdk,
                    &o,
                    action,
                    &PathBuf::from(&objroot).join("banane-entitlements"),
                )?;
                let outcome = crate::engine::build(
                    &dir,
                    &tc,
                    &crate::engine::Request {
                        pif: &pif,
                        targets: &guids,
                        configuration: &configuration,
                        sdk: sdk_name.as_ref().map(|_| &sdk),
                        action: "build",
                        symroot: &s0.get("SYMROOT"),
                        objroot: &objroot,
                        derived_data: &derived,
                        overrides: &o.overrides,
                        quiet: o.quiet,
                        continue_after_errors: o.continue_after_errors,
                        simulator_entitlements: ents.as_deref(),
                    },
                )?;
                gaps.extend(engine_gaps(&outcome));
                if !outcome.succeeded {
                    failed.extend(outcome.failed);
                    if failed.is_empty() {
                        failed.push("Swift Build reported a failure".into());
                    }
                    code = 65;
                    break;
                }
                let mut built = Vec::new();
                let extensions = extension_settings(&project, &configuration, &sdk, &o, action);
                for name in &target_names {
                    let target = project.target(name)?;
                    let settings =
                        settings_for(&project, &target, &configuration, &sdk, &o, action)?;
                    if settings.get("PRODUCT_TYPE") != APP_PRODUCT {
                        continue;
                    }
                    let app = PathBuf::from(settings.get("CONFIGURATION_BUILD_DIR"))
                        .join(settings.get("WRAPPER_NAME"));
                    if !app.is_dir() {
                        bail!(
                            "Swift Build reported success but {} is missing",
                            app.display()
                        );
                    }
                    // Swift Build signs device builds itself (see engine.rs)
                    // once an identity is installed; without one they are
                    // signed ad hoc here, as before.
                    if settings.bool("CODE_SIGNING_ALLOWED")
                        && (settings.get("PLATFORM_NAME") == "iphonesimulator"
                            || crate::provisioning::identities().is_empty())
                    {
                        let mut b = Builder {
                            project: &project,
                            target: &target,
                            tc: &tc,
                            quiet: o.quiet,
                            gaps: Vec::new(),
                            failed: Vec::new(),
                            extra_info: plist::Dictionary::new(),
                            extensions: &extensions,
                        };
                        b.codesign(&settings, &app)?;
                    }
                    built.push((app, settings));
                }
                if action == "archive" {
                    let path = archive_path(&o, &target_names[0]);
                    let (app, settings) = built
                        .first()
                        .ok_or_else(|| anyhow!("archive produced no application"))?;
                    write_archive(
                        &path,
                        app,
                        settings,
                        o.scheme.as_deref().unwrap_or(&target_names[0]),
                    )?;
                    println!("** ARCHIVE SUCCEEDED **\n");
                } else {
                    println!("** BUILD SUCCEEDED **\n");
                }
            }
            "build" | "archive" => {
                let mut built = Vec::new();
                let extensions = extension_settings(&project, &configuration, &sdk, &o, action);
                for name in &target_names {
                    let target = project.target(name)?;
                    println!("=== BUILD TARGET {name} OF PROJECT {} WITH CONFIGURATION {configuration} ===\n", project.name);
                    let mut b = Builder {
                        project: &project,
                        target: &target,
                        tc: &tc,
                        quiet: o.quiet,
                        gaps: Vec::new(),
                        failed: Vec::new(),
                        extra_info: plist::Dictionary::new(),
                        extensions: &extensions,
                    };
                    let settings =
                        settings_for(&project, &target, &configuration, &sdk, &o, action)?;
                    match b.build(&settings) {
                        Ok(app) => built.push((app, settings)),
                        Err(e) => {
                            if b.failed.is_empty() {
                                b.failed.push(format!("{e:#}"));
                            }
                            eprintln!("error: {e:#}");
                        }
                    }
                    gaps.extend(b.gaps);
                    failed.extend(b.failed);
                }
                if !failed.is_empty() {
                    code = 65;
                    break;
                }
                if action == "archive" {
                    let path = archive_path(&o, &target_names[0]);
                    let (app, settings) = built
                        .first()
                        .ok_or_else(|| anyhow!("archive produced no application"))?;
                    write_archive(
                        &path,
                        app,
                        settings,
                        o.scheme.as_deref().unwrap_or(&target_names[0]),
                    )?;
                    println!("** ARCHIVE SUCCEEDED **\n");
                } else {
                    println!("** BUILD SUCCEEDED **\n");
                }
            }
            other => {
                let g = Gap::new(
                    Kind::UnsupportedFeature,
                    TOOL,
                    "action",
                    "banane:xcodebuild",
                    &format!("action {other}"),
                    &format!("xcodebuild action '{other}' is not supported yet"),
                );
                eprintln!("error: {}", g.message);
                gaps.push(g);
                failed.push(format!("action {other}"));
                code = 65;
                break;
            }
        }
    }
    if !failed.is_empty() {
        eprintln!(
            "\n** {} FAILED **\n\nThe following build commands failed:",
            if archiving { "ARCHIVE" } else { "BUILD" }
        );
        for f in &failed {
            eprintln!("\t{f}");
        }
        eprintln!(
            "({} failure{})",
            failed.len(),
            if failed.len() == 1 { "" } else { "s" }
        );
    }
    // One record per distinct gap per run.
    let mut seen = std::collections::HashSet::new();
    gaps.retain(|g| seen.insert(g.fingerprint.clone()));
    if !gaps.is_empty() {
        build_gaps::record(&gaps);
        for g in &gaps {
            eprintln!(
                "banane: gap {} {} {} {}",
                g.fingerprint,
                g.kind.as_str(),
                g.component,
                g.subject
            );
        }
    }
    Ok(code)
}

/// Gaps from the output of the steps Swift Build reported as failed.
fn engine_gaps(outcome: &crate::engine::Outcome) -> Vec<Gap> {
    let mut gaps = Vec::new();
    for (rule, out) in &outcome.failed_output {
        let step = rule.split_whitespace().next().unwrap_or("");
        gaps.extend(match step {
            "CompileC" => gaps_from_clang(out, TOOL, rule.split_whitespace().nth(2).unwrap_or("")),
            "SwiftCompile"
            | "SwiftDriver"
            | "SwiftEmitModule"
            | "CompileSwift"
            | "CompileSwiftSources" => gaps_from_swiftc(out, TOOL),
            "Ld" => gaps_from_linker(out, TOOL),
            _ => Vec::new(),
        });
    }
    gaps
}

/// `xcodebuild build -scheme NAME` in a Swift package's directory, with no
/// project: Xcode opens the package and builds the product or target the
/// scheme is named after. Expo's ExpoModulesJSI builds its xcframework
/// this way, from a CocoaPods script phase.
fn build_package(o: &Opts) -> Result<u8> {
    let dir = crate::engine::swift_build_dir().ok_or_else(|| {
        anyhow!("building a Swift package needs Swift Build (banane toolchain use-swift-build DIR)")
    })?;
    let scheme = o
        .scheme
        .clone()
        .ok_or_else(|| anyhow!("building a Swift package needs -scheme"))?;
    let actions = if o.actions.is_empty() {
        vec!["build".to_string()]
    } else {
        o.actions.clone()
    };
    if let Some(a) = actions.iter().find(|a| a.as_str() != "build") {
        let g = Gap::new(
            Kind::UnsupportedFeature,
            TOOL,
            "action",
            "banane:xcodebuild",
            &format!("package action {a}"),
            &format!("xcodebuild action '{a}' is not supported for Swift packages yet"),
        );
        eprintln!("error: {}", g.message);
        build_gaps::record(std::slice::from_ref(&g));
        return Ok(65);
    }
    let package = abs(Path::new("."));
    let configuration = o.configuration.clone().unwrap_or_else(|| "Debug".into());
    let sdk_name = o.sdk.clone().or_else(|| {
        o.destination_simulator
            .map(|sim| if sim { "iphonesimulator" } else { "iphoneos" }.to_string())
    });
    let sdk = env::find_sdk(sdk_name.as_deref())?;
    let derived = o
        .derived_data
        .clone()
        .map(|d| abs(&d))
        .unwrap_or_else(|| package.join(".build/banane-DerivedData"));
    let setting = |k: &str, default: PathBuf| {
        o.overrides
            .iter()
            .rev()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| default.display().to_string())
    };
    let symroot = setting("SYMROOT", derived.join("Build/Products"));
    let objroot = setting("OBJROOT", derived.join("Build/Intermediates.noindex"));
    let tc = env::toolchain()?;
    std::fs::create_dir_all(&derived)?;
    if !o.quiet {
        println!("Resolve Package Graph\n");
    }
    let pif = crate::spm::package_graph_pif(&package, &derived.join("SourcePackages"), &tc)?;
    let guid = crate::spm::scheme_target(&pif, &package, &scheme)?;
    if !o.quiet {
        println!("=== BUILD SCHEME {scheme} OF PACKAGE WITH CONFIGURATION {configuration} ===\n");
    }
    let outcome = crate::engine::build(
        &dir,
        &tc,
        &crate::engine::Request {
            pif: &serde_json::Value::Array(pif),
            targets: &[guid],
            configuration: &configuration,
            sdk: sdk_name.as_ref().map(|_| &sdk),
            action: "build",
            symroot: &symroot,
            objroot: &objroot,
            derived_data: &derived,
            overrides: &o.overrides,
            quiet: o.quiet,
            continue_after_errors: o.continue_after_errors,
            simulator_entitlements: None,
        },
    )?;
    let mut gaps = engine_gaps(&outcome);
    let mut seen = std::collections::HashSet::new();
    gaps.retain(|g| seen.insert(g.fingerprint.clone()));
    if !gaps.is_empty() {
        build_gaps::record(&gaps);
    }
    if outcome.succeeded {
        println!("** BUILD SUCCEEDED **\n");
        return Ok(0);
    }
    eprintln!("\n** BUILD FAILED **\n\nThe following build commands failed:");
    for f in &outcome.failed {
        eprintln!("\t{f}");
    }
    eprintln!("({} failures)", outcome.failed.len());
    for g in &gaps {
        eprintln!(
            "banane: gap {} {} {} {}",
            g.fingerprint,
            g.kind.as_str(),
            g.component,
            g.subject
        );
    }
    Ok(65)
}

fn open_project(o: &Opts) -> Result<Project> {
    if let Some(ws) = &o.workspace {
        let projects = workspace_projects(ws)?;
        // Pick the project that has the scheme (shared scheme file or a target of that name).
        if let Some(scheme) = &o.scheme {
            for p in &projects {
                let project = Project::open(p)?;
                if xcodeproj::find_scheme(&project, scheme).is_ok() {
                    return Ok(project);
                }
            }
            bail!(
                "the workspace {} does not contain a scheme named {scheme}",
                ws.display()
            );
        }
        bail!("when building a workspace, -scheme is required");
    }
    let path = match &o.project {
        Some(p) => p.clone(),
        None => xcodeproj::find_project_in(Path::new("."))?,
    };
    Project::open(&path)
}

/// The workspace being built (absolute path and name) and all its projects.
/// For a lone project, that's its own `project.xcworkspace`.
fn workspace_of(o: &Opts, project: &Project) -> Result<(PathBuf, String, Vec<Project>)> {
    match &o.workspace {
        Some(ws) => {
            let projects = workspace_projects(ws)?
                .iter()
                .map(Project::open)
                .collect::<Result<Vec<_>>>()?;
            let name = ws
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok((PathBuf::from(xcodeproj::pif::abs_path(ws)), name, projects))
        }
        None => Ok((
            PathBuf::from(xcodeproj::pif::abs_path(
                &project.path.join("project.xcworkspace"),
            )),
            project.name.clone(),
            Vec::new(),
        )),
    }
}

/// Project paths listed in a workspace's `contents.xcworkspacedata`.
fn workspace_projects(ws: &Path) -> Result<Vec<PathBuf>> {
    let data = ws.join("contents.xcworkspacedata");
    let xml =
        std::fs::read_to_string(&data).with_context(|| format!("reading {}", data.display()))?;
    let base = ws.parent().unwrap_or(Path::new("."));
    let mut out = Vec::new();
    for chunk in xml.split("<FileRef").skip(1) {
        let Some(loc) = chunk
            .split("location")
            .nth(1)
            .and_then(|r| r.split('"').nth(1))
        else {
            continue;
        };
        let (kind, path) = loc.split_once(':').unwrap_or(("group", loc));
        let p = match kind {
            "absolute" => PathBuf::from(path),
            _ => base.join(path),
        };
        if p.extension().is_some_and(|e| e == "xcodeproj") {
            out.push(p);
        }
    }
    Ok(out)
}

fn list(project: &Project, json: bool) -> Result<u8> {
    let targets: Vec<String> = project.targets()?.into_iter().map(|t| t.name).collect();
    let configs: Vec<String> = project
        .project_configurations()?
        .into_iter()
        .map(|c| c.name)
        .collect();
    let mut schemes = xcodeproj::scheme_names(project);
    if schemes.is_empty() {
        schemes = targets.clone();
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({"project": {"name": project.name, "targets": targets, "configurations": configs, "schemes": schemes}})
            )?
        );
        return Ok(0);
    }
    println!(
        "Information about project \"{}\":\n    Targets:",
        project.name
    );
    for t in &targets {
        println!("        {t}");
    }
    println!("\n    Build Configurations:");
    for c in &configs {
        println!("        {c}");
    }
    println!("\n    If no build configuration is specified and -scheme is not passed then \"{}\" is used.\n\n    Schemes:", project.default_configuration()?);
    for s in &schemes {
        println!("        {s}");
    }
    println!();
    Ok(0)
}

/// Built-in defaults, roughly what Xcode sets for an iOS app target.
fn defaults(
    project: &Project,
    target: &Target,
    configuration: &str,
    sdk: &Sdk,
    o: &Opts,
    action: &str,
) -> Settings {
    let project_dir = abs(&project.dir);
    let source_root = abs(&project.source_root());
    let mut d = indexmap::IndexMap::new();
    let mut put = |k: &str, v: String| {
        d.insert(k.to_string(), v);
    };
    put("ACTION", action.to_string());
    put("PROJECT_NAME", project.name.clone());
    put(
        "PROJECT_FILE_PATH",
        abs(&project.path).display().to_string(),
    );
    put("PROJECT_DIR", project_dir.display().to_string());
    put("SRCROOT", source_root.display().to_string());
    put("SOURCE_ROOT", source_root.display().to_string());
    put("TARGET_NAME", target.name.clone());
    put("TARGETNAME", target.name.clone());
    put(
        "PRODUCT_NAME",
        target
            .product_name
            .clone()
            .unwrap_or_else(|| target.name.clone()),
    );
    put(
        "PRODUCT_TYPE",
        target.product_type.clone().unwrap_or_default(),
    );
    put("CONFIGURATION", configuration.to_string());
    put("SDKROOT", sdk.path.display().to_string());
    put("SDK_DIR", sdk.path.display().to_string());
    put("SDK_NAME", sdk.canonical_name.clone());
    put("SDK_VERSION", sdk.version.clone());
    let simulator = sdk.platform == "iphonesimulator";
    put("PLATFORM_NAME", sdk.platform.clone());
    put("PLATFORM_DISPLAY_NAME", "iOS".into());
    put("EFFECTIVE_PLATFORM_NAME", format!("-{}", sdk.platform));
    put(
        "LLVM_TARGET_TRIPLE_SUFFIX",
        if simulator {
            "-simulator".into()
        } else {
            String::new()
        },
    );
    put(
        "CORRESPONDING_SIMULATOR_PLATFORM_NAME",
        "iphonesimulator".into(),
    );
    put("DEVELOPER_DIR", env::developer_dir().display().to_string());
    put("ARCHS", "arm64".into());
    put("NATIVE_ARCH", "arm64".into());
    put("ARCHS_STANDARD", "arm64".into());
    put("CURRENT_ARCH", "arm64".into());
    put("VALID_ARCHS", "arm64".into());
    let names = |v: Vec<Arch>| v.iter().map(|a| a.name()).collect::<Vec<_>>().join(" ");
    put(
        "ARCHS_STANDARD_32_BIT",
        names(Arch::standard(simulator, false)),
    );
    put(
        "ARCHS_STANDARD_32_64_BIT",
        names(Arch::standard(simulator, true)),
    );
    put(
        "IPHONEOS_DEPLOYMENT_TARGET",
        sdk.default_deployment_target(),
    );
    put("TARGETED_DEVICE_FAMILY", "1".into());
    put("DEVELOPMENT_LANGUAGE", "en".into());
    put("SYMROOT", format!("{}/build", project_dir.display()));
    put("OBJROOT", "$(SYMROOT)".into());
    put("BUILD_DIR", "$(SYMROOT)".into());
    put("BUILD_ROOT", "$(SYMROOT)".into());
    put(
        "CONFIGURATION_BUILD_DIR",
        "$(BUILD_DIR)/$(CONFIGURATION)$(EFFECTIVE_PLATFORM_NAME)".into(),
    );
    put("BUILT_PRODUCTS_DIR", "$(CONFIGURATION_BUILD_DIR)".into());
    put(
        "PROJECT_TEMP_DIR",
        "$(OBJROOT)/$(PROJECT_NAME).build".into(),
    );
    put(
        "CONFIGURATION_TEMP_DIR",
        "$(PROJECT_TEMP_DIR)/$(CONFIGURATION)$(EFFECTIVE_PLATFORM_NAME)".into(),
    );
    put(
        "TARGET_TEMP_DIR",
        "$(CONFIGURATION_TEMP_DIR)/$(TARGET_NAME).build".into(),
    );
    put("TEMP_DIR", "$(TARGET_TEMP_DIR)".into());
    put(
        "DERIVED_FILE_DIR",
        "$(TARGET_TEMP_DIR)/DerivedSources".into(),
    );
    put("OBJECT_FILE_DIR", "$(TARGET_TEMP_DIR)/Objects".into());
    put(
        "MODULE_CACHE_DIR",
        crate::env::module_cache_dir().display().to_string(),
    );
    put("WRAPPER_EXTENSION", "app".into());
    put("WRAPPER_SUFFIX", ".app".into());
    put("WRAPPER_NAME", "$(PRODUCT_NAME).app".into());
    put("FULL_PRODUCT_NAME", "$(WRAPPER_NAME)".into());
    put("EXECUTABLE_NAME", "$(PRODUCT_NAME)".into());
    put(
        "PRODUCT_MODULE_NAME",
        "$(PRODUCT_NAME:c99extidentifier)".into(),
    );
    put("EXECUTABLE_FOLDER_PATH", "$(WRAPPER_NAME)".into());
    put(
        "EXECUTABLE_PATH",
        "$(WRAPPER_NAME)/$(EXECUTABLE_NAME)".into(),
    );
    put("CONTENTS_FOLDER_PATH", "$(WRAPPER_NAME)".into());
    put(
        "UNLOCALIZED_RESOURCES_FOLDER_PATH",
        "$(WRAPPER_NAME)".into(),
    );
    put("INFOPLIST_PATH", "$(WRAPPER_NAME)/Info.plist".into());
    put(
        "FRAMEWORKS_FOLDER_PATH",
        "$(WRAPPER_NAME)/Frameworks".into(),
    );
    put("PLUGINS_FOLDER_PATH", "$(WRAPPER_NAME)/PlugIns".into());
    put(
        "SHARED_FRAMEWORKS_FOLDER_PATH",
        "$(WRAPPER_NAME)/SharedFrameworks".into(),
    );
    put("TARGET_BUILD_DIR", "$(CONFIGURATION_BUILD_DIR)".into());
    put(
        "CODESIGNING_FOLDER_PATH",
        "$(TARGET_BUILD_DIR)/$(WRAPPER_NAME)".into(),
    );
    put("CLANG_ENABLE_MODULES", "YES".into());
    put("CLANG_ENABLE_OBJC_ARC", "NO".into());
    put(
        "GCC_OPTIMIZATION_LEVEL",
        if configuration == "Debug" {
            "0".into()
        } else {
            "s".into()
        },
    );
    put("GCC_C_LANGUAGE_STANDARD", "gnu17".into());
    put("CLANG_CXX_LANGUAGE_STANDARD", "gnu++20".into());
    put("CODE_SIGN_IDENTITY", "-".into());
    put("CODE_SIGNING_ALLOWED", "YES".into());
    // fastlane reads it to tell iOS projects from macOS ones.
    put("SUPPORTED_PLATFORMS", "iphonesimulator iphoneos".into());
    put(
        "LD_RUNPATH_SEARCH_PATHS",
        "@executable_path/Frameworks".into(),
    );
    put("DEAD_CODE_STRIPPING", "YES".into());
    put("PRODUCT_BUNDLE_PACKAGE_TYPE", "APPL".into());
    put("PLIST_FILE_OUTPUT_FORMAT", "binary".into());
    put("INFOPLIST_OUTPUT_FORMAT", "binary".into());
    let mut s = Settings::new();
    s.push_layer(d);
    if let Some(dd) = &o.derived_data {
        let dd = abs(dd);
        let mut l = indexmap::IndexMap::new();
        l.insert(
            "SYMROOT".to_string(),
            format!("{}/Build/Products", dd.display()),
        );
        l.insert(
            "OBJROOT".to_string(),
            format!("{}/Build/Intermediates.noindex", dd.display()),
        );
        s.push_layer(l);
    }
    if action == "archive" {
        let mut l = indexmap::IndexMap::new();
        let base = o
            .archive_path
            .clone()
            .map(|p| abs(&p))
            .unwrap_or_else(|| project_dir.join("build/Archive"));
        l.insert(
            "OBJROOT".to_string(),
            format!("{}.intermediates", base.display()),
        );
        l.insert(
            "SYMROOT".to_string(),
            format!("{}.intermediates/Products", base.display()),
        );
        s.push_layer(l);
    }
    s
}

fn settings_for(
    project: &Project,
    target: &Target,
    configuration: &str,
    sdk: &Sdk,
    o: &Opts,
    action: &str,
) -> Result<Settings> {
    let mut s = project.resolve_settings(
        target,
        configuration,
        defaults(project, target, configuration, sdk, o, action),
        &o.overrides,
    )?;
    // Whatever the project says, banane builds against the resolved SDK path.
    let sdkroot = s.get("SDKROOT");
    if !Path::new(&sdkroot).join("SDKSettings.json").exists() {
        s.set("SDKROOT", sdk.path.display().to_string());
    }
    Ok(s)
}

fn abs(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|c| c.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    }
}

struct Builder<'a> {
    project: &'a Project,
    target: &'a Target,
    tc: &'a Toolchain,
    quiet: bool,
    gaps: Vec<Gap>,
    failed: Vec<String>,
    /// Keys from compiled resources (asset catalogs) to merge into Info.plist.
    extra_info: plist::Dictionary,
    /// The project's app extension targets, signed inside the app.
    extensions: &'a [Settings],
}

impl<'a> Builder<'a> {
    fn unsupported(&mut self, phase: &str, subject: &str, message: &str) {
        let g = Gap::new(
            Kind::UnsupportedFeature,
            TOOL,
            phase,
            "banane:xcodebuild",
            subject,
            message,
        );
        eprintln!("error: {message} (not supported by banane yet)");
        self.gaps.push(g);
        self.failed.push(format!("{phase}: {subject}"));
    }

    fn log(&self, line: String) {
        if !self.quiet {
            println!("{line}");
        }
    }

    /// Builds the target and returns the path of the built `.app`.
    fn build(&mut self, s: &Settings) -> Result<PathBuf> {
        let product_type = s.get("PRODUCT_TYPE");
        if product_type != APP_PRODUCT {
            self.unsupported("target", &format!("product type {product_type}"), &format!("target {} has product type {product_type}; banane builds application targets only", self.target.name));
            bail!("unsupported target");
        }
        let app = PathBuf::from(s.get("CONFIGURATION_BUILD_DIR")).join(s.get("WRAPPER_NAME"));
        // One pass of compiling and linking per architecture, each with its
        // own settings (CURRENT_ARCH, so [arch=...] conditions apply), then
        // lipo, as Xcode does for ARCHS = "armv7 arm64". What differs per
        // architecture is in crate::arch.
        let arch_settings: Vec<Settings> = archs(s)
            .into_iter()
            .map(|a| {
                let mut t = s.clone();
                t.set("ARCHS", a.name());
                t.set("CURRENT_ARCH", a.name());
                if let Some((major, minor)) = a.first_ios() {
                    let target = t.get("IPHONEOS_DEPLOYMENT_TARGET");
                    if env::version_key(&target) < vec![major, minor] {
                        t.set("IPHONEOS_DEPLOYMENT_TARGET", format!("{major}.{minor}"));
                    }
                }
                t
            })
            .collect();
        let objdirs: Vec<PathBuf> = arch_settings
            .iter()
            .map(|t| PathBuf::from(t.get("OBJECT_FILE_DIR")).join(arch(t).name()))
            .collect();
        let objdir = objdirs[0].clone();
        std::fs::create_dir_all(&app)?;
        for d in &objdirs {
            std::fs::create_dir_all(d)?;
        }
        for t in &arch_settings {
            check_arch_deployment_target(t)?;
        }

        let phases = self.project.build_phases(self.target)?;
        let mut objects: Vec<Vec<PathBuf>> = vec![Vec::new(); arch_settings.len()];
        let mut link_extra: Vec<Vec<String>> = vec![Vec::new(); arch_settings.len()];
        let mut uses_cxx = false;
        let header_dirs = self.header_dirs();
        let mut metal_functions: Vec<msl::metallib::Function> = Vec::new();

        // Script phases before the first Sources phase run first, as in
        // Xcode: they may produce what the sources need (Flutter's "Run
        // Script" copies Flutter.framework into the built products).
        let first_sources = phases
            .iter()
            .position(|p| p.isa == "PBXSourcesBuildPhase")
            .unwrap_or(phases.len());
        for phase in &phases[..first_sources] {
            if phase.isa == "PBXShellScriptBuildPhase" {
                self.run_script(phase, s)?;
            }
        }

        // Swift next: Objective-C sources may import the generated
        // <Module>-Swift.h.
        let mut swift_files: Vec<PathBuf> = phases
            .iter()
            .filter(|p| p.isa == "PBXSourcesBuildPhase")
            .flat_map(|p| p.files.iter())
            .filter(|f| f.path.extension().is_some_and(|e| e == "swift"))
            .map(|f| f.path.clone())
            .collect();
        let uses_swift = !swift_files.is_empty();
        if let Some(a) = arch_settings
            .iter()
            .map(arch)
            .find(|a| uses_swift && !a.supports_swift())
        {
            self.unsupported(
                "compile",
                &format!("Swift for {a}"),
                &format!("building Swift sources for {a}"),
            );
            bail!("unsupported target");
        }
        if uses_swift {
            if let Some(f) = self.asset_symbols(&phases, s, &objdir)? {
                swift_files.push(f);
            }
        }
        if uses_swift {
            if let Some(obj) = self.compile_swift(s, &swift_files, &objdir, &header_dirs) {
                objects[0].push(obj);
            }
        }

        for (i, phase) in phases.iter().enumerate() {
            match phase.isa.as_str() {
                "PBXShellScriptBuildPhase" if i < first_sources => {} // run above
                "PBXSourcesBuildPhase" => {
                    for f in &phase.files {
                        let ext = f
                            .path
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("")
                            .to_string();
                        let lang = match ext.as_str() {
                            "m" => "objective-c",
                            "mm" => {
                                uses_cxx = true;
                                "objective-c++"
                            }
                            "c" => "c",
                            "cc" | "cpp" | "cxx" => {
                                uses_cxx = true;
                                "c++"
                            }
                            "swift" => continue, // compiled above
                            "xcdatamodel" => {
                                self.compile_data_model(&f.path, &app)?;
                                continue;
                            }
                            "metal" => {
                                self.compile_metal(&f.path, s, &header_dirs, &mut metal_functions);
                                continue;
                            }
                            "intentdefinition" | "xcdatamodeld" | "storyboard" => {
                                self.unsupported(
                                    "compile",
                                    &format!("source type .{ext}"),
                                    &format!("compiling {}", f.path.display()),
                                );
                                continue;
                            }
                            _ => continue,
                        };
                        let stem = f
                            .path
                            .file_stem()
                            .and_then(|x| x.to_str())
                            .unwrap_or("source");
                        for (i, t) in arch_settings.iter().enumerate() {
                            let obj = objdirs[i].join(format!(
                                "{stem}-{}.o",
                                &f.id[f.id.len().saturating_sub(8)..]
                            ));
                            if self.compile(
                                t,
                                &f.path,
                                lang,
                                &obj,
                                f.compiler_flags.as_deref(),
                                &header_dirs,
                            ) {
                                objects[i].push(obj);
                            }
                        }
                    }
                }
                "PBXFrameworksBuildPhase" => {
                    for (i, t) in arch_settings.iter().enumerate() {
                        let s = t;
                        let link_extra = &mut link_extra[i];
                        for f in &phase.files {
                            let name = f.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                            if name.ends_with(".xcframework") {
                                self.link_xcframework(f, s, link_extra)?;
                            } else if let Some(fw) = name.strip_suffix(".framework") {
                                // Projects generated by tools (Godot's iOS export)
                                // name system frameworks by absolute path, which
                                // Xcode resolves inside the SDK.
                                let in_sdk = f.path.is_absolute()
                                    && Path::new(&s.get("SDKROOT"))
                                        .join(f.path.strip_prefix("/").unwrap_or(&f.path))
                                        .is_dir();
                                // A reference to a framework that isn't where it
                                // points (iPhone OS 3 projects often name a copy
                                // of an old SDK's) links as `-framework`, which
                                // finds the SDK's, as Xcode's link line does.
                                let missing_sdk_framework = !f.path.exists()
                                    && Path::new(&s.get("SDKROOT"))
                                        .join("System/Library/Frameworks")
                                        .join(name)
                                        .is_dir();
                                if f.source_tree == "SDKROOT" || in_sdk || missing_sdk_framework {
                                    link_extra.extend(["-framework".into(), fw.to_string()]);
                                } else {
                                    self.unsupported(
                                        "link",
                                        "embedded framework",
                                        &format!("linking non-SDK framework {}", f.path.display()),
                                    );
                                }
                            } else if let Some(lib) = name.strip_prefix("lib").and_then(|n| {
                                n.strip_suffix(".tbd").or_else(|| n.strip_suffix(".dylib"))
                            }) {
                                link_extra.push(format!("-l{lib}"));
                            } else if name.ends_with(".a") {
                                let p = if f.source_tree == "BUILT_PRODUCTS_DIR" {
                                    PathBuf::from(s.get("BUILT_PRODUCTS_DIR")).join(&f.path)
                                } else {
                                    f.path.clone()
                                };
                                link_extra.push(p.display().to_string());
                            }
                        }
                    }
                }
                "PBXResourcesBuildPhase" => self.copy_resources(phase, s, &app)?,
                "PBXShellScriptBuildPhase" => self.run_script(phase, s)?,
                "PBXHeadersBuildPhase" => {}
                "PBXCopyFilesBuildPhase" => {
                    if !phase.files.is_empty() {
                        self.unsupported(
                            "copy-files",
                            "copy files build phase",
                            "copy files build phases (such as Embed Frameworks)",
                        );
                    }
                }
                other => self.unsupported("build-phase", other, &format!("build phase {other}")),
            }
        }
        if !metal_functions.is_empty() && self.failed.is_empty() {
            self.link_metal(&metal_functions, s, &app)?;
        }
        if !self.failed.is_empty() {
            bail!("build failed");
        }

        let exe = app.join(s.get("EXECUTABLE_NAME"));
        // In the simulator, entitlements live in the executable's
        // __TEXT,__entitlements section, not in the signature: the host
        // refuses to launch an ad hoc signature that claims restricted
        // entitlements (Xcode writes them to <product>-Simulated.xcent).
        if s.bool("CODE_SIGNING_ALLOWED") && s.get("PLATFORM_NAME") == "iphonesimulator" {
            if let Some(xml) = entitlements_xml(s)? {
                let temp = PathBuf::from(s.get("TARGET_TEMP_DIR"));
                std::fs::create_dir_all(&temp)?;
                let xcent = temp.join(format!("{}-Simulated.xcent", s.get("FULL_PRODUCT_NAME")));
                std::fs::write(&xcent, xml)?;
                for l in &mut link_extra {
                    l.push(format!(
                        "-Wl,-sectcreate,__TEXT,__entitlements,{}",
                        xcent.display()
                    ));
                }
            }
        }
        if arch_settings.len() == 1 {
            let s = &arch_settings[0];
            self.link(s, &objects[0], &link_extra[0], uses_cxx, uses_swift, &exe)?;
        } else {
            let mut thin = Vec::new();
            for (i, t) in arch_settings.iter().enumerate() {
                let out = objdirs[i].join(s.get("EXECUTABLE_NAME"));
                self.link(t, &objects[i], &link_extra[i], uses_cxx, uses_swift, &out)?;
                thin.push(out);
            }
            self.lipo(&thin, &exe)?;
        }
        self.process_info_plist(s, &app)?;
        std::fs::write(app.join("PkgInfo"), "APPL????")?;
        if s.bool("CODE_SIGNING_ALLOWED") {
            self.codesign(s, &app)?;
        }
        Ok(app)
    }

    /// Links the library of an XCFramework that matches the platform and
    /// architecture being built, as Xcode's ProcessXCFramework step picks it.
    /// Static libraries are linked from where they are; frameworks inside
    /// XCFrameworks are reported as gaps.
    fn link_xcframework(
        &mut self,
        f: &FileRef,
        s: &Settings,
        link: &mut Vec<String>,
    ) -> Result<()> {
        let dir = abs(&f.path);
        let variant = (s.get("PLATFORM_NAME") == "iphonesimulator").then_some("simulator");
        let lib = xcframework_library(&dir, "ios", variant, arch(s).name())
            .with_context(|| format!("reading {}", dir.join("Info.plist").display()))?;
        let Some(lib) = lib else {
            self.unsupported(
                "link",
                "XCFramework without a library for this platform",
                &format!(
                    "{} has no library for {}{} {}",
                    dir.display(),
                    "ios",
                    variant.map(|v| format!("-{v}")).unwrap_or_default(),
                    arch(s)
                ),
            );
            return Ok(());
        };
        if lib.extension().is_some_and(|e| e == "a") {
            self.log(format!(
                "ProcessXCFramework {} {}",
                dir.display(),
                lib.display()
            ));
            link.push(lib.display().to_string());
        } else {
            self.unsupported(
                "link",
                "XCFramework with a framework or dynamic library",
                &format!("linking {}", lib.display()),
            );
        }
        Ok(())
    }

    /// Directories containing project headers, for `#import "Foo.h"` across groups.
    fn header_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = BTreeSet::new();
        for p in self.project.all_file_paths() {
            if p.extension().is_some_and(|e| e == "h" || e == "hpp") {
                if let Some(d) = p.parent() {
                    dirs.insert(abs(d));
                }
            }
        }
        dirs.into_iter().collect()
    }

    fn base_clang_args(&self, s: &Settings) -> Vec<String> {
        vec![
            "-target".into(),
            format!(
                "{}-apple-ios{}{}",
                arch(s),
                s.get("IPHONEOS_DEPLOYMENT_TARGET"),
                s.get("LLVM_TARGET_TRIPLE_SUFFIX")
            ),
            "-isysroot".into(),
            s.get("SDKROOT"),
        ]
    }

    fn compile(
        &mut self,
        s: &Settings,
        src: &Path,
        lang: &str,
        obj: &Path,
        file_flags: Option<&str>,
        header_dirs: &[PathBuf],
    ) -> bool {
        let mut args = vec!["-x".to_string(), lang.to_string()];
        args.extend(self.base_clang_args(s));
        let opt = s.get("GCC_OPTIMIZATION_LEVEL");
        args.push(format!("-O{}", if opt.is_empty() { "0" } else { &opt }));
        if s.get("DEBUG_INFORMATION_FORMAT").is_empty()
            || s.get("GCC_GENERATE_DEBUGGING_SYMBOLS") != "NO"
        {
            args.push("-g".into());
        }
        if lang.starts_with("objective-c") && s.bool("CLANG_ENABLE_OBJC_ARC") {
            args.push("-fobjc-arc".into());
        }
        if s.bool("CLANG_ENABLE_MODULES") {
            args.push("-fmodules".into());
            args.push(format!(
                "-fmodules-cache-path={}",
                s.get("MODULE_CACHE_DIR")
            ));
        }
        if lang.contains("++") {
            args.push(format!("-std={}", s.get("CLANG_CXX_LANGUAGE_STANDARD")));
        } else {
            args.push(format!("-std={}", s.get("GCC_C_LANGUAGE_STANDARD")));
        }
        for d in split_list(&s.get("GCC_PREPROCESSOR_DEFINITIONS")) {
            if d != "$(inherited)" {
                args.push(format!("-D{d}"));
            }
        }
        for d in header_dirs {
            args.push(format!("-iquote{}", d.display()));
        }
        for d in s.list("USER_HEADER_SEARCH_PATHS") {
            args.push(format!("-iquote{}", d.trim_end_matches("/**")));
        }
        for d in s.list("HEADER_SEARCH_PATHS") {
            args.push(format!("-I{}", d.trim_end_matches("/**")));
        }
        // Xcode always searches the built products for frameworks.
        args.push(format!("-F{}", s.get("BUILT_PRODUCTS_DIR")));
        for d in s.list("FRAMEWORK_SEARCH_PATHS") {
            args.push(format!("-F{}", d.trim_end_matches("/**")));
        }
        let prefix = s.get("GCC_PREFIX_HEADER");
        if !prefix.is_empty() {
            let p = Path::new(&prefix);
            let p = if p.is_absolute() {
                p.to_path_buf()
            } else {
                PathBuf::from(s.get("SRCROOT")).join(p)
            };
            args.push("-include".into());
            args.push(p.display().to_string());
        }
        // Xcode's YES_AGGRESSIVE warns about every API newer than the
        // deployment target, not only those from iOS 11 on (clang's
        // default), which is what catches iOS 4 to 10 APIs in armv6 builds.
        if s.get("CLANG_WARN_UNGUARDED_AVAILABILITY") == "YES_AGGRESSIVE" {
            args.push("-Wunguarded-availability".into());
        }
        args.extend(s.list("WARNING_CFLAGS"));
        args.extend(s.list("OTHER_CFLAGS"));
        if lang.contains("++") {
            args.extend(s.list("OTHER_CPLUSPLUSFLAGS"));
        }
        if let Some(f) = file_flags {
            args.extend(split_list(&expand(s, f)));
        }
        args.extend([
            "-c".into(),
            src.display().to_string(),
            "-o".into(),
            obj.display().to_string(),
        ]);
        self.log(format!(
            "CompileC {} {} normal {} {lang} com.apple.compilers.llvm.clang.1_0.compiler",
            obj.display(),
            src.display(),
            arch(s)
        ));
        let out = Command::new(&self.tc.clang).args(&args).output();
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                self.failed.push(format!("CompileC {}", src.display()));
                eprintln!("error: running {}: {e}", self.tc.clang.display());
                return false;
            }
        };
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
        if !out.status.success() {
            let file = src.file_name().and_then(|f| f.to_str()).unwrap_or("");
            let mut g = gaps_from_clang(&stderr, TOOL, &src.display().to_string());
            if g.is_empty() {
                g.push(
                    Gap::new(
                        Kind::ToolFailure,
                        TOOL,
                        "compile",
                        "unknown",
                        &format!("compile {file}"),
                        stderr
                            .lines()
                            .find(|l| l.contains("error:"))
                            .unwrap_or("compile failed"),
                    )
                    .with_location(src.display().to_string()),
                );
            }
            self.gaps.extend(g);
            self.failed.push(format!(
                "CompileC {} {} normal {} {lang}",
                obj.display(),
                src.display(),
                arch(s)
            ));
            return false;
        }
        true
    }

    /// Compiles all of the target's Swift sources in one whole-module
    /// `swiftc` run, into one object file. Also writes the module and the
    /// Objective-C header (`<Module>-Swift.h`) to DERIVED_FILE_DIR.
    fn compile_swift(
        &mut self,
        s: &Settings,
        files: &[PathBuf],
        objdir: &Path,
        header_dirs: &[PathBuf],
    ) -> Option<PathBuf> {
        let Some(swiftc) = self.tc.swiftc.clone() else {
            self.unsupported(
                "compile",
                "swift toolchain",
                &format!(
                    "compiling Swift needs swiftc {} (set one with `banane toolchain use-swift DIR`)",
                    env::SWIFT_VERSION
                ),
            );
            return None;
        };
        match env::swift_version(&swiftc) {
            Ok(v) if v == env::SWIFT_VERSION => {}
            Ok(v) => {
                self.unsupported(
                    "compile",
                    "swift toolchain version",
                    &format!(
                        "{} is Swift {v}; cerise's Swift interfaces need Swift {}",
                        swiftc.display(),
                        env::SWIFT_VERSION
                    ),
                );
                return None;
            }
            Err(e) => {
                self.unsupported("compile", "swift toolchain", &e.to_string());
                return None;
            }
        }
        let resource_dir = match env::swift_resource_dir(&swiftc) {
            Ok(d) => d,
            Err(e) => {
                self.unsupported("compile", "swift toolchain", &e.to_string());
                return None;
            }
        };
        let module = s.get("PRODUCT_MODULE_NAME");
        let derived = PathBuf::from(s.get("DERIVED_FILE_DIR"));
        let _ = std::fs::create_dir_all(&derived);
        let obj = objdir.join(format!("{module}-swift.o"));
        let debug = s.get("CONFIGURATION") == "Debug";
        let mut args: Vec<String> = vec![
            "-target".into(),
            format!(
                "{}-apple-ios{}{}",
                arch(s),
                s.get("IPHONEOS_DEPLOYMENT_TARGET"),
                s.get("LLVM_TARGET_TRIPLE_SUFFIX")
            ),
            "-sdk".into(),
            s.get("SDKROOT"),
            "-resource-dir".into(),
            resource_dir.display().to_string(),
            "-module-name".into(),
            module.clone(),
            "-module-cache-path".into(),
            s.get("MODULE_CACHE_DIR"),
        ];
        let version = s.get("SWIFT_VERSION");
        let major = version.split('.').next().unwrap_or("").trim();
        args.extend([
            "-swift-version".into(),
            if major.is_empty() {
                "5".into()
            } else {
                major.into()
            },
        ]);
        let opt = s.get("SWIFT_OPTIMIZATION_LEVEL");
        args.push(if opt.is_empty() {
            if debug {
                "-Onone".into()
            } else {
                "-O".into()
            }
        } else {
            opt
        });
        // Whole-module in every configuration: one object file, the same
        // code Xcode produces, and no incremental-build bookkeeping.
        args.push("-whole-module-optimization".into());
        if s.get("DEBUG_INFORMATION_FORMAT").is_empty()
            || s.get("GCC_GENERATE_DEBUGGING_SYMBOLS") != "NO"
        {
            args.push("-g".into());
        }
        // The compatibility libraries back-deploy fixes to OS versions before
        // Swift 5.6 (iOS 15.4). cerise doesn't build them yet; see the gap
        // recorded below for deployment targets that would need them.
        args.extend(["-runtime-compatibility-version".into(), "none".into()]);
        // banane's plugin for SwiftUI's #Preview macro.
        match crate::engine::preview_plugin_flag() {
            Ok(f) => args.extend(["-load-plugin-executable".into(), f]),
            Err(e) => eprintln!("warning: no #Preview macro plugin: {e:#}"),
        }
        if env::version_key(&s.get("IPHONEOS_DEPLOYMENT_TARGET")) < vec![15, 4] {
            self.gaps.push(Gap::new(
                Kind::UnsupportedFeature,
                TOOL,
                "compile",
                "banane:xcodebuild",
                "swift compatibility libraries",
                "linked without libswiftCompatibility56 and friends, which Xcode adds for deployment targets before iOS 15.4; the app runs on newer iOS only",
            ));
        }
        args.extend(swift_language_flags(|k| s.get(k), major));
        for d in split_list(&s.get("SWIFT_ACTIVE_COMPILATION_CONDITIONS")) {
            if d != "$(inherited)" {
                args.push(format!("-D{d}"));
            }
        }
        // Top-level code belongs in main.swift; without one, every file is a
        // library file (as with @main).
        if !files
            .iter()
            .any(|f| f.file_name().is_some_and(|n| n == "main.swift"))
        {
            args.push("-parse-as-library".into());
        }
        let bridging = s.get("SWIFT_OBJC_BRIDGING_HEADER");
        if !bridging.is_empty() {
            let p = Path::new(&bridging);
            let p = if p.is_absolute() {
                p.to_path_buf()
            } else {
                PathBuf::from(s.get("SRCROOT")).join(p)
            };
            args.extend(["-import-objc-header".into(), p.display().to_string()]);
        }
        for d in header_dirs {
            args.extend(["-Xcc".into(), format!("-iquote{}", d.display())]);
        }
        for d in s.list("HEADER_SEARCH_PATHS") {
            args.extend(["-Xcc".into(), format!("-I{}", d.trim_end_matches("/**"))]);
        }
        for d in s.list("SWIFT_INCLUDE_PATHS") {
            args.push(format!("-I{}", d.trim_end_matches("/**")));
        }
        // Xcode always searches the built products for frameworks.
        args.push(format!("-F{}", s.get("BUILT_PRODUCTS_DIR")));
        for d in s.list("FRAMEWORK_SEARCH_PATHS") {
            args.push(format!("-F{}", d.trim_end_matches("/**")));
        }
        args.extend(s.list("OTHER_SWIFT_FLAGS"));
        let header_name = match s.get("SWIFT_OBJC_INTERFACE_HEADER_NAME") {
            n if n.is_empty() => format!("{module}-Swift.h"),
            n => n,
        };
        args.extend([
            "-emit-module".into(),
            "-emit-module-path".into(),
            derived
                .join(format!("{module}.swiftmodule"))
                .display()
                .to_string(),
            "-emit-objc-header-path".into(),
            derived.join(header_name).display().to_string(),
            "-c".into(),
            "-o".into(),
            obj.display().to_string(),
        ]);
        args.extend(files.iter().map(|f| f.display().to_string()));
        self.log(format!(
            "SwiftCompile normal {} Compiling\\ {} (in target '{}' from project '{}')",
            arch(s),
            files
                .iter()
                .filter_map(|f| f.file_name()?.to_str())
                .collect::<Vec<_>>()
                .join(",\\ "),
            self.target.name,
            self.project.name
        ));
        let out = match Command::new(&swiftc).args(&args).output() {
            Ok(o) => o,
            Err(e) => {
                self.failed.push("SwiftCompile".into());
                eprintln!("error: running {}: {e}", swiftc.display());
                return None;
            }
        };
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
        if !out.status.success() {
            let mut g = gaps_from_swiftc(&stderr, TOOL);
            if g.is_empty() {
                g.push(Gap::new(
                    Kind::ToolFailure,
                    TOOL,
                    "compile",
                    "unknown",
                    "swift compile",
                    stderr
                        .lines()
                        .find(|l| l.contains("error:"))
                        .unwrap_or("swift compile failed"),
                ));
            }
            self.gaps.extend(g);
            self.failed.push(format!("SwiftCompile normal {}", arch(s)));
            return None;
        }
        Some(obj)
    }

    fn link(
        &mut self,
        s: &Settings,
        objects: &[PathBuf],
        extra: &[String],
        cxx: bool,
        swift: bool,
        exe: &Path,
    ) -> Result<()> {
        let mut args = self.base_clang_args(s);
        match arch(s).linker() {
            Linker::AppleLd64 => {
                let Some(ld64) = env::apple_ld64() else {
                    self.unsupported(
                        "link",
                        &format!("{} linker", arch(s)),
                        &format!(
                            "linking {} needs Apple's ld64 (scripts/build-ld64.sh); set BANANE_LD64 to it",
                            arch(s)
                        ),
                    );
                    bail!("linking failed");
                };
                args.push(format!("-fuse-ld={}", ld64.display()));
                // clang tells ld64 only the deployment target; give it the
                // SDK version too, as Xcode does.
                args.push(format!("-Wl,-sdk_version,{}", s.get("SDK_VERSION")));
            }
            Linker::Lld => {
                args.push("-fuse-ld=lld".into());
                let (ld, ld_pre) = &self.tc.ld;
                if ld_pre.is_empty() {
                    args.push(format!("--ld-path={}", ld.display()));
                }
            }
        }
        let deployment = env::version_key(&s.get("IPHONEOS_DEPLOYMENT_TARGET"));
        let arc = s.bool("CLANG_ENABLE_OBJC_ARC");
        // Before iOS 6, executables start through LC_UNIXTHREAD at `start`,
        // which Xcode's SDKs have in crt1.o; banane builds its own.
        if deployment < vec![6] && !arch(s).is_64_bit() {
            args.push("-nostartfiles".into());
            match crate::rt::startup(&self.tc.clang, &args[1], &s.get("SDKROOT")) {
                Ok(a) => args.push(format!("-Wl,-force_load,{}", a.display())),
                Err(e) => bail!("banane's startup code: {e:#}"),
            }
        }
        args.extend(objects.iter().map(|o| o.display().to_string()));
        // Before iOS 5, libobjc has no ARC entry points; Xcode links
        // libarclite for them, banane its own.
        if arc && deployment < vec![5] {
            match crate::rt::arclite(&self.tc.clang, &args[1], &s.get("SDKROOT")) {
                Ok(a) => args.push(format!("-Wl,-force_load,{}", a.display())),
                Err(e) => bail!("banane's ARC runtime: {e:#}"),
            }
        }
        args.extend(extra.iter().cloned());
        // What Xcode's toolchain links implicitly (clang's builtins for
        // availability checks, Swift's back-deployment libraries).
        match crate::rt::archive(&self.tc.clang, &args[1], &s.get("SDKROOT")) {
            Ok(a) => args.push(a.display().to_string()),
            Err(e) => eprintln!("warning: banane's link-time runtime: {e:#}"),
        }
        for d in s.list("LIBRARY_SEARCH_PATHS") {
            args.push(format!("-L{}", d.trim_end_matches("/**")));
        }
        // Xcode always searches the built products for frameworks.
        args.push(format!("-F{}", s.get("BUILT_PRODUCTS_DIR")));
        for d in s.list("FRAMEWORK_SEARCH_PATHS") {
            args.push(format!("-F{}", d.trim_end_matches("/**")));
        }
        // Each runpath once: newer dyld refuses to launch binaries with duplicates.
        let mut rpaths: Vec<String> = Vec::new();
        if swift {
            // The OS's Swift libraries. Autolinking in the Swift objects asks
            // for them (-lswiftCore, -lswiftFoundation, ...); the SDK has
            // their stubs.
            args.push(format!("-L{}/usr/lib/swift", s.get("SDKROOT")));
            rpaths.push("/usr/lib/swift".into());
        }
        for r in s.list("LD_RUNPATH_SEARCH_PATHS") {
            if !rpaths.contains(&r) {
                rpaths.push(r);
            }
        }
        for r in rpaths {
            args.push(format!("-Wl,-rpath,{r}"));
        }
        // Xcode links with chained fixups for iOS 13.4 and later.
        if env::version_key(&s.get("IPHONEOS_DEPLOYMENT_TARGET")) >= vec![13, 4] {
            args.push("-Wl,-fixup_chains".into());
        }
        if s.bool("DEAD_CODE_STRIPPING") {
            args.push("-Wl,-dead_strip".into());
        }
        if cxx {
            args.push("-lc++".into());
        }
        // -fobjc-arc has clang link its libarclite before iOS 9, which a
        // Linux LLVM doesn't have; before iOS 5 banane links its own.
        if arc && deployment >= vec![9] {
            args.push("-fobjc-arc".into());
        }
        args.extend(s.list("OTHER_LDFLAGS"));
        args.extend(["-o".into(), exe.display().to_string()]);
        self.log(format!(
            "Ld {} normal {} (in target '{}' from project '{}')",
            exe.display(),
            arch(s),
            self.target.name,
            self.project.name
        ));
        let out = Command::new(&self.tc.clang)
            .args(&args)
            .output()
            .with_context(|| format!("running {}", self.tc.clang.display()))?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
        if !out.status.success() {
            let mut g = gaps_from_linker(&stderr, TOOL);
            if g.is_empty() {
                g.push(Gap::new(
                    Kind::ToolFailure,
                    TOOL,
                    "link",
                    "unknown",
                    "link",
                    stderr
                        .lines()
                        .find(|l| l.contains("error"))
                        .unwrap_or("link failed"),
                ));
            }
            self.gaps.extend(g);
            self.failed.push(format!("Ld {} normal", exe.display()));
            bail!("linking failed");
        }
        Ok(())
    }

    /// Combines per-architecture executables into one universal binary.
    fn lipo(&mut self, thin: &[PathBuf], exe: &Path) -> Result<()> {
        let lipo = env::llvm_tool("llvm-lipo")
            .ok_or_else(|| anyhow!("llvm-lipo was not found; install LLVM"))?;
        self.log(format!("CreateUniversalBinary {} normal", exe.display()));
        let out = Command::new(&lipo)
            .arg("-create")
            .args(thin)
            .arg("-output")
            .arg(exe)
            .output()
            .with_context(|| format!("running {}", lipo.display()))?;
        if !out.status.success() {
            eprint!("{}", String::from_utf8_lossy(&out.stderr));
            self.failed
                .push(format!("CreateUniversalBinary {}", exe.display()));
            bail!("lipo failed");
        }
        Ok(())
    }

    /// Writes `GeneratedAssetSymbols.swift` for the target's asset catalogs,
    /// as Xcode does when `ASSETCATALOG_COMPILER_GENERATE_SWIFT_ASSET_SYMBOLS`
    /// is on (its default), and returns it for compiling with the target's
    /// Swift sources.
    fn asset_symbols(
        &mut self,
        phases: &[BuildPhase],
        s: &Settings,
        objdir: &Path,
    ) -> Result<Option<PathBuf>> {
        if s.get("ASSETCATALOG_COMPILER_GENERATE_SWIFT_ASSET_SYMBOLS") == "NO" {
            return Ok(None);
        }
        let catalogs: Vec<PathBuf> = phases
            .iter()
            .filter(|p| p.isa == "PBXResourcesBuildPhase")
            .flat_map(|p| p.files.iter())
            .filter(|f| f.path.extension().and_then(|e| e.to_str()) == Some("xcassets"))
            .map(|f| f.path.clone())
            .collect();
        if catalogs.is_empty() {
            return Ok(None);
        }
        let accent =
            Some(s.get("ASSETCATALOG_COMPILER_GLOBAL_ACCENT_COLOR_NAME")).filter(|v| !v.is_empty());
        let o = crate::actool::Options {
            catalogs,
            // The catalog is compiled for real with the resources; this
            // pass only collects the names.
            output_dir: objdir.join("banane-asset-symbols"),
            platform: s.get("PLATFORM_NAME"),
            deployment_target: s.get("IPHONEOS_DEPLOYMENT_TARGET"),
            app_icon: None,
            accent_color: accent.clone(),
            widget_background_color: None,
            target_devices: Vec::new(),
        };
        let out = crate::actool::compile(&o)?;
        let text = crate::actool::swift_symbols(
            &out,
            &crate::actool::SymbolOptions {
                extensions: s.get("ASSETCATALOG_COMPILER_GENERATE_SWIFT_ASSET_SYMBOL_EXTENSIONS")
                    == "YES",
                skip: accent.into_iter().collect(),
                frameworks: s.list("ASSETCATALOG_COMPILER_GENERATE_ASSET_SYMBOL_FRAMEWORKS"),
                back_deploy: crate::actool::needs_back_deployment(
                    &o.platform,
                    &o.deployment_target,
                ),
            },
        );
        let derived = PathBuf::from(s.get("DERIVED_FILE_DIR"));
        std::fs::create_dir_all(&derived)?;
        let path = derived.join("GeneratedAssetSymbols.swift");
        self.log(format!("GenerateAssetSymbols {}", path.display()));
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
        Ok(Some(path))
    }

    /// Compiles every asset catalog of the target together into one
    /// `Assets.car`, as Xcode does.
    fn compile_assets(&mut self, catalogs: Vec<PathBuf>, s: &Settings, app: &Path) -> Result<()> {
        let families = s.get("TARGETED_DEVICE_FAMILY");
        let mut devices = Vec::new();
        for f in families.split(',').map(str::trim) {
            match f {
                "1" => devices.push("iphone".to_string()),
                "2" => devices.push("ipad".to_string()),
                _ => {}
            }
        }
        let opt = |k: &str| Some(s.get(k)).filter(|v| !v.is_empty());
        let o = crate::actool::Options {
            catalogs: catalogs.clone(),
            output_dir: app.to_path_buf(),
            platform: s.get("PLATFORM_NAME"),
            deployment_target: s.get("IPHONEOS_DEPLOYMENT_TARGET"),
            app_icon: opt("ASSETCATALOG_COMPILER_APPICON_NAME"),
            accent_color: opt("ASSETCATALOG_COMPILER_GLOBAL_ACCENT_COLOR_NAME"),
            widget_background_color: opt("ASSETCATALOG_COMPILER_WIDGET_BACKGROUND_COLOR_NAME"),
            target_devices: devices,
        };
        for c in &catalogs {
            self.log(format!(
                "CompileAssetCatalog {} {}",
                app.display(),
                c.display()
            ));
        }
        let out = crate::actool::compile(&o)?;
        for (subject, message) in out.unsupported {
            let g = Gap::new(
                Kind::UnsupportedFeature,
                "actool",
                "compile-assets",
                "banane:actool",
                &subject,
                &message,
            );
            eprintln!("error: {message} (not supported by banane yet)");
            self.gaps.push(g);
            self.failed.push(format!("compile-assets: {subject}"));
        }
        self.extra_info.extend(out.info_plist);
        Ok(())
    }

    fn compile_storyboard(&mut self, input: &Path, s: &Settings, app: &Path) -> Result<()> {
        let name = input.file_stem().and_then(|n| n.to_str()).unwrap_or("Main");
        let out = app.join(format!("{name}.storyboardc"));
        self.log(format!("CompileStoryboard {}", input.display()));
        let module = s.get("PRODUCT_MODULE_NAME");
        if let Err(e) = crate::ibtool::compile_storyboard(input, &out, &module) {
            match crate::ibtool::as_unsupported(&e) {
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
                    self.gaps.push(g);
                    self.failed
                        .push(format!("CompileStoryboard {}", input.display()));
                }
                None => return Err(e),
            }
        }
        Ok(())
    }

    /// Compiles an Xcode 3 Core Data model to `<name>.mom` in the app, as
    /// Xcode's DataModelCompile step does.
    /// The AIR target of the Metal sources: AIR 2.3 for the deployment
    /// target (see `msl::parse_target`).
    fn metal_target(s: &Settings) -> Result<msl::Target> {
        let sim = if s.get("PLATFORM_NAME") == "iphonesimulator" {
            "-simulator"
        } else {
            ""
        };
        msl::parse_target(&format!(
            "air64-apple-ios{}{sim}",
            s.get("IPHONEOS_DEPLOYMENT_TARGET")
        ))
    }

    /// Compiles a `.metal` source with banane's Metal compiler, as Xcode's
    /// CompileMetalFile step does; its functions go into default.metallib.
    fn compile_metal(
        &mut self,
        input: &Path,
        s: &Settings,
        header_dirs: &[PathBuf],
        out: &mut Vec<msl::metallib::Function>,
    ) {
        self.log(format!("CompileMetalFile {}", input.display()));
        let result = (|| -> Result<Vec<msl::metallib::Function>> {
            let mut include_dirs: Vec<PathBuf> = header_dirs.to_vec();
            for d in s.list("MTL_HEADER_SEARCH_PATHS") {
                include_dirs.push(PathBuf::from(d));
            }
            if let Some(dir) = input.parent() {
                include_dirs.push(dir.to_path_buf());
            }
            let opts = msl::Options {
                clang: env::clang()?,
                cache: env::home().join("cache").join("metal"),
                include_dirs,
                defines: s.list("MTL_PREPROCESSOR_DEFINITIONS"),
                preprocess_args: Vec::new(),
                target: Self::metal_target(s)?,
                keep_temps: None,
            };
            Ok(msl::compile_file(input, &opts)?.functions)
        })();
        match result {
            Ok(f) => out.extend(f),
            Err(e) => {
                eprintln!("{}: error: {e:#}", input.display());
                self.failed
                    .push(format!("CompileMetalFile {}", input.display()));
            }
        }
    }

    /// Links the compiled Metal functions into `default.metallib` at the top
    /// of the app, as Xcode's MetalLink step does.
    fn link_metal(
        &mut self,
        functions: &[msl::metallib::Function],
        s: &Settings,
        app: &Path,
    ) -> Result<()> {
        let out = app.join("default.metallib");
        self.log(format!("MetalLink {}", out.display()));
        let lib = msl::metallib::write(functions, &Self::metal_target(s)?)?;
        std::fs::create_dir_all(app)?;
        std::fs::write(&out, lib).with_context(|| format!("writing {}", out.display()))?;
        Ok(())
    }

    fn compile_data_model(&mut self, input: &Path, app: &Path) -> Result<()> {
        let out = app.join(super::momc::mom_name(input));
        self.log(format!(
            "DataModelCompile {} {}",
            out.display(),
            input.display()
        ));
        match crate::momc::compile_xcdatamodel(input) {
            Ok(mom) => {
                std::fs::create_dir_all(app)?;
                std::fs::write(&out, mom).with_context(|| format!("writing {}", out.display()))?;
            }
            Err(e) => {
                let msg = format!("{}: {e:#}", input.display());
                self.unsupported("compile-data-model", "Core Data model", &msg);
            }
        }
        Ok(())
    }

    /// Compiles a `.xib` to `<name>.nib` in the app, as Xcode's
    /// CompileXIB step does.
    fn compile_xib(&mut self, input: &Path, s: &Settings, app: &Path) -> Result<()> {
        let name = input.file_stem().and_then(|n| n.to_str()).unwrap_or("View");
        let out = app.join(format!("{name}.nib"));
        self.log(format!("CompileXIB {}", input.display()));
        let module = s.get("PRODUCT_MODULE_NAME");
        if let Err(e) = crate::ibtool::compile_xib_file(input, &out, &module) {
            match crate::ibtool::as_unsupported(&e) {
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
                    self.gaps.push(g);
                    self.failed.push(format!("CompileXIB {}", input.display()));
                }
                None => return Err(e),
            }
        }
        Ok(())
    }

    fn copy_resources(&mut self, phase: &BuildPhase, s: &Settings, app: &Path) -> Result<()> {
        let catalogs: Vec<PathBuf> = phase
            .files
            .iter()
            // Icon Composer icons compile with the catalogs.
            .filter(|f| {
                matches!(
                    f.path.extension().and_then(|e| e.to_str()),
                    Some("xcassets" | "icon")
                )
            })
            .map(|f| f.path.clone())
            .collect();
        if !catalogs.is_empty() {
            self.compile_assets(catalogs, s, app)?;
        }
        for f in &phase.files {
            let ext = f.path.extension().and_then(|e| e.to_str()).unwrap_or("");
            match ext {
                "xcassets" | "icon" => continue,
                "storyboard" => {
                    self.compile_storyboard(&f.path, s, app)?;
                    continue;
                }
                "xib" => {
                    self.compile_xib(&f.path, s, app)?;
                    continue;
                }
                "xcstrings" | "xcprivacy" => {
                    // String catalogs and privacy manifests: not compiled yet.
                    if ext == "xcstrings" {
                        self.unsupported(
                            "compile-strings",
                            "string catalog",
                            &format!("compiling {}", f.path.display()),
                        );
                    } else {
                        let dest = app.join("PrivacyInfo.xcprivacy");
                        std::fs::copy(&f.path, dest)
                            .with_context(|| format!("copying {}", f.path.display()))?;
                    }
                    continue;
                }
                _ => {}
            }
            if f.isa == "PBXVariantGroup" {
                self.copy_localized(f, s, app)?;
                continue;
            }
            let name = f
                .path
                .file_name()
                .ok_or_else(|| anyhow!("resource without a name"))?;
            let dest = app.join(name);
            self.log(format!(
                "CpResource {} {}",
                f.path.display(),
                dest.display()
            ));
            copy_recursive(&f.path, &dest)
                .with_context(|| format!("copying resource {}", f.path.display()))?;
        }
        Ok(())
    }

    /// Copies or compiles each localization of a localized resource (a
    /// variant group) into its `<region>.lproj` folder in the bundle.
    fn copy_localized(&mut self, f: &FileRef, s: &Settings, app: &Path) -> Result<()> {
        for v in &f.variants {
            let region = v
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .filter(|n| n.ends_with(".lproj"));
            let Some(region) = region else {
                self.unsupported(
                    "copy-resources",
                    "localized resource outside an .lproj folder",
                    &format!("copying localized resource {}", v.display()),
                );
                continue;
            };
            let dest = app.join(region);
            std::fs::create_dir_all(&dest)?;
            match v.extension().and_then(|e| e.to_str()).unwrap_or("") {
                "storyboard" => self.compile_storyboard(v, s, &dest)?,
                ext @ ("strings" | "stringsdict") => {
                    let name = v
                        .file_name()
                        .ok_or_else(|| anyhow!("resource without a name"))?;
                    let out = dest.join(name);
                    self.log(format!("CopyStringsFile {} {}", out.display(), v.display()));
                    let encoding = s.get("STRINGS_FILE_OUTPUT_ENCODING");
                    if ext == "strings" {
                        compile_strings_file(v, &out, &encoding)?;
                    } else {
                        // Xcode writes .stringsdict files as binary plists too.
                        let d = plist::Value::from_file(v)
                            .with_context(|| format!("reading {}", v.display()))?;
                        d.to_file_binary(&out)
                            .with_context(|| format!("writing {}", out.display()))?;
                    }
                }
                "xib" | "xcstrings" => self.unsupported(
                    "copy-resources",
                    "localized strings and xibs",
                    &format!("compiling localized resource {}", v.display()),
                ),
                _ => {
                    let name = v
                        .file_name()
                        .ok_or_else(|| anyhow!("resource without a name"))?;
                    self.log(format!(
                        "CpResource {} {}",
                        v.display(),
                        dest.join(name).display()
                    ));
                    std::fs::copy(v, dest.join(name))
                        .with_context(|| format!("copying resource {}", v.display()))?;
                }
            }
        }
        Ok(())
    }

    /// Runs a shell script build phase with every build setting in its environment,
    /// as Xcode does.
    fn run_script(&mut self, phase: &BuildPhase, s: &Settings) -> Result<()> {
        if phase.run_only_for_deployment_postprocessing
            && s.get("ACTION") != "install"
            && s.get("ACTION") != "archive"
        {
            return Ok(());
        }
        let script = phase.shell_script.clone().unwrap_or_default();
        let shell = phase.shell_path.clone().unwrap_or_else(|| "/bin/sh".into());
        let name = phase.name.clone().unwrap_or_else(|| "Run Script".into());
        let temp = PathBuf::from(s.get("TARGET_TEMP_DIR"));
        std::fs::create_dir_all(&temp)?;
        let file = temp.join(format!(
            "Script-{}.sh",
            name.replace(|c: char| !c.is_ascii_alphanumeric(), "_")
        ));
        let (shell, program) = write_script(&shell, &script, &file)?;
        self.log(format!("PhaseScriptExecution {name} {}", file.display()));
        let mut cmd = Command::new(&program);
        cmd.arg(&file).current_dir(s.get("SRCROOT"));
        for k in s.keys() {
            cmd.env(&k, s.get(&k));
        }
        cmd.env("SCRIPT_INPUT_FILE_COUNT", "0")
            .env("SCRIPT_OUTPUT_FILE_COUNT", "0");
        let status = match cmd.status() {
            Ok(st) => st,
            Err(e) => {
                self.unsupported(
                    "run-script",
                    &format!("script shell {shell}"),
                    &format!("running script phase '{name}' with {program}: {e}"),
                );
                return Ok(());
            }
        };
        if !status.success() {
            let g = Gap::new(
                Kind::ToolFailure,
                TOOL,
                "run-script",
                "project",
                &format!("script phase {name}"),
                &format!("script phase '{name}' exited with {status}"),
            );
            eprintln!("error: {}", g.message);
            self.gaps.push(g);
            self.failed.push(format!("PhaseScriptExecution {name}"));
        }
        Ok(())
    }

    fn process_info_plist(&mut self, s: &Settings, app: &Path) -> Result<()> {
        let mut dict = plist::Dictionary::new();
        let file = s.get("INFOPLIST_FILE");
        if !file.is_empty() {
            let p = Path::new(&file);
            let p = if p.is_absolute() {
                p.to_path_buf()
            } else {
                PathBuf::from(s.get("SRCROOT")).join(p)
            };
            let v = plist::Value::from_file(&p)
                .with_context(|| format!("reading Info.plist {}", p.display()))?;
            dict = v
                .into_dictionary()
                .ok_or_else(|| anyhow!("{} is not a dictionary", p.display()))?;
        }
        let generate = s.bool("GENERATE_INFOPLIST_FILE");
        let set_default = |d: &mut plist::Dictionary, k: &str, v: plist::Value| {
            if !d.contains_key(k) {
                d.insert(k.to_string(), v);
            }
        };
        if generate || file.is_empty() {
            for key in s.keys() {
                if let Some(k) = key.strip_prefix("INFOPLIST_KEY_") {
                    let raw = s.get(&key);
                    match k {
                        // `*_Generation = YES` asks for a default value of that key.
                        "UILaunchScreen_Generation" => {
                            if raw == "YES" {
                                set_default(
                                    &mut dict,
                                    "UILaunchScreen",
                                    plist::Value::Dictionary(plist::Dictionary::new()),
                                );
                            }
                        }
                        "UIApplicationSceneManifest_Generation" => {
                            if raw == "YES" {
                                let mut m = plist::Dictionary::new();
                                m.insert(
                                    "UIApplicationSupportsMultipleScenes".into(),
                                    false.into(),
                                );
                                set_default(
                                    &mut dict,
                                    "UIApplicationSceneManifest",
                                    plist::Value::Dictionary(m),
                                );
                            }
                        }
                        _ => {
                            let v = info_value(k, &raw);
                            set_default(&mut dict, k, v);
                        }
                    }
                }
            }
            set_default(
                &mut dict,
                "CFBundleDevelopmentRegion",
                "$(DEVELOPMENT_LANGUAGE)".into(),
            );
            set_default(&mut dict, "CFBundleExecutable", "$(EXECUTABLE_NAME)".into());
            set_default(
                &mut dict,
                "CFBundleIdentifier",
                "$(PRODUCT_BUNDLE_IDENTIFIER)".into(),
            );
            set_default(&mut dict, "CFBundleInfoDictionaryVersion", "6.0".into());
            set_default(&mut dict, "CFBundleName", "$(PRODUCT_NAME)".into());
            set_default(
                &mut dict,
                "CFBundlePackageType",
                "$(PRODUCT_BUNDLE_PACKAGE_TYPE)".into(),
            );
            set_default(
                &mut dict,
                "CFBundleShortVersionString",
                "$(MARKETING_VERSION)".into(),
            );
            set_default(
                &mut dict,
                "CFBundleVersion",
                "$(CURRENT_PROJECT_VERSION)".into(),
            );
            set_default(&mut dict, "LSRequiresIPhoneOS", true.into());
        }
        let mut v = plist::Value::Dictionary(dict);
        expand_plist(&mut v, s);
        let mut dict = v.into_dictionary().unwrap_or_default();
        // Keys Xcode adds to every device build.
        dict.insert(
            "CFBundleSupportedPlatforms".into(),
            plist::Value::Array(vec![if s.get("PLATFORM_NAME") == "iphonesimulator" {
                "iPhoneSimulator".into()
            } else {
                "iPhoneOS".into()
            }]),
        );
        dict.insert("DTPlatformName".into(), s.get("PLATFORM_NAME").into());
        dict.insert("DTPlatformVersion".into(), s.get("SDK_VERSION").into());
        dict.insert("DTSDKName".into(), s.get("SDK_NAME").into());
        dict.insert(
            "DTCompiler".into(),
            "com.apple.compilers.llvm.clang.1_0".into(),
        );
        dict.insert(
            "MinimumOSVersion".into(),
            s.get("IPHONEOS_DEPLOYMENT_TARGET").into(),
        );
        let families: Vec<plist::Value> = s
            .get("TARGETED_DEVICE_FAMILY")
            .split(',')
            .filter_map(|f| f.trim().parse::<i64>().ok())
            .map(plist::Value::from)
            .collect();
        dict.insert("UIDeviceFamily".into(), plist::Value::Array(families));
        if s.get("PLATFORM_NAME") == "iphoneos"
            && !dict.contains_key("UIRequiredDeviceCapabilities")
        {
            dict.insert(
                "UIRequiredDeviceCapabilities".into(),
                plist::Value::Array(vec!["arm64".into()]),
            );
        }
        for (k, v) in std::mem::take(&mut self.extra_info) {
            dict.insert(k, v);
        }
        if !dict.contains_key("CFBundleExecutable") {
            dict.insert("CFBundleExecutable".into(), s.get("EXECUTABLE_NAME").into());
        }
        if dict
            .get("CFBundleIdentifier")
            .and_then(|v| v.as_string())
            .is_none_or(str::is_empty)
        {
            self.unsupported(
                "process-info-plist",
                "missing bundle identifier",
                "the app has no bundle identifier (set PRODUCT_BUNDLE_IDENTIFIER)",
            );
            bail!("missing bundle identifier");
        }
        let dest = app.join("Info.plist");
        self.log(format!(
            "ProcessInfoPlistFile {} {}",
            dest.display(),
            if file.is_empty() {
                "(generated)".into()
            } else {
                file
            }
        ));
        let v = plist::Value::Dictionary(dict);
        if s.get("INFOPLIST_OUTPUT_FORMAT") == "XML" || s.get("INFOPLIST_OUTPUT_FORMAT") == "xml" {
            v.to_file_xml(&dest)?;
        } else {
            v.to_file_binary(&dest)?;
        }
        Ok(())
    }

    /// Signs the app as Xcode's ProcessProductPackaging and CodeSign
    /// steps do: picks the identity and profile, embeds the profile as
    /// `embedded.mobileprovision`, writes the merged entitlements to
    /// `<product>.xcent`, and signs nested app extensions (each with its own
    /// profile and entitlements) and frameworks before the app.
    fn codesign(&mut self, s: &Settings, app: &Path) -> Result<()> {
        let spec = s.get("CODE_SIGN_IDENTITY");
        // Simulator builds carry their entitlements in the executable (see
        // the link step) and sign ad hoc without any.
        let simulator = s.get("PLATFORM_NAME") == "iphonesimulator";
        let ids = if simulator || spec.is_empty() || spec == "-" {
            Vec::new()
        } else {
            let ids = provisioning::identities();
            if ids.is_empty() {
                if !provisioning::keychain_is_empty() {
                    bail!(
                        "No signing certificate \"{spec}\" found: the identities in {} couldn't be read (see the warnings above).",
                        provisioning::keychain_dir().display()
                    );
                }
                eprintln!(
                    "warning: no signing identities are installed (see `banane signing import`); \
                     signing ad hoc instead of with \"{spec}\""
                );
            }
            ids
        };
        if ids.is_empty() {
            let entitlements = if simulator {
                None
            } else {
                entitlements_xml(s)?
            };
            sign(&SignRequest {
                path: app,
                identity: None,
                entitlements_xml: entitlements,
                identifier: None,
                nested: Vec::new(),
            })?;
            self.log(format!(
                "CodeSign {}\n    Signing Identity:     \"Sign to Run Locally\"",
                app.display()
            ));
            return Ok(());
        }
        let profiles = provisioning::profiles();
        let (identity, profile, ents) = plan_signing(s, &ids, &profiles, None)?;
        let mut nested = Vec::new();
        for e in self.extensions {
            let name = e.get("FULL_PRODUCT_NAME");
            let Some(rel) = ["PlugIns", "Extensions"]
                .iter()
                .map(|d| format!("{d}/{name}"))
                .find(|r| !name.is_empty() && app.join(r).is_dir())
            else {
                continue;
            };
            let (eid, eprofile, eents) = plan_signing(e, &ids, &profiles, Some(identity))?;
            if eid.sha1 != identity.sha1 {
                bail!(
                    "{name} would be signed with \"{}\" and the app with \"{}\"; they must match",
                    eid.name,
                    identity.name
                );
            }
            embed_profile(&app.join(&rel), &eprofile)?;
            write_xcent(e, &eents)?;
            nested.push(Nested {
                path: rel,
                entitlements_xml: Some(provisioning::to_xml(&eents)?),
            });
        }
        embed_profile(app, &profile)?;
        write_xcent(s, &ents)?;
        let used = sign(&SignRequest {
            path: app,
            identity: Some(identity),
            entitlements_xml: Some(provisioning::to_xml(&ents)?),
            identifier: None,
            nested,
        })?;
        self.log(format!(
            "CodeSign {}\n    Signing Identity:     \"{used}\"\n    Provisioning Profile: \"{}\"\n                          ({})",
            app.display(),
            profile.name,
            profile.uuid
        ));
        Ok(())
    }
}

/// The settings of each app extension target, to sign them inside the app
/// that embeds them.
fn extension_settings(
    project: &Project,
    configuration: &str,
    sdk: &Sdk,
    o: &Opts,
    action: &str,
) -> Vec<Settings> {
    let Ok(targets) = project.targets() else {
        return Vec::new();
    };
    targets
        .iter()
        .filter_map(|t| settings_for(project, t, configuration, sdk, o, action).ok())
        .filter(|s| {
            s.get("WRAPPER_EXTENSION") == "appex" || s.get("PRODUCT_TYPE").contains("extension")
        })
        .collect()
}

/// The identity, profile and entitlements for a target, from its build
/// settings, as Xcode chooses them. `identity`, when given, is preferred
/// (an extension is signed with its app's identity).
fn plan_signing<'a>(
    s: &Settings,
    ids: &'a [provisioning::Identity],
    profiles: &[Profile],
    identity: Option<&'a provisioning::Identity>,
) -> Result<(&'a provisioning::Identity, Profile, plist::Dictionary)> {
    let automatic = s.get("CODE_SIGN_STYLE") != "Manual";
    let req = provisioning::Request {
        bundle_id: s.get("PRODUCT_BUNDLE_IDENTIFIER"),
        identity: match identity {
            Some(i) => i.sha1.clone(),
            None => s.get("CODE_SIGN_IDENTITY"),
        },
        team: s.get("DEVELOPMENT_TEAM"),
        // Automatic signing picks the profile itself.
        profile_specifier: if automatic {
            String::new()
        } else {
            s.get("PROVISIONING_PROFILE_SPECIFIER")
        },
        profile_uuid: if automatic {
            String::new()
        } else {
            s.get("PROVISIONING_PROFILE")
        },
        kind: None,
        no_profile: false,
    };
    let choice = provisioning::choose(&req, ids, profiles)
        .with_context(|| format!("signing \"{}\"", s.get("TARGET_NAME")))?;
    let profile = choice.profile.ok_or_else(|| {
        anyhow!(
            "\"{}\" requires a provisioning profile",
            s.get("TARGET_NAME")
        )
    })?;
    let project = entitlements_dict(s, Some(&profile.app_id_prefix()))?;
    let ents = provisioning::signed_entitlements(
        project.as_ref(),
        &profile,
        &s.get("PRODUCT_BUNDLE_IDENTIFIER"),
    )
    .with_context(|| format!("signing \"{}\"", s.get("TARGET_NAME")))?;
    Ok((choice.identity, profile, ents))
}

fn embed_profile(bundle: &Path, profile: &Profile) -> Result<()> {
    std::fs::copy(&profile.path, bundle.join("embedded.mobileprovision"))
        .with_context(|| format!("embedding {}", profile.path.display()))?;
    Ok(())
}

/// Writes the entitlements a product is signed with to
/// `TARGET_TEMP_DIR/<product>.xcent`, where Xcode's
/// ProcessProductEntitlements step leaves them.
fn write_xcent(s: &Settings, ents: &plist::Dictionary) -> Result<()> {
    let temp = s.get("TARGET_TEMP_DIR");
    if temp.is_empty() {
        return Ok(());
    }
    let temp = PathBuf::from(temp);
    std::fs::create_dir_all(&temp)?;
    plist::Value::Dictionary(ents.clone())
        .to_file_xml(temp.join(format!("{}.xcent", s.get("FULL_PRODUCT_NAME"))))?;
    Ok(())
}

/// For a simulator build that's signed, writes each executable target's
/// entitlements to `<dir>/<EXECUTABLE_NAME>.xcent`, for banane's linker step
/// to put in `__TEXT,__entitlements`, as Xcode's simulator builds do.
/// Returns `dir` when it wrote any.
fn simulator_entitlements(
    project: &Project,
    configuration: &str,
    sdk: &Sdk,
    o: &Opts,
    action: &str,
    dir: &Path,
) -> Result<Option<PathBuf>> {
    let mut wrote = false;
    for target in project.targets()? {
        let s = settings_for(project, &target, configuration, sdk, o, action)?;
        if s.get("PLATFORM_NAME") != "iphonesimulator"
            || !s.bool("CODE_SIGNING_ALLOWED")
            || s.get("EXECUTABLE_NAME").is_empty()
        {
            continue;
        }
        if let Some(xml) = entitlements_xml(&s)? {
            std::fs::create_dir_all(dir)?;
            std::fs::write(dir.join(format!("{}.xcent", s.get("EXECUTABLE_NAME"))), xml)?;
            wrote = true;
        }
    }
    Ok(wrote.then(|| dir.to_path_buf()))
}

/// The target's `CODE_SIGN_ENTITLEMENTS` file with build settings expanded,
/// as XML, or `None` when it has none.
fn entitlements_xml(s: &Settings) -> Result<Option<String>> {
    match entitlements_dict(s, None)? {
        Some(d) => Ok(Some(provisioning::to_xml(&d)?)),
        None => Ok(None),
    }
}

/// The target's `CODE_SIGN_ENTITLEMENTS` file with build settings expanded.
/// `prefix` is the App ID prefix of the profile signing it, which
/// `$(AppIdentifierPrefix)` expands to (else `DEVELOPMENT_TEAM`).
fn entitlements_dict(s: &Settings, prefix: Option<&str>) -> Result<Option<plist::Dictionary>> {
    let ent_file = s.get("CODE_SIGN_ENTITLEMENTS");
    if ent_file.is_empty() {
        return Ok(None);
    }
    let p = Path::new(&ent_file);
    let p = if p.is_absolute() {
        p.to_path_buf()
    } else {
        PathBuf::from(s.get("SRCROOT")).join(p)
    };
    let mut v = plist::Value::from_file(&p)
        .with_context(|| format!("reading entitlements {}", p.display()))?;
    let mut es = entitlement_settings(s);
    if let Some(prefix) = prefix.filter(|p| !p.is_empty()) {
        es.set("AppIdentifierPrefix", format!("{prefix}."));
    }
    expand_plist(&mut v, &es);
    Ok(v.into_dictionary())
}

/// The architecture of one build pass: the first of `ARCHS` that banane
/// knows, or arm64.
fn arch(s: &Settings) -> Arch {
    s.list("ARCHS")
        .iter()
        .find_map(|a| Arch::parse(a))
        .unwrap_or(Arch::Arm64)
}

/// Whether a target must build with banane's own steps rather than Swift
/// Build: it has an architecture only Apple's ld64 links (armv6, armv7) and
/// a deployment target before iOS 6, where banane's steps link their own
/// `start` and ARC entry points. From iOS 6, Swift Build links them through
/// banane's linker, which hands them to ld64 (or says how to get it).
fn needs_own_steps(s: &Settings) -> bool {
    archs(s).iter().any(|a| a.linker() != Linker::Lld)
        && env::version_key(&s.get("IPHONEOS_DEPLOYMENT_TARGET")) < vec![6]
}

/// The architectures to build, one pass each. Device builds build every
/// device architecture in `ARCHS` into one universal binary
/// (`ARCHS = "armv7 arm64"`); the simulator builds one, as with Xcode's
/// ONLY_ACTIVE_ARCH.
fn archs(s: &Settings) -> Vec<Arch> {
    if s.get("PLATFORM_NAME") != "iphoneos" {
        return vec![arch(s)];
    }
    let listed = s.list("ARCHS");
    let v: Vec<Arch> = Arch::ALL
        .into_iter()
        .filter(|a| a.runs_on(false) && listed.iter().any(|l| l == a.name()))
        .collect();
    if v.is_empty() {
        vec![Arch::Arm64]
    } else {
        v
    }
}

/// An architecture an iOS release dropped can't target later releases
/// (clang refuses armv7 after iOS 10): say so in Xcode's terms first.
fn check_arch_deployment_target(s: &Settings) -> Result<()> {
    let target = s.get("IPHONEOS_DEPLOYMENT_TARGET");
    let a = arch(s);
    if let Some(last) = a.last_ios() {
        if env::version_key(&target) > vec![last, 99] {
            bail!(
                "{a} needs IPHONEOS_DEPLOYMENT_TARGET {last}.x or earlier (it is {target}); \
                 iOS {last} is the last to run {a}"
            );
        }
    }
    Ok(())
}

/// Converts an `INFOPLIST_KEY_*` setting value to a plist value.
fn info_value(key: &str, raw: &str) -> plist::Value {
    let list_keys = [
        "UISupportedInterfaceOrientations",
        "UISupportedInterfaceOrientations_iPad",
        "UISupportedInterfaceOrientations_iPhone",
        "UIRequiredDeviceCapabilities",
    ];
    if list_keys.contains(&key) {
        return plist::Value::Array(
            split_list(raw)
                .into_iter()
                .map(plist::Value::from)
                .collect(),
        );
    }
    match raw {
        "YES" => true.into(),
        "NO" => false.into(),
        _ => raw.into(),
    }
}

/// The settings entitlements expand with: the build settings plus what
/// Xcode adds for them, the team's identifier prefix (`AppIdentifierPrefix`,
/// `TeamIdentifierPrefix`: `DEVELOPMENT_TEAM` and a dot) and
/// `CFBundleIdentifier` (the product's bundle identifier), as in
/// `$(TeamIdentifierPrefix)$(CFBundleIdentifier)` for iCloud key-value
/// storage.
fn entitlement_settings(s: &Settings) -> Settings {
    let mut es = s.clone();
    let team = s.get("DEVELOPMENT_TEAM");
    let prefix = if team.is_empty() {
        String::new()
    } else {
        format!("{team}.")
    };
    for k in ["AppIdentifierPrefix", "TeamIdentifierPrefix"] {
        if s.get(k).is_empty() {
            es.set(k, prefix.clone());
        }
    }
    if s.get("CFBundleIdentifier").is_empty() {
        es.set("CFBundleIdentifier", s.get("PRODUCT_BUNDLE_IDENTIFIER"));
    }
    es
}

fn expand_plist(v: &mut plist::Value, s: &Settings) {
    match v {
        plist::Value::String(st) => {
            if st.contains('$') {
                *st = expand(s, st);
            }
        }
        plist::Value::Array(a) => a.iter_mut().for_each(|x| expand_plist(x, s)),
        plist::Value::Dictionary(d) => {
            for (_, x) in d.iter_mut() {
                expand_plist(x, s);
            }
        }
        _ => {}
    }
}

/// Copies a file or directory tree.
pub fn copy_tree(src: &Path, dest: &Path) -> Result<()> {
    copy_recursive(src, dest)
}

fn copy_recursive(src: &Path, dest: &Path) -> Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dest)?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            copy_recursive(&e.path(), &dest.join(e.file_name()))?;
        }
    } else {
        std::fs::copy(src, dest)?;
    }
    Ok(())
}

fn write_archive(path: &Path, app: &Path, s: &Settings, scheme: &str) -> Result<()> {
    let apps = path.join("Products/Applications");
    let _ = std::fs::remove_dir_all(path);
    std::fs::create_dir_all(&apps)?;
    std::fs::create_dir_all(path.join("dSYMs"))?;
    let name = app.file_name().ok_or_else(|| anyhow!("bad app path"))?;
    copy_recursive(app, &apps.join(name))?;
    copy_archive_dsyms(path, app, &s.get("DWARF_DSYM_FOLDER_PATH"))?;
    let info = plist::Value::from_file(app.join("Info.plist"))?;
    let get = |k: &str| {
        info.as_dictionary()
            .and_then(|d| d.get(k))
            .and_then(|v| v.as_string())
            .unwrap_or("")
            .to_string()
    };
    let mut props = plist::Dictionary::new();
    props.insert(
        "ApplicationPath".into(),
        format!("Applications/{}", name.to_string_lossy()).into(),
    );
    props.insert(
        "CFBundleIdentifier".into(),
        get("CFBundleIdentifier").into(),
    );
    props.insert(
        "CFBundleShortVersionString".into(),
        get("CFBundleShortVersionString").into(),
    );
    props.insert("CFBundleVersion".into(), get("CFBundleVersion").into());
    props.insert(
        "Architectures".into(),
        plist::Value::Array(vec!["arm64".into()]),
    );
    // What the app was signed with, as Xcode records it for the Organizer.
    let exe = app.join(get("CFBundleExecutable"));
    let sig = read_signature(&exe).ok().flatten();
    let identity = sig
        .as_ref()
        .and_then(|g| g.authorities.first().cloned())
        .unwrap_or_else(|| "-".into());
    props.insert("SigningIdentity".into(), identity.into());
    if let Some(team) = sig.as_ref().and_then(|g| g.team.clone()) {
        props.insert("Team".into(), team.into());
    }
    let mut d = plist::Dictionary::new();
    d.insert(
        "ApplicationProperties".into(),
        plist::Value::Dictionary(props),
    );
    d.insert("ArchiveVersion".into(), plist::Value::Integer(2.into()));
    d.insert(
        "CreationDate".into(),
        plist::Value::Date(std::time::SystemTime::now().into()),
    );
    d.insert("Name".into(), s.get("PRODUCT_NAME").into());
    d.insert("SchemeName".into(), scheme.into());
    plist::Value::Dictionary(d).to_file_xml(path.join("Info.plist"))?;
    Ok(())
}

/// Copies the dSYMs of what the archive holds into its `dSYMs/`, as Xcode
/// does: the app's, and those of the bundles embedded in its `PlugIns/`,
/// `Extensions/` and `Frameworks/`. A host tool's or static library's dSYM
/// in the same folder isn't part of the product, so it stays out.
fn copy_archive_dsyms(path: &Path, app: &Path, folder: &str) -> Result<()> {
    let folder = if folder.is_empty() {
        app.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        PathBuf::from(folder)
    };
    let mut names = vec![app
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default()];
    for sub in ["PlugIns", "Extensions", "Frameworks"] {
        if let Ok(entries) = std::fs::read_dir(app.join(sub)) {
            names.extend(entries.flatten().map(|e| e.file_name()));
        }
    }
    for name in names {
        let mut dsym = name.clone();
        dsym.push(".dSYM");
        let from = folder.join(&dsym);
        if from.is_dir() {
            copy_recursive(&from, &path.join("dSYMs").join(&dsym))?;
        }
    }
    Ok(())
}

fn export_archive(o: &Opts) -> Result<u8> {
    let archive = o
        .archive_path
        .clone()
        .ok_or_else(|| anyhow!("-exportArchive requires -archivePath"))?;
    let export = o
        .export_path
        .clone()
        .ok_or_else(|| anyhow!("-exportArchive requires -exportPath"))?;
    let options = match &o.export_options {
        Some(p) => plist::Value::from_file(p)
            .with_context(|| format!("reading {}", p.display()))?
            .into_dictionary()
            .ok_or_else(|| anyhow!("{} is not a dictionary", p.display()))?,
        None => plist::Dictionary::new(),
    };
    let info = plist::Value::from_file(archive.join("Info.plist"))
        .with_context(|| format!("{} is not an archive", archive.display()))?;
    let app_rel = info
        .as_dictionary()
        .and_then(|d| d.get("ApplicationProperties"))
        .and_then(|p| p.as_dictionary())
        .and_then(|p| p.get("ApplicationPath"))
        .and_then(|p| p.as_string())
        .ok_or_else(|| anyhow!("{} has no application", archive.display()))?
        .to_string();
    let app = archive.join("Products").join(&app_rel);
    let name = app
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("App")
        .to_string();
    std::fs::create_dir_all(&export)?;
    let staging = export.join(".banane-export");
    let _ = std::fs::remove_dir_all(&staging);
    let payload_app = staging.join("Payload").join(app.file_name().unwrap());
    copy_recursive(&app, &payload_app)?;
    let summary = resign_for_export(&payload_app, &options)?;
    let ipa = export.join(format!("{name}.ipa"));
    crate::archive::zip_tree(&staging, "", &ipa)?;
    let _ = std::fs::remove_dir_all(&staging);
    if !options.is_empty() {
        plist::Value::Dictionary(options.clone())
            .to_file_xml(export.join("ExportOptions.plist"))?;
    }
    if let Some(summary) = summary {
        let mut d = plist::Dictionary::new();
        d.insert(
            format!("{name}.ipa"),
            plist::Value::Array(vec![summary.into()]),
        );
        plist::Value::Dictionary(d).to_file_xml(export.join("DistributionSummary.plist"))?;
    }
    println!(
        "Exported {name} to: {}\n** EXPORT SUCCEEDED **\n",
        export.display()
    );
    Ok(0)
}

/// Re-signs an archived app for an export `method`, as Xcode's export
/// does: each bundle (the app, then its extensions) gets a profile of the
/// method's kind (`provisioningProfiles` maps bundle identifiers to profile
/// names or UUIDs; otherwise the newest that fits), the certificate
/// `signingCertificate` names (by default "Apple Distribution", or "Apple
/// Development" for development), and its built entitlements moved to the
/// new profile. Returns the DistributionSummary.plist entry, or `None`
/// when no identities are installed and the app is packaged as archived.
fn resign_for_export(app: &Path, options: &plist::Dictionary) -> Result<Option<plist::Dictionary>> {
    let opt = |k: &str| {
        options
            .get(k)
            .and_then(|v| v.as_string())
            .unwrap_or("")
            .to_string()
    };
    let method = match opt("method").as_str() {
        "" => "app-store-connect".to_string(),
        m => m.to_string(),
    };
    let kind = provisioning::ProfileKind::from_method(&method).ok_or_else(|| {
        anyhow!("exportOptionsPlist error for key \"method\": unknown method \"{method}\"")
    })?;
    let ids = provisioning::identities();
    if ids.is_empty() && !provisioning::keychain_is_empty() {
        bail!(
            "No signing certificate found for exporting {}: the identities in {} couldn't be read (see the warnings above).",
            app.display(),
            provisioning::keychain_dir().display()
        );
    }
    if ids.is_empty() {
        eprintln!(
            "warning: no signing identities are installed (see `banane signing import`); exporting {} as archived",
            app.display()
        );
        return Ok(None);
    }
    let profiles = provisioning::profiles();
    let certificate = match opt("signingCertificate").as_str() {
        "" if kind == provisioning::ProfileKind::Development => "Apple Development".to_string(),
        "" => "Apple Distribution".to_string(),
        c => c.to_string(),
    };
    let mapping = options
        .get("provisioningProfiles")
        .and_then(|v| v.as_dictionary())
        .cloned()
        .unwrap_or_default();
    let bundle_id_of = |b: &Path| -> Result<String> {
        Ok(plist::Value::from_file(b.join("Info.plist"))?
            .as_dictionary()
            .and_then(|d| d.get("CFBundleIdentifier"))
            .and_then(|v| v.as_string())
            .unwrap_or("")
            .to_string())
    };
    let exe_of = |b: &Path| -> Result<PathBuf> {
        let info = plist::Value::from_file(b.join("Info.plist"))?;
        Ok(b.join(
            info.as_dictionary()
                .and_then(|d| d.get("CFBundleExecutable"))
                .and_then(|v| v.as_string())
                .unwrap_or(""),
        ))
    };
    let archived = read_signature(&exe_of(app)?).ok().flatten();
    let team = match opt("teamID").as_str() {
        "" => archived
            .as_ref()
            .and_then(|s| s.team.clone())
            .unwrap_or_default(),
        t => t.to_string(),
    };
    // The app first, then its extensions, which must use its identity.
    let mut bundles = vec![String::new()];
    for dir in ["PlugIns", "Extensions"] {
        if let Ok(rd) = std::fs::read_dir(app.join(dir)) {
            let mut v: Vec<String> = rd
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|x| x == "appex"))
                .map(|e| format!("{dir}/{}", e.file_name().to_string_lossy()))
                .collect();
            v.sort();
            bundles.extend(v);
        }
    }
    let mut identity: Option<&provisioning::Identity> = None;
    let mut main_ents = None;
    let mut main_profile = None;
    let mut nested = Vec::new();
    for rel in &bundles {
        let dir = if rel.is_empty() {
            app.to_path_buf()
        } else {
            app.join(rel)
        };
        let bundle_id = bundle_id_of(&dir)?;
        let req = provisioning::Request {
            bundle_id: bundle_id.clone(),
            identity: identity
                .map(|i| i.sha1.clone())
                .unwrap_or_else(|| certificate.clone()),
            team: team.clone(),
            profile_specifier: mapping
                .get(&bundle_id)
                .and_then(|v| v.as_string())
                .unwrap_or("")
                .to_string(),
            profile_uuid: String::new(),
            kind: Some(kind),
            no_profile: false,
        };
        let choice = provisioning::choose(&req, &ids, &profiles)
            .with_context(|| format!("exporting {bundle_id} for {method}"))?;
        let profile = choice
            .profile
            .ok_or_else(|| anyhow!("no profile for {bundle_id}"))?;
        identity.get_or_insert(choice.identity);
        let built = read_signature(&exe_of(&dir)?)
            .ok()
            .flatten()
            .and_then(|s| s.entitlements_xml)
            .and_then(|x| plist::Value::from_reader_xml(x.as_bytes()).ok())
            .and_then(|v| v.into_dictionary())
            .unwrap_or_default();
        let ents = provisioning::export_entitlements(&built, &profile, &bundle_id)?;
        embed_profile(&dir, &profile)?;
        if rel.is_empty() {
            main_ents = Some(ents);
            main_profile = Some(profile);
        } else {
            nested.push(Nested {
                path: rel.clone(),
                entitlements_xml: Some(provisioning::to_xml(&ents)?),
            });
        }
    }
    let identity = identity.ok_or_else(|| anyhow!("no identity"))?;
    let ents = main_ents.unwrap_or_default();
    let profile = main_profile.ok_or_else(|| anyhow!("no profile"))?;
    sign(&SignRequest {
        path: app,
        identity: Some(identity),
        entitlements_xml: Some(provisioning::to_xml(&ents)?),
        identifier: None,
        nested,
    })?;
    let mut cert = plist::Dictionary::new();
    cert.insert("SHA1".into(), identity.sha1.clone().into());
    cert.insert(
        "type".into(),
        identity.name.split(':').next().unwrap_or("").into(),
    );
    let mut prof = plist::Dictionary::new();
    prof.insert("name".into(), profile.name.clone().into());
    prof.insert("UUID".into(), profile.uuid.clone().into());
    let mut d = plist::Dictionary::new();
    d.insert("certificate".into(), cert.into());
    d.insert("entitlements".into(), ents.into());
    d.insert(
        "name".into(),
        app.file_name()
            .unwrap()
            .to_string_lossy()
            .to_string()
            .into(),
    );
    d.insert("profile".into(), prof.into());
    d.insert("team".into(), {
        let mut t = plist::Dictionary::new();
        t.insert("id".into(), profile.team().into());
        t.insert("name".into(), profile.team_name.clone().into());
        t.into()
    });
    Ok(Some(d))
}

/// The library in an XCFramework for a platform (`ios`), variant
/// (`simulator`, or `None` for devices) and architecture, from its Info.plist.
fn xcframework_library(
    dir: &Path,
    platform: &str,
    variant: Option<&str>,
    arch: &str,
) -> Result<Option<PathBuf>> {
    let info = plist::Value::from_file(dir.join("Info.plist"))?;
    let libs = info
        .as_dictionary()
        .and_then(|d| d.get("AvailableLibraries"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("no AvailableLibraries"))?;
    for lib in libs.iter().filter_map(|l| l.as_dictionary()) {
        let get = |k: &str| lib.get(k).and_then(|v| v.as_string());
        let archs = lib
            .get("SupportedArchitectures")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_string()).collect::<Vec<_>>())
            .unwrap_or_default();
        if get("SupportedPlatform") == Some(platform)
            && get("SupportedPlatformVariant") == variant
            && archs.contains(&arch)
        {
            let (Some(id), Some(path)) = (get("LibraryIdentifier"), get("LibraryPath")) else {
                bail!("a library without LibraryIdentifier or LibraryPath");
            };
            return Ok(Some(dir.join(id).join(path)));
        }
    }
    Ok(None)
}

/// Compiles a `.strings` file as Xcode's CopyStringsFile does: reads it as
/// UTF-8 or UTF-16 (with a byte order mark), checks it, and writes it in
/// `STRINGS_FILE_OUTPUT_ENCODING`. That is a binary plist on iOS unless a
/// project asks for text, which is written as UTF-16 with a byte order mark,
/// or UTF-8 when asked for by name.
fn compile_strings_file(src: &Path, dest: &Path, encoding: &str) -> Result<()> {
    let bytes = std::fs::read(src).with_context(|| format!("reading {}", src.display()))?;
    let text = decode_strings(&bytes)
        .ok_or_else(|| anyhow!("{}: not UTF-8 or UTF-16 text", src.display()))?;
    let entries =
        openstep_plist::parse_strings(&text).map_err(|e| anyhow!("{}: {e}", src.display()))?;
    let out = match encoding.to_ascii_lowercase().as_str() {
        "" | "binary" => {
            let dict: plist::Dictionary = entries
                .into_iter()
                .map(|(k, v)| (k, plist::Value::String(v)))
                .collect();
            let mut buf = Vec::new();
            plist::Value::Dictionary(dict).to_writer_binary(&mut buf)?;
            buf
        }
        "utf-8" | "utf8" | "4" => text.into_bytes(),
        // "UTF-16", NSUnicodeStringEncoding (10) and anything else.
        _ => {
            let mut buf = vec![0xff, 0xfe];
            for u in text.trim_start_matches('\u{feff}').encode_utf16() {
                buf.extend_from_slice(&u.to_le_bytes());
            }
            buf
        }
    };
    std::fs::write(dest, out).with_context(|| format!("writing {}", dest.display()))
}

/// Decodes a text file in UTF-8 (with or without a byte order mark) or
/// UTF-16 with a byte order mark, as Xcode accepts for `.strings` files.
fn decode_strings(bytes: &[u8]) -> Option<String> {
    let utf16 = |b: &[u8], le: bool| {
        let units: Vec<u16> = b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| {
                if le {
                    u16::from_le_bytes(c)
                } else {
                    u16::from_be_bytes(c)
                }
            })
            .collect();
        String::from_utf16(&units).ok()
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => utf16(rest, true),
        [0xfe, 0xff, rest @ ..] => utf16(rest, false),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8(rest.to_vec()).ok(),
        _ => String::from_utf8(bytes.to_vec()).ok(),
    }
}

/// The concurrency settings of Xcode's new-project template as swiftc
/// flags, in the order Xcode 27.2 passes them: the default actor isolation,
/// then the upcoming features that approachable concurrency and the
/// per-feature settings turn on. `swift_major` is the language mode.
fn swift_language_flags(get: impl Fn(&str) -> String, swift_major: &str) -> Vec<String> {
    let mut flags = Vec::new();
    if get("SWIFT_DEFAULT_ACTOR_ISOLATION") == "MainActor" {
        flags.push("-default-isolation=MainActor".to_string());
    }
    let mut features: Vec<&str> = Vec::new();
    if get("SWIFT_APPROACHABLE_CONCURRENCY") == "YES" {
        // Swift 6 mode already has the first three.
        if swift_major.parse::<u32>().unwrap_or(5) < 6 {
            features.extend([
                "DisableOutwardActorInference",
                "InferSendableFromCaptures",
                "GlobalActorIsolatedTypesUsability",
            ]);
        }
    }
    if get("SWIFT_UPCOMING_FEATURE_MEMBER_IMPORT_VISIBILITY") == "YES" {
        features.push("MemberImportVisibility");
    }
    if get("SWIFT_APPROACHABLE_CONCURRENCY") == "YES" {
        features.extend([
            "InferIsolatedConformances",
            "NonisolatedNonsendingByDefault",
        ]);
    }
    for f in features {
        flags.extend(["-enable-upcoming-feature".to_string(), f.to_string()]);
    }
    flags
}

#[cfg(test)]
mod swift_flags_tests {
    use super::swift_language_flags;

    #[test]
    fn passes_the_template_concurrency_settings_as_xcode_does() {
        let template = |k: &str| {
            match k {
                "SWIFT_DEFAULT_ACTOR_ISOLATION" => "MainActor",
                "SWIFT_APPROACHABLE_CONCURRENCY" => "YES",
                "SWIFT_UPCOMING_FEATURE_MEMBER_IMPORT_VISIBILITY" => "YES",
                _ => "",
            }
            .to_string()
        };
        // apps/hello-swiftui's reference build in pommelabs/conformance.
        assert_eq!(
            swift_language_flags(template, "5").join(" "),
            "-default-isolation=MainActor \
             -enable-upcoming-feature DisableOutwardActorInference \
             -enable-upcoming-feature InferSendableFromCaptures \
             -enable-upcoming-feature GlobalActorIsolatedTypesUsability \
             -enable-upcoming-feature MemberImportVisibility \
             -enable-upcoming-feature InferIsolatedConformances \
             -enable-upcoming-feature NonisolatedNonsendingByDefault"
        );
        assert_eq!(
            swift_language_flags(template, "6").len(),
            1 + 2 * 3,
            "Swift 6 already has three of the features"
        );
        assert!(swift_language_flags(|_| String::new(), "5").is_empty());
    }
}

#[cfg(test)]
mod xcframework_tests {
    use super::{entitlement_settings, expand_plist, xcframework_library, Settings};
    use std::path::Path;

    #[test]
    fn entitlements_expand_the_team_prefix_and_bundle_identifier() {
        let mut s = Settings::new();
        s.set("DEVELOPMENT_TEAM", "ABCDE12345");
        s.set("PRODUCT_BUNDLE_IDENTIFIER", "dev.example.game");
        let mut v = plist::Value::String("$(TeamIdentifierPrefix)$(CFBundleIdentifier)".into());
        expand_plist(&mut v, &entitlement_settings(&s));
        assert_eq!(v.as_string(), Some("ABCDE12345.dev.example.game"));
    }

    #[test]
    fn picks_the_library_for_the_platform_and_arch() {
        let dir =
            std::env::temp_dir().join(format!("banane-xcfw-{}.xcframework", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lib = |id: &str, archs: &[&str], variant: Option<&str>| {
            let mut d = plist::Dictionary::new();
            d.insert("LibraryIdentifier".into(), id.into());
            d.insert("LibraryPath".into(), "libgodot.a".into());
            d.insert("SupportedPlatform".into(), "ios".into());
            d.insert(
                "SupportedArchitectures".into(),
                plist::Value::Array(archs.iter().map(|&a| a.into()).collect()),
            );
            if let Some(v) = variant {
                d.insert("SupportedPlatformVariant".into(), v.into());
            }
            plist::Value::Dictionary(d)
        };
        let mut info = plist::Dictionary::new();
        info.insert(
            "AvailableLibraries".into(),
            plist::Value::Array(vec![
                lib("ios-arm64", &["arm64"], None),
                lib(
                    "ios-arm64_x86_64-simulator",
                    &["arm64", "x86_64"],
                    Some("simulator"),
                ),
            ]),
        );
        plist::Value::Dictionary(info)
            .to_file_xml(dir.join("Info.plist"))
            .unwrap();
        let rel =
            |p: Option<std::path::PathBuf>| p.map(|p| p.strip_prefix(&dir).unwrap().to_path_buf());
        assert_eq!(
            rel(xcframework_library(&dir, "ios", None, "arm64").unwrap()).as_deref(),
            Some(Path::new("ios-arm64/libgodot.a"))
        );
        assert_eq!(
            rel(xcframework_library(&dir, "ios", Some("simulator"), "x86_64").unwrap()).as_deref(),
            Some(Path::new("ios-arm64_x86_64-simulator/libgodot.a"))
        );
        assert_eq!(
            xcframework_library(&dir, "ios", None, "x86_64").unwrap(),
            None
        );
        assert_eq!(
            xcframework_library(&dir, "xros", None, "arm64").unwrap(),
            None
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod strings_tests {
    use super::{compile_strings_file, decode_strings};

    #[test]
    fn decodes_utf8_and_utf16() {
        assert_eq!(decode_strings(b"a = b;").as_deref(), Some("a = b;"));
        assert_eq!(decode_strings(b"\xef\xbb\xbfa;").as_deref(), Some("a;"));
        assert_eq!(
            decode_strings(&[0xff, 0xfe, b'a', 0, b';', 0]).as_deref(),
            Some("a;")
        );
        assert_eq!(
            decode_strings(&[0xfe, 0xff, 0, b'a', 0, b';']).as_deref(),
            Some("a;")
        );
        assert_eq!(decode_strings(&[0xff, 0xff]), None);
    }

    #[test]
    fn compiles_to_a_binary_plist_by_default() {
        let dir = std::env::temp_dir().join(format!("banane-strings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("InfoPlist.strings");
        std::fs::write(
            &src,
            "/* Localized versions of Info.plist keys */\n\"CFBundleDisplayName\" = \"Hello\";\n",
        )
        .unwrap();
        let out = dir.join("out.strings");
        compile_strings_file(&src, &out, "").unwrap();
        let v = plist::Value::from_file(&out).unwrap();
        assert!(std::fs::read(&out).unwrap().starts_with(b"bplist00"));
        assert_eq!(
            v.as_dictionary()
                .unwrap()
                .get("CFBundleDisplayName")
                .and_then(|v| v.as_string()),
            Some("Hello")
        );
        compile_strings_file(&src, &out, "UTF-16").unwrap();
        assert!(std::fs::read(&out)
            .unwrap()
            .starts_with(&[0xff, 0xfe, b'/', 0]));
        std::fs::write(&src, "\"unterminated").unwrap();
        assert!(compile_strings_file(&src, &out, "").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod args_tests {
    use super::parse_args;

    fn parse(extra: &[&str]) -> super::Opts {
        let mut args = vec!["xcodebuild".to_string()];
        args.extend(extra.iter().map(|s| s.to_string()));
        parse_args(&args).unwrap()
    }

    #[test]
    fn continue_building_after_errors_as_xcode_takes_it() {
        assert!(!parse(&["build"]).continue_after_errors);
        assert!(
            parse(&["-IDEBuildingContinueBuildingAfterErrors=YES", "build"]).continue_after_errors
        );
        assert!(
            parse(&["-IDEBuildingContinueBuildingAfterErrors", "YES", "build"])
                .continue_after_errors
        );
        assert!(
            !parse(&["-IDEBuildingContinueBuildingAfterErrors=NO", "build"]).continue_after_errors
        );
        // Not mistaken for a build setting.
        assert!(parse(&["-IDEBuildingContinueBuildingAfterErrors=YES"])
            .overrides
            .is_empty());
    }

    #[test]
    fn flutter_archive_options_on_macos() {
        // flutter build ipa on macOS (Flutter 3.50, Xcode 26 and later).
        let o = parse(&[
            "-clonedSourcePackagesDirPath",
            "build/ios/SourcePackages",
            "-skipPackagePluginValidation",
            "-skipPackageSignatureValidation",
            "-resultBundlePath",
            "/tmp/result",
            "-resultBundleVersion",
            "3",
            "-archivePath",
            "build/ios/archive/Runner",
            "archive",
        ]);
        assert_eq!(o.actions, ["archive"]);
        assert!(o.overrides.is_empty());
        assert_eq!(
            super::archive_path(&o, "Runner"),
            std::path::Path::new("build/ios/archive/Runner.xcarchive")
        );
    }

    #[test]
    fn archive_path_gets_xcarchive_as_xcode_adds_it() {
        let path = |a: &[&str]| super::archive_path(&parse(a), "App");
        assert_eq!(
            path(&["-archivePath", "out/A.xcarchive"]),
            std::path::Path::new("out/A.xcarchive")
        );
        assert_eq!(
            path(&["-archivePath", "out/A.v2"]),
            std::path::Path::new("out/A.v2.xcarchive")
        );
        assert_eq!(path(&["-scheme", "S"]), std::path::Path::new("S.xcarchive"));
        assert_eq!(path(&[]), std::path::Path::new("App.xcarchive"));
    }
}

#[cfg(test)]
mod archive_dsym_tests {
    use super::copy_archive_dsyms;

    #[test]
    fn archives_the_app_and_embedded_bundle_dsyms_only() {
        let dir = std::env::temp_dir().join(format!("banane-dsym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let products = dir.join("Products");
        let app = products.join("App.app");
        std::fs::create_dir_all(app.join("Extensions/Helper.appex")).unwrap();
        for d in ["App.app.dSYM", "Helper.appex.dSYM", "HostTool.dSYM"] {
            std::fs::create_dir_all(products.join(d).join("Contents")).unwrap();
        }
        let archive = dir.join("App.xcarchive");
        std::fs::create_dir_all(archive.join("dSYMs")).unwrap();
        copy_archive_dsyms(&archive, &app, "").unwrap();
        let mut got: Vec<_> = std::fs::read_dir(archive.join("dSYMs"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        got.sort();
        assert_eq!(got, ["App.app.dSYM", "Helper.appex.dSYM"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
