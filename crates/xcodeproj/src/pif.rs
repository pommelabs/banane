//! Converts a project into Swift Build's input format, the PIF ("project
//! interchange format"): a JSON array whose first object is a workspace,
//! followed by the projects and targets it refers to by signature.
//!
//! Xcode produces the same format (`xcodebuild -dumpPIF`). conformance keeps
//! Xcode's dumps for its apps under `apps/*/reference/xcode-*/pif.json`, and
//! the output here follows their shape. The key names are the ones Swift
//! Build's loader reads (`SWBProtocol/PIFKeyConstants.swift`).

use crate::{Project, SettingValue};
use anyhow::{anyhow, bail, Result};
use openstep_plist::Value;
use serde_json::{json, Map, Value as Json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

fn guid_prefix(p: &Project) -> String {
    hex(p.path.to_string_lossy().as_bytes())[..32].to_string()
}

impl Project {
    /// The GUID a target gets in the PIF.
    pub fn target_guid(&self, name: &str) -> Result<String> {
        Ok(format!("{}{}", guid_prefix(self), self.target(name)?.id))
    }

    /// The PIF for a workspace holding just this project.
    pub fn to_pif(&self) -> Result<Json> {
        let ws = abs_path(&self.path.join("project.xcworkspace"));
        workspace(&self.name, Path::new(&ws), &[self], &Packages::default())
    }
}

/// Swift packages resolved for a workspace, already in PIF form (SwiftPM
/// writes them; see banane's `spm` module).
#[derive(Debug, Default)]
pub struct Packages {
    /// Package projects and their targets, appended to the PIF as they are.
    pub objects: Vec<Json>,
    /// `(package identity, product name)` -> GUID of the product's target.
    pub products: HashMap<(String, String), String>,
}

/// The PIF for a workspace: its projects, then any Swift packages.
pub fn workspace(
    name: &str,
    path: &Path,
    projects: &[&Project],
    packages: &Packages,
) -> Result<Json> {
    let mut objects = Vec::new();
    for p in projects {
        objects.extend(Pif::new(p, packages).build()?);
    }
    objects.extend(packages.objects.iter().cloned());
    let project_sigs: Vec<Json> = objects
        .iter()
        .filter(|o| o["type"] == "project")
        .map(|o| o["signature"].clone())
        .collect();
    let ws_path = path.to_string_lossy().into_owned();
    let workspace = json!({
        "guid": hex(ws_path.as_bytes())[..32],
        "name": name,
        "path": ws_path,
        "projects": project_sigs,
    });
    let mut out = vec![json!({
        "type": "workspace",
        "signature": signature("WORKSPACE", &workspace),
        "contents": workspace,
    })];
    out.extend(objects);
    Ok(Json::Array(out))
}

/// `std::fs::canonicalize` without the `\\?\` prefix it adds on Windows.
/// Swift Build runs tools in these directories, and clang then fails to
/// tell `@executable_path/...` arguments from response files under them.
pub fn canonicalize(p: &Path) -> std::io::Result<std::path::PathBuf> {
    let c = std::fs::canonicalize(p)?;
    if cfg!(windows) {
        if let Some(rest) = c.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            if rest.as_bytes().get(1) == Some(&b':') {
                return Ok(rest.into());
            }
        }
    }
    Ok(c)
}

/// Swift Build needs absolute paths.
/// The IANA name Swift Build uses for a project file's `fileEncoding` (an
/// `NSStringEncoding`), for the encodings it can decode.
fn text_encoding_name(ns: u64) -> Option<&'static str> {
    Some(match ns {
        4 => "utf-8",
        10 => "utf-16",
        0x9000_0100 => "utf-16be",
        0x9400_0100 => "utf-16le",
        0x8c00_0100 => "utf-32",
        0x9800_0100 => "utf-32be",
        0x9c00_0100 => "utf-32le",
        _ => return None,
    })
}

/// The encoding of a text file, from its byte order mark (UTF-8 without
/// one), as Foundation detects it for a strings file. `None` when the file
/// can't be read.
fn sniff_text_encoding(path: &Path) -> Option<&'static str> {
    use std::io::Read;
    let mut head = [0u8; 4];
    let mut f = std::fs::File::open(path).ok()?;
    let mut n = 0;
    while n < head.len() {
        match f.read(&mut head[n..]).ok()? {
            0 => break,
            k => n += k,
        }
    }
    let head = &head[..n];
    Some(
        if head.starts_with(&[0xFF, 0xFE, 0, 0]) || head.starts_with(&[0, 0, 0xFE, 0xFF]) {
            "utf-32"
        } else if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
            "utf-16"
        } else {
            "utf-8"
        },
    )
}

