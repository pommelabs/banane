//! Folders synchronized with the project (`PBXFileSystemSynchronizedRootGroup`,
//! Xcode 16 and later, `objectVersion = 77`).
//!
//! A synchronized folder lists no files: every file in the folder on disk
//! belongs to the targets that name the folder in `fileSystemSynchronizedGroups`,
//! except those an exception set leaves out. Xcode decides each file's build
//! phase from its type. banane does the same when it opens a project, turning
//! the folder into an ordinary group with file references and build files, so
//! the rest of banane (and the PIF given to Swift Build, which has no notion of
//! synchronized folders either) sees a classic project.

use crate::Project;
use anyhow::Result;
use indexmap::IndexMap;
use openstep_plist::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Directories that are one item to the build (bundles and packages), not
/// folders to look inside.
const PACKAGE_EXTENSIONS: &[&str] = &[
    "xcassets",
    "xcstickers",
    "bundle",
    "framework",
    "xcframework",
    "app",
    "appex",
    "xcdatamodeld",
    "xcdatamodel",
    "xcmappingmodel",
    "scnassets",
    "mlpackage",
    "mlmodelc",
    "docc",
    "icon",
    "rcproject",
    "reality",
    "storyboardc",
    "nib",
    "playground",
    "xcplayground",
    "wav",
];

/// Where a file in a synchronized folder goes by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Sources,
    Resources,
    Frameworks,
    Headers,
    /// Part of the project but not of any build phase.
    None,
}

fn role_of(rel: &str, explicit_type: Option<&str>) -> Role {
    if let Some(t) = explicit_type {
        return match t {
            t if t.starts_with("sourcecode.c.h") || t.starts_with("sourcecode.cpp.h") => {
                Role::Headers
            }
            t if t.starts_with("sourcecode.") => Role::Sources,
            "wrapper.framework" | "wrapper.xcframework" | "archive.ar" => Role::Frameworks,
            "text.plist.entitlements" | "text.xcconfig" => Role::None,
            _ => Role::Resources,
        };
    }
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "swift" | "m" | "mm" | "c" | "cc" | "cpp" | "cxx" | "c++" | "s" | "metal"
        | "intentdefinition" | "xcdatamodeld" | "xcdatamodel" | "xcmappingmodel" | "mlmodel"
        | "mlpackage" | "docc" | "iig" | "rcproject" | "xcappintents" => Role::Sources,
        "h" | "hh" | "hpp" | "hxx" | "ipp" => Role::Headers,
        "framework" | "xcframework" | "a" | "dylib" | "tbd" => Role::Frameworks,
        "entitlements" | "xcconfig" | "modulemap" | "xctestplan" | "pch" | "storekit"
        | "xcfilelist" | "gpx" => Role::None,
        _ => Role::Resources,
    }
}

fn phase_for(role: Role) -> Option<&'static str> {
    match role {
        Role::Sources => Some("PBXSourcesBuildPhase"),
        Role::Resources => Some("PBXResourcesBuildPhase"),
        Role::Frameworks => Some("PBXFrameworksBuildPhase"),
        Role::Headers => Some("PBXHeadersBuildPhase"),
        Role::None => None,
    }
}

/// A file found in a synchronized folder.
#[derive(Debug)]
enum Item {
    File(String),
    /// A localized file: `name` in each of `regions` (`<dir>/<region>.lproj/<name>`).
    Variant {
        dir: String,
        name: String,
        regions: Vec<String>,
    },
}

/// Lists a folder's files, relative to `root`, with package directories as
/// single items. `explicit_folders` are also single items (folder references).
fn walk(root: &Path, rel: &str, explicit_folders: &HashSet<String>, out: &mut Vec<Item>) {
    let dir = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut entries: Vec<(String, bool)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            if name.starts_with('.') {
                return None;
            }
            let is_dir = e.path().is_dir();
            Some((name, is_dir))
        })
        .collect();
    entries.sort();
    for (name, is_dir) in entries {
        let path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let ext = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !is_dir || PACKAGE_EXTENSIONS.contains(&ext.as_str()) || explicit_folders.contains(&path)
        {
            out.push(Item::File(path));
        } else if ext == "lproj" {
            let region = name.trim_end_matches(".lproj").to_string();
            let mut files = Vec::new();
            walk(root, &path, explicit_folders, &mut files);
            for f in files {
                let Item::File(f) = f else { continue };
                let inner = f[path.len() + 1..].to_string();
                let existing = out.iter_mut().find_map(|i| match i {
                    Item::Variant { dir, name, regions } if *dir == rel && *name == inner => {
                        Some(regions)
                    }
                    _ => None,
                });
                match existing {
                    Some(regions) => regions.push(region.clone()),
                    None => out.push(Item::Variant {
                        dir: rel.to_string(),
                        name: inner,
                        regions: vec![region.clone()],
                    }),
                }
            }
        } else {
            walk(root, &path, explicit_folders, out);
        }
    }
}

