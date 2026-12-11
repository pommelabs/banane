//! Swift packages: resolving a workspace's package references with SwiftPM,
//! and reading the packages' PIF for Swift Build.
//!
//! Xcode resolves packages itself and builds their PIF with SwiftPM's
//! library. banane writes a root package that depends on every package the
//! workspace refers to, and lets the toolchain's `swift build` resolve it
//! (into `SourcePackages/checkouts`, as Xcode does) and write the PIF
//! (`SourcePackages/manifest.pif`). The root package's own project is then
//! dropped, and the rest is appended to the workspace's PIF.

use crate::env::Toolchain;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use xcodeproj::packages::{PackageRef, PackageSource, Requirement, TREE_PACKAGE};
use xcodeproj::pif::Packages;
use xcodeproj::Project;

const ROOT: &str = "BananeWorkspacePackages";

/// Resolves the packages the projects refer to. `resolved_file` is where
/// Xcode keeps `Package.resolved` for the workspace.
pub fn resolve(
    projects: &[&Project],
    resolved_file: &Path,
    source_packages: &Path,
    tc: &Toolchain,
    quiet: bool,
) -> Result<Packages> {
    let mut refs: Vec<PackageRef> = Vec::new();
    let mut products: Vec<(String, String)> = Vec::new();
    let mut tree: HashSet<String> = HashSet::new();
    for p in projects {
        tree.extend(p.tree_packages().into_iter().map(|r| r.identity));
        for r in p.package_references()? {
            if !refs.iter().any(|x| x.identity == r.identity) {
                refs.push(r);
            }
        }
        for pp in p.package_products()? {
            if !products.contains(&pp) {
                products.push(pp);
            }
        }
    }
    if refs.is_empty() {
        return Ok(Packages::default());
    }

    let root = source_packages.join(ROOT);
    std::fs::create_dir_all(root.join("Sources"))?;
    std::fs::write(root.join("Sources/Root.swift"), "")?;
    std::fs::write(root.join("Package.swift"), manifest(&refs, &products))?;
    let root_resolved = root.join("Package.resolved");
    if resolved_file.is_file() {
        std::fs::copy(resolved_file, &root_resolved)?;
    }

    if !quiet {
        println!("Resolve Package Graph\n");
    }
    let pif = package_graph_pif(&root, source_packages, tc)?;
    // Like Xcode, record the resolved versions for the workspace.
    if !resolved_file.exists() && root_resolved.is_file() {
        if let Some(dir) = resolved_file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::copy(&root_resolved, resolved_file)?;
    }

    from_pif(pif, &root, &tree)
}