pub fn abs_path(p: &Path) -> String {
    let p = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    // Canonicalize the part that exists (project.xcworkspace may not).
    let canon = match (p.parent(), p.file_name()) {
        (Some(dir), Some(name)) => canonicalize(dir).map(|d| d.join(name)),
        _ => canonicalize(&p),
    };
    canon.unwrap_or(p).to_string_lossy().into_owned()
}

struct Pif<'a> {
    p: &'a Project,
    packages: &'a Packages,
    /// Prefix for every GUID, so GUIDs are unique across projects.
    prefix: String,
    /// Product reference ID -> the target that produces it.
    products: HashMap<String, String>,
}

fn hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn signature(kind: &str, contents: &Json) -> String {
    format!("{kind}@{}", &hex(contents.to_string().as_bytes())[..32])
}

pub(crate) fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn flag(b: bool) -> Json {
    Json::String(if b { "true" } else { "false" }.into())
}

/// A build file's or target dependency's platform filters as Swift Build
/// wants them. Xcode writes one platform as `platformFilter = ios;` and
/// several as `platformFilters = (ios, xros, );`, naming platforms the way
/// its target membership menu does. Swift Build matches a filter's platform
/// and environment exactly against the build's (`ios` and `ios-simulator`),
/// so, as Xcode's own PIF does, each name stands for the device and the
/// simulator, and `maccatalyst` for iOS's Mac Catalyst environment.
pub(crate) fn platform_filters(o: &Value) -> Json {
    let mut names = strs(o.get("platformFilters"));
    if let Some(one) = o.get_str("platformFilter") {
        names.push(one.to_string());
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for n in &names {
        let pairs: &[(&str, &str)] = match n.as_str() {
            "maccatalyst" => &[("ios", "macabi")],
            "macos" => &[("macos", "")],
            "driverkit" => &[("driverkit", "")],
            other => {
                out.push((other.to_string(), String::new()));
                out.push((other.to_string(), "simulator".to_string()));
                continue;
            }
        };
        out.extend(pairs.iter().map(|(p, e)| (p.to_string(), e.to_string())));
    }
    out.sort();
    out.dedup();
    Json::Array(
        out.into_iter()
            .map(|(platform, environment)| {
                if environment.is_empty() {
                    json!({ "platform": platform })
                } else {
                    json!({ "platform": platform, "environment": environment })
                }
            })
            .collect(),
    )
}

/// The file type Xcode assumes for a reference that records none, from its
/// extension. CocoaPods leaves the type out for some files (`.mm`,
/// `.xcframework`, `.json`, `.xcprivacy`).
fn file_type_for(path: &str) -> &'static str {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "m" => "sourcecode.c.objc",
        "mm" => "sourcecode.cpp.objcpp",
        "c" => "sourcecode.c.c",
        "cc" | "cpp" | "cxx" | "c++" => "sourcecode.cpp.cpp",
        "h" => "sourcecode.c.h",
        "hh" | "hpp" | "hxx" | "ipp" => "sourcecode.cpp.h",
        "swift" => "sourcecode.swift",
        "s" => "sourcecode.asm",
        "modulemap" => "sourcecode.module-map",
        "metal" => "sourcecode.metal",
        "js" => "sourcecode.javascript",
        "json" => "text.json",
        "plist" => "text.plist.xml",
        "strings" => "text.plist.strings",
        "xcprivacy" => "text.xml",
        "entitlements" => "text.plist.entitlements",
        "xcconfig" => "text.xcconfig",
        "txt" | "md" => "text",
        "xcassets" => "folder.assetcatalog",
        "storyboard" => "file.storyboard",
        "xib" => "file.xib",
        "a" => "archive.ar",
        "dylib" => "compiled.mach-o.dylib",
        "tbd" => "sourcecode.text-based-dylib-definition",
        "framework" => "wrapper.framework",
        "xcframework" => "wrapper.xcframework",
        "bundle" => "wrapper.plug-in",
        "app" => "wrapper.application",
        "png" => "image.png",
        "jpg" | "jpeg" => "image.jpeg",
        "ttf" => "file",
        _ => "file",
    }
}