fn s(v: &str) -> Value {
    Value::String(v.to_string())
}

fn dict(pairs: Vec<(&str, Value)>) -> Value {
    Value::Dict(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<IndexMap<_, _>>(),
    )
}

fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn str_map(v: Option<&Value>) -> HashMap<String, Value> {
    v.and_then(|d| d.as_dict())
        .map(|d| d.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

/// What a target's exception sets say about one synchronized folder.
#[derive(Default)]
struct Exceptions {
    /// Files (or folders) that are not members of the target.
    excluded: Vec<String>,
    public_headers: HashSet<String>,
    private_headers: HashSet<String>,
    flags: HashMap<String, Value>,
    /// Files that go to a given build phase instead of their default one.
    phase_members: Vec<(String, String)>,
    attributes: HashMap<String, Value>,
}

impl Exceptions {
    fn excludes(&self, rel: &str) -> bool {
        self.excluded
            .iter()
            .any(|e| rel == e || rel.starts_with(&format!("{e}/")))
    }
}

impl Project {
    /// Turns synchronized folders into ordinary groups, file references and
    /// build files, as described in the module documentation.
    pub(crate) fn expand_synchronized_groups(&mut self) -> Result<()> {
        let groups: Vec<String> = self
            .objects
            .iter()
            .filter(|(_, o)| o.get_str("isa") == Some("PBXFileSystemSynchronizedRootGroup"))
            .map(|(id, _)| id.clone())
            .collect();
        if groups.is_empty() {
            return Ok(());
        }

        // Targets that use each folder.
        let mut users: HashMap<String, Vec<String>> = HashMap::new();
        for (id, o) in &self.objects {
            for g in strs(o.get("fileSystemSynchronizedGroups")) {
                users.entry(g).or_default().push(id.clone());
            }
        }

        let mut new_objects: Vec<(String, Value)> = Vec::new();
        // Build files to add, by target and phase isa (or phase id).
        let mut additions: Vec<(String, PhaseKey, String)> = Vec::new();

        for g in &groups {
            let (root, _) = self.file_path(g)?;
            let go = self.obj(g)?.clone();
            let explicit_types = str_map(go.get("explicitFileTypes"));
            let explicit_folders: HashSet<String> =
                strs(go.get("explicitFolders")).into_iter().collect();
            let mut items = Vec::new();
            walk(&root, "", &explicit_folders, &mut items);

            // One file reference (or variant group) per item.
            let mut children = Vec::new();
            let mut refs: Vec<(String, String)> = Vec::new(); // (relative path, ref id)
            for (n, item) in items.iter().enumerate() {
                let rid = format!("{g}_SYNC_{n}");
                match item {
                    Item::File(rel) => {
                        let mut d = vec![
                            ("isa", s("PBXFileReference")),
                            ("path", s(rel)),
                            ("sourceTree", s("<group>")),
                        ];
                        if let Some(t) = explicit_types.get(rel).and_then(|t| t.as_str()) {
                            d.push(("lastKnownFileType", s(t)));
                        }
                        new_objects.push((rid.clone(), dict(d)));
                        refs.push((rel.clone(), rid.clone()));
                    }
                    Item::Variant { dir, name, regions } => {
                        let mut vchildren = Vec::new();
                        for (k, region) in regions.iter().enumerate() {
                            let cid = format!("{rid}_{k}");
                            new_objects.push((
                                cid.clone(),
                                dict(vec![
                                    ("isa", s("PBXFileReference")),
                                    ("name", s(region)),
                                    ("path", s(&format!("{region}.lproj/{name}"))),
                                    ("sourceTree", s("<group>")),
                                ]),
                            ));
                            vchildren.push(s(&cid));
                        }
                        let mut d = vec![
                            ("isa", s("PBXVariantGroup")),
                            ("children", Value::Array(vchildren)),
                            ("name", s(name)),
                            ("sourceTree", s("<group>")),
                        ];
                        if !dir.is_empty() {
                            d.push(("path", s(dir)));
                        }
                        new_objects.push((rid.clone(), dict(d)));
                        let rel = if dir.is_empty() {
                            name.clone()
                        } else {
                            format!("{dir}/{name}")
                        };
                        refs.push((rel, rid.clone()));
                    }
                }
                children.push(s(&rid));
            }

            // The folder becomes a plain group of those references.
            let mut gd = go.as_dict().cloned().unwrap_or_default();
            gd.insert("isa".into(), s("PBXGroup"));
            gd.insert("children".into(), Value::Array(children));
            for k in ["exceptions", "explicitFileTypes", "explicitFolders"] {
                gd.shift_remove(k);
            }
            new_objects.push((g.clone(), Value::Dict(gd)));

            for target in users.get(g).cloned().unwrap_or_default() {
                let ex = self.exceptions(&go, &target);
                let info_plists = self.info_plist_paths(&target);
                for (rel, rid) in &refs {
                    if ex.excludes(rel) {
                        continue;
                    }
                    if info_plists.contains(&normalize(&root.join(rel))) {
                        continue;
                    }
                    let key = match ex.phase_members.iter().find(|(f, _)| f == rel) {
                        Some((_, phase)) => PhaseKey::Id(phase.clone()),
                        None => {
                            let role =
                                role_of(rel, explicit_types.get(rel).and_then(|t| t.as_str()));
                            match phase_for(role) {
                                Some(isa) => PhaseKey::Isa(isa),
                                None => continue,
                            }
                        }
                    };
                    let mut settings = IndexMap::new();
                    if let Some(f) = ex.flags.get(rel) {
                        settings.insert("COMPILER_FLAGS".to_string(), f.clone());
                    }
                    let mut attrs: Vec<Value> = ex
                        .attributes
                        .get(rel)
                        .and_then(|a| a.as_array())
                        .map(<[Value]>::to_vec)
                        .unwrap_or_default();
                    if key == PhaseKey::Isa("PBXHeadersBuildPhase") {
                        if ex.public_headers.contains(rel) {
                            attrs.push(s("Public"));
                        } else if ex.private_headers.contains(rel) {
                            attrs.push(s("Private"));
                        }
                    }
                    if !attrs.is_empty() {
                        settings.insert("ATTRIBUTES".to_string(), Value::Array(attrs));
                    }
                    let bid = format!("{rid}_BF_{target}");
                    let mut bd = vec![("isa", s("PBXBuildFile")), ("fileRef", s(rid))];
                    if !settings.is_empty() {
                        bd.push(("settings", Value::Dict(settings)));
                    }
                    new_objects.push((bid.clone(), dict(bd)));
                    additions.push((target.clone(), key, bid));
                }
            }
        }

        for (id, o) in new_objects {
            self.objects.insert(id, o);
        }
        for (target, key, bid) in additions {
            let phase = match key {
                PhaseKey::Id(id) => id,
                PhaseKey::Isa(isa) => match self.phase_of(&target, isa) {
                    Some(p) => p,
                    None => {
                        // Headers only matter to targets that have a headers phase.
                        if isa == "PBXHeadersBuildPhase" {
                            continue;
                        }
                        self.add_phase(&target, isa)
                    }
                },
            };
            if let Some(Value::Dict(p)) = self.objects.get_mut(&phase) {
                let files = p
                    .entry("files".to_string())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Value::Array(a) = files {
                    a.push(s(&bid));
                }
            }
        }
        self.parents = parents_of(&self.objects);
        Ok(())
    }

    fn exceptions(&self, group: &Value, target: &str) -> Exceptions {
        let mut ex = Exceptions::default();
        for id in strs(group.get("exceptions")) {
            let Ok(e) = self.obj(&id) else { continue };
            match e.get_str("isa") {
                Some("PBXFileSystemSynchronizedBuildFileExceptionSet") => {
                    if e.get_str("target") != Some(target) {
                        continue;
                    }
                    ex.excluded.extend(strs(e.get("membershipExceptions")));
                    ex.public_headers.extend(strs(e.get("publicHeaders")));
                    ex.private_headers.extend(strs(e.get("privateHeaders")));
                    ex.flags
                        .extend(str_map(e.get("additionalCompilerFlagsByRelativePath")));
                    ex.attributes
                        .extend(str_map(e.get("attributesByRelativePath")));
                }
                Some("PBXFileSystemSynchronizedGroupBuildPhaseMembershipExceptionSet") => {
                    let Some(phase) = e.get_str("buildPhase") else {
                        continue;
                    };
                    let in_target = self
                        .obj(target)
                        .ok()
                        .map(|t| strs(t.get("buildPhases")).iter().any(|p| p == phase))
                        .unwrap_or(false);
                    if !in_target {
                        continue;
                    }
                    for f in strs(e.get("membershipExceptions")) {
                        ex.phase_members.push((f, phase.to_string()));
                    }
                    ex.attributes
                        .extend(str_map(e.get("attributesByRelativePath")));
                }
                _ => {}
            }
        }
        ex
    }

    /// The `INFOPLIST_FILE`s a target's configurations name. Xcode never copies
    /// a target's own Info.plist as a resource.
    fn info_plist_paths(&self, target: &str) -> HashSet<PathBuf> {
        let mut out = HashSet::new();
        let mut lists = Vec::new();
        if let Some(l) = self
            .obj(target)
            .ok()
            .and_then(|t| t.get_str("buildConfigurationList"))
        {
            lists.push(l.to_string());
        }
        if let Some(l) = self
            .root_obj()
            .ok()
            .and_then(|r| r.get_str("buildConfigurationList"))
        {
            lists.push(l.to_string());
        }
        for l in lists {
            for c in self.configurations(&l).unwrap_or_default() {
                if let Some(v) = c.settings.get("INFOPLIST_FILE") {
                    let v = v.joined();
                    let v = v
                        .trim_start_matches("$(SRCROOT)/")
                        .trim_start_matches("$(PROJECT_DIR)/")
                        .trim_start_matches("${SRCROOT}/");
                    out.insert(normalize(&self.source_root().join(v)));
                }
            }
        }
        out
    }

    fn phase_of(&self, target: &str, isa: &str) -> Option<String> {
        let t = self.obj(target).ok()?;
        strs(t.get("buildPhases"))
            .into_iter()
            .find(|p| self.obj(p).ok().and_then(|o| o.get_str("isa")) == Some(isa))
    }

    fn add_phase(&mut self, target: &str, isa: &str) -> String {
        let id = format!("{target}_SYNC_{isa}");
        self.objects.insert(
            id.clone(),
            dict(vec![
                ("isa", s(isa)),
                ("buildActionMask", s("2147483647")),
                ("files", Value::Array(Vec::new())),
                ("runOnlyForDeploymentPostprocessing", s("0")),
            ]),
        );
        if let Some(Value::Dict(t)) = self.objects.get_mut(target) {
            let phases = t
                .entry("buildPhases".to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(a) = phases {
                a.push(s(&id));
            }
        }
        id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PhaseKey {
    Isa(&'static str),
    Id(String),
}

/// Removes `.` and `..` components without touching the file system.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn parents_of(objects: &IndexMap<String, Value>) -> HashMap<String, String> {
    let mut parents = HashMap::new();
    for (id, obj) in objects {
        if let Some(children) = obj.get("children").and_then(|c| c.as_array()) {
            for c in children {
                if let Some(cid) = c.as_str() {
                    parents.insert(cid.to_string(), id.clone());
                }
            }
        }
    }
    parents
}

#[cfg(test)]
mod tests {
    use super::*;

    const PBXPROJ: &str = r#"// !$*UTF8*$!
{
  archiveVersion = 1; objectVersion = 77; rootObject = R;
  objects = {
    R = { isa = PBXProject; mainGroup = G; buildConfigurationList = PL; targets = (T); };
    G = { isa = PBXGroup; children = (S, P); sourceTree = "<group>"; };
    S = { isa = PBXFileSystemSynchronizedRootGroup; exceptions = (E, EP); explicitFolders = (Web); path = App; sourceTree = "<group>"; };
    E = { isa = PBXFileSystemSynchronizedBuildFileExceptionSet; membershipExceptions = (Notes.md, Skip); additionalCompilerFlagsByRelativePath = { "Old.m" = "-fno-objc-arc"; }; target = T; };
    EP = { isa = PBXFileSystemSynchronizedGroupBuildPhaseMembershipExceptionSet; buildPhase = CP; membershipExceptions = (Extra.bundle); };
    P = { isa = PBXGroup; children = (A); name = Products; sourceTree = "<group>"; };
    A = { isa = PBXFileReference; explicitFileType = wrapper.application; path = App.app; sourceTree = BUILT_PRODUCTS_DIR; };
    T = { isa = PBXNativeTarget; name = App; buildConfigurationList = TL; buildPhases = (SP, CP); fileSystemSynchronizedGroups = (S); productType = "com.apple.product-type.application"; productReference = A; };
    SP = { isa = PBXSourcesBuildPhase; files = (); };
    CP = { isa = PBXCopyFilesBuildPhase; dstSubfolderSpec = 7; files = (); };
    PL = { isa = XCConfigurationList; buildConfigurations = (PD); };
    PD = { isa = XCBuildConfiguration; name = Release; buildSettings = { }; };
    TL = { isa = XCConfigurationList; buildConfigurations = (TD); };
    TD = { isa = XCBuildConfiguration; name = Release; buildSettings = { INFOPLIST_FILE = App/Info.plist; }; };
  };
}"#;

    #[test]
    fn expands_a_synchronized_folder() {
        let dir = std::env::temp_dir().join(format!("banane-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let proj = dir.join("App.xcodeproj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("project.pbxproj"), PBXPROJ).unwrap();
        let app = dir.join("App");
        for d in [
            "Assets.xcassets/AppIcon.appiconset",
            "Model",
            "Skip",
            "en.lproj",
            "fr.lproj",
            "Extra.bundle",
            "Web/js",
        ] {
            std::fs::create_dir_all(app.join(d)).unwrap();
        }
        for f in [
            "App.swift",
            "Model/Item.swift",
            "Old.m",
            "Old.h",
            "Info.plist",
            "Notes.md",
            "Skip/Gone.swift",
            "App.entitlements",
            "en.lproj/Localizable.strings",
            "fr.lproj/Localizable.strings",
            "Data.json",
            ".DS_Store",
            "Assets.xcassets/Contents.json",
            "Web/js/main.js",
        ] {
            std::fs::write(app.join(f), "").unwrap();
        }
        let p = Project::open(&proj).unwrap();
        let t = p.target("App").unwrap();
        let phases = p.build_phases(&t).unwrap();
        let names = |isa: &str| -> Vec<String> {
            phases
                .iter()
                .find(|ph| ph.isa == isa)
                .map(|ph| {
                    ph.files
                        .iter()
                        .map(|f| f.path.strip_prefix(&app).unwrap().display().to_string())
                        .collect()
                })
                .unwrap_or_default()
        };
        assert_eq!(
            names("PBXSourcesBuildPhase"),
            ["App.swift", "Model/Item.swift", "Old.m"]
        );
        let sources = phases
            .iter()
            .find(|ph| ph.isa == "PBXSourcesBuildPhase")
            .unwrap();
        assert_eq!(
            sources.files[2].compiler_flags.as_deref(),
            Some("-fno-objc-arc")
        );
        // A resources phase is added; the Info.plist, the entitlements, the
        // header and the excluded files are left out. The localized strings
        // are a variant group, which lives in its parent's folder.
        assert_eq!(
            names("PBXResourcesBuildPhase"),
            ["Assets.xcassets", "Data.json", "Web", ""]
        );
        let res = phases
            .iter()
            .find(|ph| ph.isa == "PBXResourcesBuildPhase")
            .unwrap();
        assert_eq!(res.files[3].isa, "PBXVariantGroup");
        assert_eq!(names("PBXCopyFilesBuildPhase"), ["Extra.bundle"]);

        // The PIF sees ordinary groups.
        let pif = p.to_pif().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let tree = &pif[1]["contents"]["groupTree"]["children"][0];
        assert_eq!(tree["type"], "group");
        assert_eq!(tree["path"], "App");
    }
}