/// Resolves the package at `package` with the toolchain's `swift build`
/// into `scratch` (checkouts and all) and returns the PIF SwiftPM writes for
/// it and its dependencies, in the shape Xcode's own copy of SwiftPM's PIF
/// builder gives: dynamic library products are frameworks.
pub fn package_graph_pif(package: &Path, scratch: &Path, tc: &Toolchain) -> Result<Vec<Value>> {
    let swift_build = tc
        .swiftc
        .as_ref()
        .and_then(|s| s.parent())
        .map(|d| d.join(crate::engine::exe("swift-build")))
        .filter(|p| p.is_file())
        .ok_or_else(|| anyhow!("Swift packages need a Swift toolchain with swift-build (banane toolchain use-swift DIR)"))?;
    let pif_path = scratch.join("manifest.pif");
    let _ = std::fs::remove_file(&pif_path);
    // SwiftPM writes the PIF while planning, before it looks for the
    // target. Naming a target that doesn't exist stops it there, so nothing
    // is built for the host.
    let out = Command::new(&swift_build)
        .arg("--package-path")
        .arg(package)
        .arg("--scratch-path")
        .arg(scratch)
        .arg("--experimental-build-dylibs-as-frameworks")
        .args(["--target", "__banane_no_such_target__"])
        .output()
        .with_context(|| format!("running {}", swift_build.display()))?;
    if !pif_path.is_file() {
        bail!(
            "resolving Swift packages failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let pif: Vec<Value> = serde_json::from_slice(&std::fs::read(&pif_path)?)
        .with_context(|| format!("reading {}", pif_path.display()))?;
    build_plugin_tools(&pif, scratch, &swift_build)?;
    Ok(pif)
}

/// The host tools that build-tool plugins run, as (tool, path) pairs: the
/// words of each custom task's command line that lie in SwiftPM's own host
/// products directory (`<scratch>/out/Products/<configuration>`). On macOS
/// the tool isn't the first word: SwiftPM runs it through
/// `sandbox-exec -p <profile>`.
/// SwiftPM evaluates the plugins while it writes the PIF and expects these
/// tools to be built there for the host; Swift Build, which builds for the
/// app's platform, never builds them.
fn plugin_tools(pif: &[Value], scratch: &Path) -> Vec<(String, PathBuf)> {
    let products = scratch.join("out").join("Products");
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for o in pif.iter().filter(|o| o["type"] == "target") {
        for task in o["contents"]["customTasks"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let words = task["commandLine"].as_array().into_iter().flatten();
            let Some(path) = words
                .filter_map(Value::as_str)
                .map(PathBuf::from)
                .find(|p| p.starts_with(&products))
            else {
                continue;
            };
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let name = name.strip_suffix(".exe").unwrap_or(name).to_string();
            if !out.iter().any(|(_, p)| *p == path) {
                out.push((name, path));
            }
        }
    }
    out
}

/// The directory of the package whose target is named `target`.
fn package_of_target(pif: &[Value], target: &str) -> Option<PathBuf> {
    let signature = pif
        .iter()
        .filter(|o| o["type"] == "target")
        .find(|o| o["contents"]["name"] == target)?["signature"]
        .as_str()?
        .to_string();
    pif.iter()
        .filter(|o| o["type"] == "project")
        .find(|o| {
            o["contents"]["targets"]
                .as_array()
                .is_some_and(|t| t.iter().any(|t| t.as_str() == Some(&signature)))
        })
        .and_then(|o| o["contents"]["projectDirectory"].as_str())
        .map(PathBuf::from)
}

/// Builds the host tools that build-tool plugins run ([`plugin_tools`]) with
/// the toolchain's `swift build`, in their own package, and puts each where
/// the plugin's command expects it.
fn build_plugin_tools(pif: &[Value], scratch: &Path, swift_build: &Path) -> Result<()> {
    for (tool, dest) in plugin_tools(pif, scratch) {
        let Some(package) = package_of_target(pif, &tool) else {
            bail!("a package plugin runs {tool}, which no package in the graph builds");
        };
        let host = scratch.join("host-tools");
        let run = |extra: &[&str]| {
            Command::new(swift_build)
                .arg("--package-path")
                .arg(&package)
                .arg("--scratch-path")
                .arg(&host)
                .args(["--product", &tool])
                .args(extra)
                .output()
                .with_context(|| format!("running {}", swift_build.display()))
        };
        let out = run(&[])?;
        if !out.status.success() {
            bail!(
                "building the package plugin tool {tool} for the host failed:\n{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let bin = run(&["--show-bin-path"])?;
        let bin = PathBuf::from(String::from_utf8_lossy(&bin.stdout).trim());
        let built = bin.join(crate::engine::exe(&tool));
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::copy(&built, &dest)
            .with_context(|| format!("copying {} to {}", built.display(), dest.display()))?;
    }
    Ok(())
}

/// The GUID of the target `xcodebuild -scheme NAME` builds in a package
/// opened on its own: Xcode makes a scheme for each library product, named
/// after it, and one for each target.
pub fn scheme_target(pif: &[Value], package: &Path, scheme: &str) -> Result<String> {
    let package = crate::env::canonicalize(package).unwrap_or_else(|_| package.to_path_buf());
    let mut ours: HashSet<String> = HashSet::new();
    for o in pif {
        let c = &o["contents"];
        if o["type"] == "project" {
            let dir = PathBuf::from(c["projectDirectory"].as_str().unwrap_or(""));
            if crate::env::canonicalize(&dir).unwrap_or(dir) == package {
                for t in c["targets"].as_array().into_iter().flatten() {
                    ours.insert(t.as_str().unwrap_or("").to_string());
                }
            }
        }
    }
    let targets: Vec<&Value> = pif
        .iter()
        .filter(|o| o["type"] == "target")
        .filter(|o| ours.contains(o["signature"].as_str().unwrap_or("")))
        .map(|o| &o["contents"])
        .collect();
    let product = format!("{scheme}-product");
    targets
        .iter()
        .find(|c| c["name"] == product.as_str())
        .or_else(|| targets.iter().find(|c| c["name"] == scheme))
        .and_then(|c| c["guid"].as_str())
        .map(str::to_string)
        .ok_or_else(|| {
            anyhow!(
                "the package at {} does not contain a scheme named {scheme}",
                package.display()
            )
        })
}

/// Keeps the dependency packages' projects and targets, and maps their
/// products to GUIDs. Products are also mapped under [`TREE_PACKAGE`], for
/// projects that use them without naming a package, preferring the `tree`
/// packages (local packages in a project's file tree).
fn from_pif(pif: Vec<Value>, root: &Path, tree: &HashSet<String>) -> Result<Packages> {
    let root = crate::env::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut dropped: HashSet<String> = HashSet::new();
    let mut owner: std::collections::HashMap<String, String> = Default::default();
    for o in &pif {
        if o["type"] != "project" {
            continue;
        }
        let c = &o["contents"];
        let dir = PathBuf::from(c["projectDirectory"].as_str().unwrap_or(""));
        let ours = c["projectIsPackage"] != "true"
            || crate::env::canonicalize(&dir).unwrap_or(dir.clone()) == root;
        let targets = c["targets"].as_array().cloned().unwrap_or_default();
        if ours {
            dropped.insert(o["signature"].as_str().unwrap_or("").to_string());
        }
        let identity = xcodeproj::packages::identity(&dir.to_string_lossy());
        for t in targets {
            let sig = t.as_str().unwrap_or("").to_string();
            if ours {
                dropped.insert(sig);
            } else {
                owner.insert(sig, identity.clone());
            }
        }
    }
    let mut packages = Packages::default();
    let mut from_tree: HashSet<String> = HashSet::new();
    for o in pif {
        let sig = o["signature"].as_str().unwrap_or("").to_string();
        if o["type"] == "workspace" || dropped.contains(&sig) {
            continue;
        }
        if o["type"] == "target" && o["contents"]["type"] == "packageProduct" {
            let c = &o["contents"];
            let name = c["name"].as_str().unwrap_or("");
            if let (Some(product), Some(identity)) =
                (name.strip_suffix("-product"), owner.get(&sig))
            {
                let guid = c["guid"].as_str().unwrap_or("").to_string();
                // Like Xcode, a product that names no package is looked up
                // in the whole package graph, the file tree's packages first.
                let key = (TREE_PACKAGE.to_string(), product.to_string());
                if tree.contains(identity) {
                    if from_tree.insert(product.to_string()) {
                        packages.products.insert(key, guid.clone());
                    }
                } else if !from_tree.contains(product) {
                    packages.products.entry(key).or_insert_with(|| guid.clone());
                }
                packages
                    .products
                    .insert((identity.clone(), product.to_string()), guid);
            }
        }
        packages.objects.push(o);
    }
    Ok(packages)
}

fn quote(s: &str) -> String {
    format!("{s:?}")
}

/// A root package that depends on every referenced package and product.
fn manifest(refs: &[PackageRef], products: &[(String, String)]) -> String {
    let deps: Vec<String> = refs
        .iter()
        .map(|r| match &r.source {
            PackageSource::Local { path } => {
                format!(".package(path: {})", quote(&path.to_string_lossy()))
            }
            PackageSource::Remote { url, requirement } => {
                let url = quote(url);
                match requirement {
                    Requirement::Exact(v) => format!(".package(url: {url}, exact: {})", quote(v)),
                    Requirement::UpToNextMajor(v) => {
                        format!(".package(url: {url}, from: {})", quote(v))
                    }
                    Requirement::UpToNextMinor(v) => {
                        format!(".package(url: {url}, .upToNextMinor(from: {}))", quote(v))
                    }
                    Requirement::Range(lo, hi) => {
                        format!(".package(url: {url}, {}..<{})", quote(lo), quote(hi))
                    }
                    Requirement::Branch(b) => format!(".package(url: {url}, branch: {})", quote(b)),
                    Requirement::Revision(r) => {
                        format!(".package(url: {url}, revision: {})", quote(r))
                    }
                }
            }
        })
        .collect();
    // Products of local packages in the file tree name no package; the
    // package's own dependency is enough for SwiftPM to plan them.
    let products: Vec<String> = products
        .iter()
        .filter(|(pkg, _)| pkg != TREE_PACKAGE)
        .map(|(pkg, name)| format!(".product(name: {}, package: {})", quote(name), quote(pkg)))
        .collect();
    format!(
        "// swift-tools-version:5.9\n// Written by banane to resolve the workspace's Swift packages.\nimport PackageDescription\n\nlet package = Package(\n    name: \"{ROOT}\",\n    dependencies: [\n        {}\n    ],\n    targets: [\n        .target(name: \"{ROOT}\", dependencies: [\n            {}\n        ], path: \"Sources\"),\n    ]\n)\n",
        deps.join(",\n        "),
        products.join(",\n            ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_plugin_host_tools_and_their_packages() {
        let scratch = Path::new("/sp");
        let tool = "/sp/out/Products/Debug/Gen";
        let pif = vec![
            json!({"type": "project", "contents": {
                "projectDirectory": "/sp/checkouts/Term",
                "targets": ["T1", "T2"]}}),
            json!({"type": "target", "signature": "T1", "contents": {
                "name": "Term",
                "customTasks": [
                    {"commandLine": [tool, "a"]},
                    {"commandLine": ["/usr/bin/sandbox-exec", "-p", "(version 1)", tool, "b"]},
                    {"commandLine": ["/usr/bin/env", "c"]}]}}),
            json!({"type": "target", "signature": "T2", "contents": {"name": "Gen"}}),
        ];
        assert_eq!(
            plugin_tools(&pif, scratch),
            vec![("Gen".to_string(), PathBuf::from(tool))]
        );
        assert_eq!(
            package_of_target(&pif, "Gen"),
            Some(PathBuf::from("/sp/checkouts/Term"))
        );
        assert_eq!(package_of_target(&pif, "Nope"), None);
    }

    #[test]
    fn writes_a_root_manifest() {
        let refs = vec![
            PackageRef {
                identity: "swift-collections".into(),
                source: PackageSource::Remote {
                    url: "https://github.com/apple/swift-collections.git".into(),
                    requirement: Requirement::Exact("1.1.4".into()),
                },
            },
            PackageRef {
                identity: "local".into(),
                source: PackageSource::Local {
                    path: "/src/Local".into(),
                },
            },
        ];
        let m = manifest(&refs, &[("swift-collections".into(), "DequeModule".into())]);
        assert!(m.contains(
            r#".package(url: "https://github.com/apple/swift-collections.git", exact: "1.1.4")"#
        ));
        assert!(m.contains(r#".package(path: "/src/Local")"#));
        assert!(m.contains(r#".product(name: "DequeModule", package: "swift-collections")"#));
    }

    #[test]
    fn keeps_dependency_packages_only() {
        let root = std::env::temp_dir().join(format!("banane-spm-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let pif = vec![
            json!({"type": "workspace", "signature": "W", "contents": {}}),
            json!({"type": "project", "signature": "P0", "contents": {
                "projectIsPackage": "true",
                "projectDirectory": root.to_string_lossy(),
                "targets": ["T0"]}}),
            json!({"type": "target", "signature": "T0", "contents": {"type": "standard", "name": "Root"}}),
            json!({"type": "project", "signature": "P1", "contents": {
                "projectIsPackage": "true",
                "projectDirectory": "/b/checkouts/swift-collections",
                "targets": ["T1", "T2"]}}),
            json!({"type": "target", "signature": "T1", "contents": {
                "type": "packageProduct", "name": "DequeModule-product",
                "guid": "PACKAGE-PRODUCT:DequeModule"}}),
            json!({"type": "target", "signature": "T2", "contents": {"type": "standard", "name": "DequeModule"}}),
            json!({"type": "project", "signature": "P2", "contents": {
                "projectName": "Aggregate", "projectDirectory": "/b", "targets": ["T3"]}}),
            json!({"type": "target", "signature": "T3", "contents": {"type": "aggregate", "name": "All"}}),
        ];
        let p = from_pif(pif, &root, &HashSet::new()).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        let sigs: Vec<&str> = p
            .objects
            .iter()
            .map(|o| o["signature"].as_str().unwrap())
            .collect();
        assert_eq!(sigs, ["P1", "T1", "T2"]);
        assert_eq!(
            p.products[&("swift-collections".to_string(), "DequeModule".to_string())],
            "PACKAGE-PRODUCT:DequeModule"
        );
    }
}