/// Where a copy-files phase copies to, from `dstSubfolderSpec`.
fn copy_destination(spec: &str) -> Result<&'static str> {
    Ok(match spec {
        "0" => "<absolute>",
        "1" => "$(WRAPPER_NAME)",
        "6" => "$(EXECUTABLE_FOLDER_PATH)",
        "7" => "$(UNLOCALIZED_RESOURCES_FOLDER_PATH)",
        "10" => "$(FRAMEWORKS_FOLDER_PATH)",
        "11" => "$(SHARED_FRAMEWORKS_FOLDER_PATH)",
        "12" => "$(SHARED_SUPPORT_FOLDER_PATH)",
        "13" => "$(PLUGINS_FOLDER_PATH)",
        "15" => "$(JAVA_FOLDER_PATH)",
        "16" => "<builtProductsDir>",
        other => bail!("copy files phase has unknown dstSubfolderSpec {other}"),
    })
}

impl<'a> Pif<'a> {
    fn new(p: &'a Project, packages: &'a Packages) -> Self {
        let prefix = guid_prefix(p);
        let mut products = HashMap::new();
        for (id, o) in &p.objects {
            if let Some(r) = o.get_str("productReference") {
                products.insert(r.to_string(), id.clone());
            }
        }
        Pif {
            p,
            packages,
            prefix,
            products,
        }
    }

    fn abs(&self, p: &Path) -> String {
        abs_path(p)
    }

    fn guid(&self, id: &str) -> String {
        format!("{}{id}", self.prefix)
    }

    /// The GUID of a package product's target, from the resolved packages.
    fn package_product(&self, id: &str) -> Result<String> {
        let key = self.p.package_product(id)?;
        self.packages.products.get(&key).cloned().ok_or_else(|| {
            anyhow!(
                "the Swift package product {} from package {} has not been resolved",
                key.1,
                key.0
            )
        })
    }

    fn obj(&self, id: &str) -> Result<&'a Value> {
        self.p.obj(id)
    }

    /// The project object followed by its targets.
    fn build(&self) -> Result<Vec<Json>> {
        let root = self.p.root_obj()?;
        let mut targets = Vec::new();
        for id in strs(root.get("targets")) {
            targets.push(self.target(&id)?);
        }
        let target_sigs: Vec<Json> = targets.iter().map(|t| t["signature"].clone()).collect();

        let main_group = root
            .get_str("mainGroup")
            .ok_or_else(|| anyhow!("project has no mainGroup"))?;
        let list = root.get_str("buildConfigurationList").unwrap_or("");
        let project = json!({
            "guid": self.prefix,
            "path": self.abs(&self.p.path),
            "projectDirectory": self.abs(&self.p.source_root()),
            "classPrefix": root.get("attributes").and_then(|a| a.get_str("CLASSPREFIX")).unwrap_or(""),
            "appPreferencesBuildSettings": {},
            "defaultConfigurationName": self.p.default_configuration()?,
            "developmentRegion": root.get_str("developmentRegion").unwrap_or("en"),
            "knownRegions": strs(root.get("knownRegions")),
            "groupTree": self.reference(main_group, true, Some(&self.p.source_root()))?,
            "buildConfigurations": self.configurations(list)?,
            "targets": target_sigs,
        });
        let project = json!({
            "type": "project",
            "signature": signature("PROJECT", &project),
            "contents": project,
        });
        let mut out = vec![project];
        out.extend(targets);
        Ok(out)
    }

    /// A group or file reference, recursively. `parent` is the folder of
    /// the enclosing group, when it is on disk where the project is.
    fn reference(&self, id: &str, is_main: bool, parent: Option<&Path>) -> Result<Json> {
        let o = self.obj(id)?;
        let isa = o.get_str("isa").unwrap_or("");
        // Where the item is, for the file encodings Swift Build can't
        // detect off macOS.
        let rel = o.get_str("path").unwrap_or("");
        let here: Option<PathBuf> = match o.get_str("sourceTree").unwrap_or("<group>") {
            _ if is_main => parent.map(|p| p.join(rel)),
            "<group>" => parent.map(|p| p.join(rel)),
            "SOURCE_ROOT" => Some(self.p.source_root().join(rel)),
            "<absolute>" => Some(PathBuf::from(rel)),
            _ => None,
        };
        let mut d = Map::new();
        d.insert("guid".into(), self.guid(id).into());
        d.insert(
            "sourceTree".into(),
            o.get_str("sourceTree").unwrap_or("<group>").into(),
        );
        d.insert("path".into(), o.get_str("path").unwrap_or("").into());
        match isa {
            "PBXGroup" | "PBXVariantGroup" | "XCVersionGroup" => {
                let kind = match isa {
                    "PBXGroup" => "group",
                    "PBXVariantGroup" => "variantGroup",
                    _ => "versionGroup",
                };
                d.insert("type".into(), kind.into());
                let name = o
                    .get_str("name")
                    .or(o.get_str("path"))
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        if is_main {
                            self.p.name.clone()
                        } else {
                            String::new()
                        }
                    });
                d.insert("name".into(), name.into());
                let mut children = Vec::new();
                for c in strs(o.get("children")) {
                    // Xcode leaves product references out of the tree; targets
                    // describe their products themselves.
                    if self.products.contains_key(&c) {
                        continue;
                    }
                    let co = self.obj(&c)?;
                    if co.get_str("isa") == Some("PBXReferenceProxy") {
                        bail!("references to other projects' products are not supported yet");
                    }
                    children.push(self.reference(&c, false, here.as_deref())?);
                }
                if !children.is_empty() {
                    d.insert("children".into(), children.into());
                }
            }
            "PBXFileReference" => {
                d.insert("type".into(), "file".into());
                if let Some(n) = o.get_str("name") {
                    d.insert("name".into(), n.into());
                }
                let path = o.get_str("path").unwrap_or("");
                let ft = o
                    .get_str("lastKnownFileType")
                    .or(o.get_str("explicitFileType"))
                    .unwrap_or_else(|| file_type_for(path));
                d.insert("fileType".into(), ft.into());
                let encoding = o
                    .get("fileEncoding")
                    .and_then(|v| v.as_str())
                    .and_then(|v| v.parse::<u64>().ok())
                    .and_then(text_encoding_name)
                    .map(str::to_string)
                    .or_else(|| {
                        // Swift Build detects a strings file's encoding with
                        // Foundation's detection, which only macOS has.
                        (ft == "text.plist.strings")
                            .then_some(())
                            .and(here.as_deref())
                            .and_then(sniff_text_encoding)
                            .map(str::to_string)
                    });
                if let Some(e) = encoding {
                    d.insert("fileTextEncoding".into(), e.into());
                }
            }
            other => bail!("unsupported project item {other} ({id})"),
        }
        Ok(Json::Object(d))
    }

    fn configurations(&self, list_id: &str) -> Result<Vec<Json>> {
        let list = self.obj(list_id)?;
        let mut out = Vec::new();
        for (id, conf) in strs(list.get("buildConfigurations"))
            .iter()
            .zip(self.p.configurations(list_id)?)
        {
            let settings: Map<String, Json> = conf
                .settings
                .iter()
                .map(|(k, v)| {
                    let s = match v {
                        SettingValue::String(s) => s.clone(),
                        list @ SettingValue::List(_) => list.joined(),
                    };
                    (k.clone(), Json::String(s))
                })
                .collect();
            let mut c = json!({
                "guid": self.guid(id),
                "name": conf.name,
                "buildSettings": settings,
            });
            if let Some(r) = self.obj(id)?.get_str("baseConfigurationReference") {
                c["baseConfigurationFileReference"] = self.guid(r).into();
            }
            out.push(c);
        }
        Ok(out)
    }

    fn build_file(&self, id: &str, in_sources: bool) -> Result<Option<Json>> {
        let b = self.obj(id)?;
        let mut d = Map::new();
        d.insert("guid".into(), self.guid(id).into());
        if let Some(fref) = b.get_str("fileRef") {
            match self.products.get(fref) {
                Some(target) => d.insert("targetReference".into(), self.guid(target).into()),
                None => d.insert("fileReference".into(), self.guid(fref).into()),
            };
        } else if let Some(pref) = b.get_str("productRef") {
            d.insert("targetReference".into(), self.package_product(pref)?.into());
        } else {
            return Ok(None);
        }
        let filters = platform_filters(b);
        if filters.as_array().is_some_and(|a| !a.is_empty()) {
            d.insert("platformFilters".into(), filters);
        }
        let settings = b.get("settings");
        if let Some(flags) = settings.and_then(|s| s.get_str("COMPILER_FLAGS")) {
            d.insert("additionalCompilerOptions".into(), flags.into());
        }
        let attrs = strs(settings.and_then(|s| s.get("ATTRIBUTES")));
        for a in &attrs {
            match a.as_str() {
                "Public" => d.insert("headerVisibility".into(), "public".into()),
                "Private" => d.insert("headerVisibility".into(), "private".into()),
                "Weak" => d.insert("shouldLinkWeakly".into(), flag(true)),
                "CodeSignOnCopy" => d.insert("codeSignOnCopy".into(), flag(true)),
                "RemoveHeadersOnCopy" => d.insert("removeHeadersOnCopy".into(), flag(true)),
                "no_codegen" => d.insert("intentsCodegenVisibility".into(), "no_codegen".into()),
                "codegen" => d.insert("intentsCodegenVisibility".into(), "project".into()),
                "private_codegen" => d.insert("intentsCodegenVisibility".into(), "private".into()),
                "public_codegen" => d.insert("intentsCodegenVisibility".into(), "public".into()),
                _ => None,
            };
        }
        // Xcode generates classes for an intent definition in a Sources phase
        // unless the file says otherwise ("Intent Classes" in its target
        // membership), and they are visible to the project only.
        if in_sources
            && !d.contains_key("intentsCodegenVisibility")
            && b.get_str("fileRef")
                .is_some_and(|f| self.is_intent_definition(f))
        {
            d.insert("intentsCodegenVisibility".into(), "project".into());
        }
        Ok(Some(Json::Object(d)))
    }

    fn is_intent_definition(&self, fref: &str) -> bool {
        let Ok(o) = self.obj(fref) else { return false };
        if o.get_str("isa") == Some("PBXVariantGroup") {
            return strs(o.get("children"))
                .iter()
                .any(|c| self.is_intent_definition(c));
        }
        let ty = o
            .get_str("explicitFileType")
            .or_else(|| o.get_str("lastKnownFileType"));
        ty == Some("file.intentdefinition")
            || o.get_str("path")
                .is_some_and(|p| p.ends_with(".intentdefinition"))
    }

    fn phase(&self, id: &str) -> Result<Json> {
        let p = self.obj(id)?;
        let isa = p.get_str("isa").unwrap_or("");
        let kind = match isa {
            "PBXSourcesBuildPhase" => "sources",
            "PBXFrameworksBuildPhase" => "frameworks",
            "PBXResourcesBuildPhase" => "resources",
            "PBXHeadersBuildPhase" => "headers",
            "PBXShellScriptBuildPhase" => "shell-script",
            "PBXCopyFilesBuildPhase" => "copy-files",
            "PBXRezBuildPhase" => "rez",
            other => bail!("unsupported build phase {other}"),
        };
        let mut files = Vec::new();
        for f in strs(p.get("files")) {
            if let Some(bf) = self.build_file(&f, isa == "PBXSourcesBuildPhase")? {
                files.push(bf);
            }
        }
        let run_only = p.get_str("runOnlyForDeploymentPostprocessing") == Some("1");
        let mut d = json!({
            "guid": self.guid(id),
            "type": format!("com.apple.buildphase.{kind}"),
            "buildFiles": files,
        });
        match isa {
            "PBXShellScriptBuildPhase" => {
                d["name"] = p.get_str("name").unwrap_or("Run Script").into();
                let shell = p.get_str("shellPath").unwrap_or("/bin/sh");
                let script = p.get_str("shellScript").unwrap_or("");
                // bash where /bin/sh is dash, as the native engine does.
                match crate::shell::bash_for_sh(shell) {
                    Some(bash) => {
                        d["shellPath"] = bash.as_str().into();
                        d["scriptContents"] = crate::shell::sh_to_bash(script, &bash).into();
                    }
                    None => {
                        d["shellPath"] = shell.into();
                        d["scriptContents"] = script.into();
                    }
                }
                d["inputFilePaths"] = strs(p.get("inputPaths")).into();
                d["outputFilePaths"] = strs(p.get("outputPaths")).into();
                d["inputFileListPaths"] = strs(p.get("inputFileListPaths")).into();
                d["outputFileListPaths"] = strs(p.get("outputFileListPaths")).into();
                d["emitEnvironment"] = flag(p.get_str("showEnvVarsInLog") != Some("0"));
                d["alwaysOutOfDate"] = flag(p.get_str("alwaysOutOfDate") == Some("1"));
                d["runOnlyForDeploymentPostprocessing"] = flag(run_only);
                d["originalObjectID"] = id.into();
                if let Some(dep) = p.get_str("dependencyFile") {
                    d["dependencyFileFormat"] = "makefile".into();
                    d["dependencyFilePaths"] = json!([dep]);
                }
            }
            "PBXCopyFilesBuildPhase" => {
                d["name"] = p.get_str("name").unwrap_or("Copy Files").into();
                d["destinationSubfolder"] =
                    copy_destination(p.get_str("dstSubfolderSpec").unwrap_or("0"))?.into();
                d["destinationSubpath"] = p.get_str("dstPath").unwrap_or("").into();
                d["runOnlyForDeploymentPostprocessing"] = flag(run_only);
            }
            _ => {}
        }
        Ok(d)
    }

    /// The language of most of a target's compiled sources, as Xcode records it.
    fn predominant_language(&self, t: &Value) -> Result<Option<&'static str>> {
        let mut counts: Vec<(&'static str, usize)> = Vec::new();
        for ph in strs(t.get("buildPhases")) {
            let p = self.obj(&ph)?;
            if p.get_str("isa") != Some("PBXSourcesBuildPhase") {
                continue;
            }
            for bf in strs(p.get("files")) {
                let Some(fref) = self.obj(&bf)?.get_str("fileRef") else {
                    continue;
                };
                let f = self.obj(fref)?;
                let ft = f
                    .get_str("lastKnownFileType")
                    .or(f.get_str("explicitFileType"));
                let lang = match ft {
                    Some("sourcecode.swift") => "Swift",
                    Some("sourcecode.c.objc") => "Objective-C",
                    Some("sourcecode.c.c") => "C",
                    Some("sourcecode.cpp.cpp") => "C-Plus-Plus",
                    Some("sourcecode.cpp.objcpp") => "Objective-C-Plus-Plus",
                    _ => continue,
                };
                match counts.iter_mut().find(|(l, _)| *l == lang) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((lang, 1)),
                }
            }
        }
        // Ties go to the language seen first.
        let best = counts
            .iter()
            .fold(None, |best: Option<(&str, usize)>, &(l, n)| match best {
                Some((_, m)) if m >= n => best,
                _ => Some((l, n)),
            })
            .map(|(l, _)| l);
        Ok(best.map(|l| match l {
            "Swift" => "Xcode.SourceCodeLanguage.Swift",
            "Objective-C" => "Xcode.SourceCodeLanguage.Objective-C",
            "C" => "Xcode.SourceCodeLanguage.C",
            "C-Plus-Plus" => "Xcode.SourceCodeLanguage.C-Plus-Plus",
            _ => "Xcode.SourceCodeLanguage.Objective-C-Plus-Plus",
        }))
    }

    fn target(&self, id: &str) -> Result<Json> {
        let t = self.obj(id)?;
        let isa = t.get_str("isa").unwrap_or("");
        let name = t.get_str("name").unwrap_or(id);
        let kind = match isa {
            "PBXNativeTarget" => "standard",
            "PBXAggregateTarget" => "aggregate",
            other => bail!("target {name}: {other} targets are not supported yet"),
        };
        let mut phases = Vec::new();
        for ph in strs(t.get("buildPhases")) {
            phases.push(self.phase(&ph)?);
        }
        let mut deps = Vec::new();
        let mut seen = HashSet::new();
        for d in strs(t.get("dependencies")) {
            let dep = self.obj(&d)?;
            if let Some(target) = dep.get_str("target") {
                if seen.insert(target.to_string()) {
                    deps.push(json!({"guid": self.guid(target), "platformFilters": platform_filters(dep)}));
                }
            }
        }
        // A package product's platforms are its Frameworks phase entry's (UTM
        // links VisionKeyboardKit with `platformFilters = (xros, );`), so it
        // isn't built for a platform it isn't linked on.
        let mut product_filters = HashMap::new();
        for ph in &phases {
            for bf in ph["buildFiles"].as_array().into_iter().flatten() {
                if let (Some(guid), Some(f)) =
                    (bf["targetReference"].as_str(), bf.get("platformFilters"))
                {
                    product_filters.insert(guid.to_string(), f.clone());
                }
            }
        }
        for p in strs(t.get("packageProductDependencies")) {
            let guid = self.package_product(&p)?;
            if seen.insert(guid.clone()) {
                let filters = product_filters
                    .get(&guid)
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                deps.push(json!({"guid": guid, "platformFilters": filters}));
            }
        }
        // Xcode also builds a package product that a target only links (a
        // Frameworks phase entry with no packageProductDependencies entry, as
        // in VLC for iOS); Swift Build doesn't find that dependency itself.
        for ph in &phases {
            for bf in ph["buildFiles"].as_array().into_iter().flatten() {
                if let Some(guid) = bf["targetReference"].as_str() {
                    if guid.starts_with("PACKAGE-PRODUCT:") && seen.insert(guid.to_string()) {
                        deps.push(json!({"guid": guid, "platformFilters": []}));
                    }
                }
            }
        }
        let list = t.get_str("buildConfigurationList").unwrap_or("");
        let configs = self.configurations(list)?;
        let mut c = json!({
            "type": kind,
            "guid": self.guid(id),
            "name": name,
            "buildConfigurations": configs,
            "buildPhases": phases,
            "buildRules": [],
            "dependencies": deps,
        });
        if kind == "standard" {
            let product_type = t
                .get_str("productType")
                .ok_or_else(|| anyhow!("target {name} has no productType"))?;
            c["productTypeIdentifier"] = product_type.into();
            if let Some(r) = t.get_str("productReference") {
                let po = self.obj(r)?;
                c["productReference"] = json!({
                    "type": "product",
                    "guid": self.guid(r),
                    "name": po.get_str("path").or(po.get_str("name")).unwrap_or(""),
                });
            }
            let style = self
                .p
                .root_obj()?
                .get("attributes")
                .and_then(|a| a.get("TargetAttributes"))
                .and_then(|a| a.get(id))
                .and_then(|a| a.get_str("ProvisioningStyle"));
            let provisioning: Vec<Json> = configs
                .iter()
                .map(|conf| {
                    let manual = style == Some("Manual")
                        || conf["buildSettings"]["CODE_SIGN_STYLE"] == "Manual";
                    json!({
                        "configurationName": conf["name"],
                        "provisioningStyle": if manual { 1 } else { 0 },
                        "bundleIdentifierFromInfoPlist": "$(PRODUCT_BUNDLE_IDENTIFIER)",
                    })
                })
                .collect();
            c["provisioningSourceData"] = provisioning.into();
            if let Some(lang) = self.predominant_language(t)? {
                c["predominantSourceCodeLanguage"] = lang.into();
            }
        }
        Ok(json!({
            "type": "target",
            "signature": signature("TARGET", &c),
            "contents": c,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_file_encodings() {
        assert_eq!(text_encoding_name(4), Some("utf-8"));
        assert_eq!(text_encoding_name(10), Some("utf-16"));
        assert_eq!(text_encoding_name(30), None);
        let dir = std::env::temp_dir().join(format!("banane-enc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cases: [(&[u8], &str); 4] = [
            (b"\"a\" = \"b\";", "utf-8"),
            (b"\xEF\xBB\xBF\"a\" = \"b\";", "utf-8"),
            (b"\xFF\xFE\"\0a\0", "utf-16"),
            (b"\xFE\xFF\0\"\0a", "utf-16"),
        ];
        for (i, (bytes, want)) in cases.iter().enumerate() {
            let f = dir.join(format!("{i}.strings"));
            std::fs::write(&f, bytes).unwrap();
            assert_eq!(sniff_text_encoding(&f), Some(*want), "case {i}");
        }
        assert_eq!(sniff_text_encoding(&dir.join("missing.strings")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const PBXPROJ: &str = r#"// !$*UTF8*$!
{
  archiveVersion = 1; objectVersion = 56; rootObject = R;
  objects = {
    R = { isa = PBXProject; mainGroup = G; buildConfigurationList = PL; targets = (T); developmentRegion = en; knownRegions = (en, Base); };
    G = { isa = PBXGroup; children = (S, M, P); sourceTree = "<group>"; };
    S = { isa = PBXGroup; children = (F); path = App; sourceTree = "<group>"; };
    F = { isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = App.swift; sourceTree = "<group>"; };
    M = { isa = PBXFileReference; lastKnownFileType = sourcecode.c.objc; path = Old.m; sourceTree = "<group>"; };
    P = { isa = PBXGroup; children = (A); name = Products; sourceTree = "<group>"; };
    A = { isa = PBXFileReference; explicitFileType = wrapper.application; path = App.app; sourceTree = BUILT_PRODUCTS_DIR; };
    T = { isa = PBXNativeTarget; name = App; buildConfigurationList = TL; buildPhases = (SP, CP); dependencies = (); productType = "com.apple.product-type.application"; productReference = A; };
    SP = { isa = PBXSourcesBuildPhase; files = (BF, BM); };
    BF = { isa = PBXBuildFile; fileRef = F; };
    BM = { isa = PBXBuildFile; fileRef = M; settings = { COMPILER_FLAGS = "-fno-objc-arc"; }; };
    CP = { isa = PBXCopyFilesBuildPhase; dstSubfolderSpec = 10; dstPath = ""; files = (); runOnlyForDeploymentPostprocessing = 0; };
    PL = { isa = XCConfigurationList; buildConfigurations = (PD); defaultConfigurationName = Release; };
    PD = { isa = XCBuildConfiguration; name = Release; buildSettings = { SDKROOT = iphoneos; LD_RUNPATH_SEARCH_PATHS = ("$(inherited)", "@executable_path/Frameworks"); }; };
    TL = { isa = XCConfigurationList; buildConfigurations = (TD); };
    TD = { isa = XCBuildConfiguration; name = Release; buildSettings = { PRODUCT_NAME = "$(TARGET_NAME)"; }; };
  };
}"#;

    #[test]
    fn platform_filters_in_both_spellings() {
        let one = openstep_plist::parse("{isa = PBXBuildFile; platformFilter = ios; }").unwrap();
        assert_eq!(
            platform_filters(&one),
            json!([{"platform": "ios"}, {"platform": "ios", "environment": "simulator"}])
        );
        // UTM's visionOS-only files: the list form.
        let list = openstep_plist::parse(
            "{isa = PBXBuildFile; platformFilters = (xros, maccatalyst, ); }",
        )
        .unwrap();
        assert_eq!(
            platform_filters(&list),
            json!([
                {"platform": "ios", "environment": "macabi"},
                {"platform": "xros"},
                {"platform": "xros", "environment": "simulator"}
            ])
        );
        let none = openstep_plist::parse("{isa = PBXBuildFile; }").unwrap();
        assert_eq!(platform_filters(&none), json!([]));
    }

    #[test]
    fn converts_a_small_app() {
        let dir = std::env::temp_dir().join(format!("banane-pif-{}", std::process::id()));
        let proj = dir.join("App.xcodeproj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("project.pbxproj"), PBXPROJ).unwrap();
        let pif = Project::open(&proj).unwrap().to_pif().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let a = pif.as_array().unwrap();
        assert_eq!(a.len(), 3);
        assert_eq!(a[0]["type"], "workspace");
        assert_eq!(a[0]["contents"]["projects"][0], a[1]["signature"]);
        assert_eq!(a[1]["contents"]["targets"][0], a[2]["signature"]);

        let project = &a[1]["contents"];
        let tree = &project["groupTree"];
        assert_eq!(tree["name"], "App");
        // The Products group keeps no children: the product is the target's.
        assert!(tree["children"][2].get("children").is_none());
        assert_eq!(
            project["buildConfigurations"][0]["buildSettings"]["LD_RUNPATH_SEARCH_PATHS"],
            "$(inherited) @executable_path/Frameworks"
        );

        let t = &a[2]["contents"];
        assert_eq!(t["type"], "standard");
        assert_eq!(t["productReference"]["name"], "App.app");
        assert_eq!(
            t["predominantSourceCodeLanguage"],
            "Xcode.SourceCodeLanguage.Swift"
        );
        let sources = &t["buildPhases"][0];
        assert_eq!(sources["type"], "com.apple.buildphase.sources");
        assert_eq!(
            sources["buildFiles"][0]["fileReference"],
            tree["children"][0]["children"][0]["guid"]
        );
        assert_eq!(
            sources["buildFiles"][1]["additionalCompilerOptions"],
            "-fno-objc-arc"
        );
        let copy = &t["buildPhases"][1];
        assert_eq!(copy["destinationSubfolder"], "$(FRAMEWORKS_FOLDER_PATH)");
        assert_eq!(copy["runOnlyForDeploymentPostprocessing"], "false");
    }

    #[test]
    fn intent_definitions_generate_classes_by_default() {
        let proj_text = PBXPROJ
            .replace("children = (F);", "children = (F, V, W);")
            .replace(
                "    M = { isa",
                "    V = { isa = PBXVariantGroup; children = (VB); name = Intents.intentdefinition; sourceTree = \"<group>\"; };\n    VB = { isa = PBXFileReference; lastKnownFileType = file.intentdefinition; name = Base; path = Base.lproj/Intents.intentdefinition; sourceTree = \"<group>\"; };\n    W = { isa = PBXFileReference; lastKnownFileType = file.intentdefinition; path = Other.intentdefinition; sourceTree = \"<group>\"; };\n    BV = { isa = PBXBuildFile; fileRef = V; };\n    BW = { isa = PBXBuildFile; fileRef = W; settings = { ATTRIBUTES = (no_codegen, ); }; };\n    M = { isa",
            )
            .replace("files = (BF, BM);", "files = (BF, BM, BV, BW);");
        let dir = std::env::temp_dir().join(format!("banane-pif-intents-{}", std::process::id()));
        let proj = dir.join("App.xcodeproj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("project.pbxproj"), proj_text).unwrap();
        let pif = Project::open(&proj).unwrap().to_pif().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let files = &pif[2]["contents"]["buildPhases"][0]["buildFiles"];
        assert!(files[0].get("intentsCodegenVisibility").is_none());
        assert_eq!(files[2]["intentsCodegenVisibility"], "project");
        assert_eq!(files[3]["intentsCodegenVisibility"], "no_codegen");
    }
}
