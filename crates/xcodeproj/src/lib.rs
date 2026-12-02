//! Reads Xcode projects (`.xcodeproj`), shared schemes and `.xcconfig` files,
//! and resolves build settings the way Xcode layers them.

pub mod packages;
pub mod pif;
pub mod settings;
mod sync;

use anyhow::{anyhow, bail, Context, Result};
use indexmap::IndexMap;
use openstep_plist::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub use settings::{expand, Settings};

/// A loaded `.xcodeproj` bundle.
#[derive(Debug, Clone)]
pub struct Project {
    /// Path to the `.xcodeproj` directory.
    pub path: PathBuf,
    /// The directory containing the `.xcodeproj` (`PROJECT_DIR`, `SRCROOT`).
    pub dir: PathBuf,
    /// Project name (the bundle's file stem).
    pub name: String,
    objects: IndexMap<String, Value>,
    root: String,
    parents: HashMap<String, String>,
}

/// A target and the parts banane needs from it.
#[derive(Debug, Clone)]
pub struct Target {
    pub id: String,
    pub name: String,
    pub product_name: Option<String>,
    pub product_type: Option<String>,
    pub isa: String,
}

/// A build phase of a target.
#[derive(Debug, Clone)]
pub struct BuildPhase {
    pub isa: String,
    pub name: Option<String>,
    pub files: Vec<FileRef>,
    /// For `PBXShellScriptBuildPhase`: the shell and the script text.
    pub shell_path: Option<String>,
    pub shell_script: Option<String>,
    /// For script phases: run only when installing (archiving).
    pub run_only_for_deployment_postprocessing: bool,
}

/// A file referenced from a build phase, with its path resolved.
#[derive(Debug, Clone)]
pub struct FileRef {
    pub id: String,
    pub isa: String,
    /// Resolved path. For `SDKROOT`-relative files this is relative to the SDK.
    pub path: PathBuf,
    pub source_tree: String,
    pub file_type: Option<String>,
    /// Compiler flags set on this file in the build phase.
    pub compiler_flags: Option<String>,
    /// For a `PBXVariantGroup` (a localized resource): the resolved path of
    /// each localization, such as `Base.lproj/Main.storyboard`.
    pub variants: Vec<PathBuf>,
}

/// One named build configuration (Debug, Release, ...) at project or target level.
#[derive(Debug, Clone)]
pub struct BuildConfiguration {
    pub name: String,
    pub settings: IndexMap<String, SettingValue>,
    /// Resolved path of the base `.xcconfig`, if any.
    pub base_xcconfig: Option<PathBuf>,
}

/// A build setting value as written: a string or a list.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingValue {
    String(String),
    List(Vec<String>),
}

impl SettingValue {
    /// The value as a single string, lists joined with spaces (quoting items that contain spaces).
    pub fn joined(&self) -> String {
        match self {
            SettingValue::String(s) => s.clone(),
            SettingValue::List(l) => l
                .iter()
                .map(|s| {
                    if s.contains(' ') && !s.starts_with('"') {
                        format!("\"{s}\"")
                    } else {
                        s.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}

impl Project {
    /// Opens a `.xcodeproj` directory.
    pub fn open(path: impl AsRef<Path>) -> Result<Project> {
        let path = path.as_ref().to_path_buf();
        let pbx = path.join("project.pbxproj");
        let text =
            std::fs::read_to_string(&pbx).with_context(|| format!("reading {}", pbx.display()))?;
        let doc =
            openstep_plist::parse(&text).with_context(|| format!("parsing {}", pbx.display()))?;
        let objects = doc
            .get("objects")
            .and_then(|o| o.as_dict())
            .ok_or_else(|| anyhow!("{} has no objects", pbx.display()))?
            .clone();
        let root = doc
            .get_str("rootObject")
            .ok_or_else(|| anyhow!("{} has no rootObject", pbx.display()))?
            .to_string();
        let parents = sync::parents_of(&objects);
        let dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let dir = if dir.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            dir
        };
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Project")
            .to_string();
        let mut project = Project {
            path,
            dir,
            name,
            objects,
            root,
            parents,
        };
        project.expand_synchronized_groups()?;
        Ok(project)
    }

    fn obj(&self, id: &str) -> Result<&Value> {
        self.objects
            .get(id)
            .ok_or_else(|| anyhow!("project object {id} is missing"))
    }

    fn root_obj(&self) -> Result<&Value> {
        self.obj(&self.root)
    }

    /// The project's source root: `PROJECT_DIR` plus any `projectDirPath`.
    pub fn source_root(&self) -> PathBuf {
        let extra = self
            .root_obj()
            .ok()
            .and_then(|r| r.get_str("projectDirPath"))
            .unwrap_or("");
        if extra.is_empty() {
            self.dir.clone()
        } else {
            self.dir.join(extra)
        }
    }

    /// All targets in project order.
    pub fn targets(&self) -> Result<Vec<Target>> {
        let ids = self
            .root_obj()?
            .get("targets")
            .and_then(|t| t.as_array())
            .map(<[Value]>::to_vec)
            .unwrap_or_default();
        ids.iter()
            .filter_map(|v| v.as_str())
            .map(|id| {
                let o = self.obj(id)?;
                Ok(Target {
                    id: id.to_string(),
                    name: o.get_str("name").unwrap_or(id).to_string(),
                    product_name: o.get_str("productName").map(str::to_string),
                    product_type: o.get_str("productType").map(str::to_string),
                    isa: o.get_str("isa").unwrap_or("").to_string(),
                })
            })
            .collect()
    }

    pub fn target(&self, name: &str) -> Result<Target> {
        self.targets()?
            .into_iter()
            .find(|t| t.name == name)
            .ok_or_else(|| anyhow!("project {} has no target named {name}", self.name))
    }

    /// Build configurations of the project itself.
    pub fn project_configurations(&self) -> Result<Vec<BuildConfiguration>> {
        let list = self
            .root_obj()?
            .get_str("buildConfigurationList")
            .ok_or_else(|| anyhow!("project has no buildConfigurationList"))?;
        self.configurations(list)
    }

    /// Build configurations of a target.
    pub fn target_configurations(&self, target: &Target) -> Result<Vec<BuildConfiguration>> {
        let list = self
            .obj(&target.id)?
            .get_str("buildConfigurationList")
            .ok_or_else(|| anyhow!("target {} has no buildConfigurationList", target.name))?;
        self.configurations(list)
    }

    /// The default configuration name for command-line builds (usually Release).
    pub fn default_configuration(&self) -> Result<String> {
        let list = self
            .root_obj()?
            .get_str("buildConfigurationList")
            .unwrap_or("");
        let from_list = self
            .obj(list)
            .ok()
            .and_then(|l| l.get_str("defaultConfigurationName"))
            .map(str::to_string);
        Ok(from_list.unwrap_or_else(|| "Release".to_string()))
    }

    fn configurations(&self, list_id: &str) -> Result<Vec<BuildConfiguration>> {
        let list = self.obj(list_id)?;
        let ids = list
            .get("buildConfigurations")
            .and_then(|c| c.as_array())
            .map(<[Value]>::to_vec)
            .unwrap_or_default();
        let mut out = Vec::new();
        for id in ids.iter().filter_map(|v| v.as_str()) {
            let o = self.obj(id)?;
            let mut settings = IndexMap::new();
            if let Some(bs) = o.get("buildSettings").and_then(|b| b.as_dict()) {
                for (k, v) in bs {
                    let sv = match v {
                        Value::String(s) => SettingValue::String(s.clone()),
                        Value::Array(a) => SettingValue::List(
                            a.iter()
                                .filter_map(|x| x.as_str().map(str::to_string))
                                .collect(),
                        ),
                        _ => continue,
                    };
                    settings.insert(k.clone(), sv);
                }
            }
            let base_xcconfig = match o.get_str("baseConfigurationReference") {
                Some(r) => Some(self.file_path(r)?.0),
                None => None,
            };
            out.push(BuildConfiguration {
                name: o.get_str("name").unwrap_or("").to_string(),
                settings,
                base_xcconfig,
            });
        }
        Ok(out)
    }

    /// Build phases of a target, with file references resolved.
    pub fn build_phases(&self, target: &Target) -> Result<Vec<BuildPhase>> {
        let t = self.obj(&target.id)?;
        let ids = t
            .get("buildPhases")
            .and_then(|p| p.as_array())
            .map(<[Value]>::to_vec)
            .unwrap_or_default();
        let mut phases = Vec::new();
        for pid in ids.iter().filter_map(|v| v.as_str()) {
            let p = self.obj(pid)?;
            let isa = p.get_str("isa").unwrap_or("").to_string();
            let mut files = Vec::new();
            for bf in p
                .get("files")
                .and_then(|f| f.as_array())
                .map(<[Value]>::to_vec)
                .unwrap_or_default()
                .iter()
                .filter_map(|v| v.as_str())
            {
                let b = self.obj(bf)?;
                let flags = b
                    .get("settings")
                    .and_then(|s| s.get_str("COMPILER_FLAGS"))
                    .map(str::to_string);
                let Some(fref) = b.get_str("fileRef") else {
                    // Swift package products and similar; not supported yet.
                    continue;
                };
                let (path, source_tree) = self.file_path(fref)?;
                let f = self.obj(fref)?;
                let mut variants = Vec::new();
                if f.get_str("isa") == Some("PBXVariantGroup") {
                    for c in f
                        .get("children")
                        .and_then(|c| c.as_array())
                        .map(<[Value]>::to_vec)
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|v| v.as_str())
                    {
                        variants.push(self.file_path(c)?.0);
                    }
                }
                files.push(FileRef {
                    id: fref.to_string(),
                    isa: f.get_str("isa").unwrap_or("").to_string(),
                    path,
                    source_tree,
                    file_type: f
                        .get_str("lastKnownFileType")
                        .or_else(|| f.get_str("explicitFileType"))
                        .map(str::to_string),
                    compiler_flags: flags,
                    variants,
                });
            }
            phases.push(BuildPhase {
                isa,
                name: p.get_str("name").map(str::to_string),
                files,
                shell_path: p.get_str("shellPath").map(str::to_string),
                shell_script: p.get_str("shellScript").map(str::to_string),
                run_only_for_deployment_postprocessing: p
                    .get_str("runOnlyForDeploymentPostprocessing")
                    == Some("1"),
            });
        }
        Ok(phases)
    }

    /// Every file reference in the project, resolved (used to find header directories).
    pub fn all_file_paths(&self) -> Vec<PathBuf> {
        self.objects
            .iter()
            .filter(|(_, o)| o.get_str("isa") == Some("PBXFileReference"))
            .filter_map(|(id, _)| self.file_path(id).ok())
            .filter(|(_, tree)| tree == "<group>" || tree == "SOURCE_ROOT" || tree == "<absolute>")
            .map(|(p, _)| p)
            .collect()
    }

    /// Resolves a file or group reference to a path and returns its source tree.
    /// Paths for `<group>`, `SOURCE_ROOT` and `<absolute>` are filesystem paths;
    /// other trees (e.g. `SDKROOT`, `BUILT_PRODUCTS_DIR`) are returned relative to that root.
    pub fn file_path(&self, id: &str) -> Result<(PathBuf, String)> {
        let o = self.obj(id)?;
        let tree = o.get_str("sourceTree").unwrap_or("<group>").to_string();
        let own = o.get_str("path").unwrap_or("");
        match tree.as_str() {
            "<absolute>" => Ok((PathBuf::from(own), tree)),
            "SOURCE_ROOT" => Ok((self.source_root().join(own), tree)),
            "<group>" => {
                let base = match self.parents.get(id) {
                    Some(parent) => self.file_path(parent)?.0,
                    None => self.source_root(),
                };
                Ok((if own.is_empty() { base } else { base.join(own) }, tree))
            }
            _ => Ok((PathBuf::from(own), tree)),
        }
    }

    /// Settings for a target and configuration, layered as Xcode does:
    /// banane defaults, project xcconfig, project settings, target xcconfig,
    /// target settings, then overrides (from the command line).
    pub fn resolve_settings(
        &self,
        target: &Target,
        configuration: &str,
        defaults: Settings,
        overrides: &[(String, String)],
    ) -> Result<Settings> {
        let pc = self.project_configurations()?;
        let tc = self.target_configurations(target)?;
        let pick =
            |list: &[BuildConfiguration]| list.iter().find(|c| c.name == configuration).cloned();
        let Some(pconf) = pick(&pc) else {
            bail!("project {} has no {configuration} configuration", self.name)
        };
        let tconf = pick(&tc);

        let mut s = defaults;
        if let Some(x) = &pconf.base_xcconfig {
            s.push_layer(settings::read_xcconfig(x)?);
        }
        s.push_layer(
            pconf
                .settings
                .iter()
                .map(|(k, v)| (k.clone(), v.joined()))
                .collect(),
        );
        if let Some(t) = &tconf {
            if let Some(x) = &t.base_xcconfig {
                s.push_layer(settings::read_xcconfig(x)?);
            }
            s.push_layer(
                t.settings
                    .iter()
                    .map(|(k, v)| (k.clone(), v.joined()))
                    .collect(),
            );
        }
        if !overrides.is_empty() {
            s.push_layer(overrides.iter().cloned().collect());
        }
        Ok(s)
    }
}

/// A shared scheme's build entries.
#[derive(Debug, Clone)]
pub struct Scheme {
    pub name: String,
    /// Target names to build, from `BuildableReference BlueprintName`.
    pub targets: Vec<String>,
    /// The archive action's build configuration, if set.
    pub archive_configuration: Option<String>,
    /// The launch action's build configuration, if set.
    pub launch_configuration: Option<String>,
}

/// Finds a scheme by name in `<xcodeproj>/xcshareddata/xcschemes`, falling back
/// to the implicit scheme Xcode creates for a target of the same name.
pub fn find_scheme(project: &Project, name: &str) -> Result<Scheme> {
    let file = project
        .path
        .join("xcshareddata/xcschemes")
        .join(format!("{name}.xcscheme"));
    if let Ok(xml) = std::fs::read_to_string(&file) {
        return Ok(parse_scheme(name, &xml));
    }
    let target = project
        .target(name)
        .with_context(|| format!("no shared scheme or target named {name}"))?;
    Ok(Scheme {
        name: name.into(),
        targets: vec![target.name],
        archive_configuration: None,
        launch_configuration: None,
    })
}

/// Lists shared scheme names in a project.
pub fn scheme_names(project: &Project) -> Vec<String> {
    let dir = project.path.join("xcshareddata/xcschemes");
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".xcscheme"))
                .map(str::to_string)
        })
        .collect();
    names.sort();
    names
}

fn xml_attr(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr} = \"");
    let alt = format!("{attr}=\"");
    let (start, len) = tag
        .find(&needle)
        .map(|i| (i, needle.len()))
        .or_else(|| tag.find(&alt).map(|i| (i, alt.len())))?;
    let rest = &tag[start + len..];
    rest.find('"').map(|e| rest[..e].to_string())
}

/// Byte offset of the first `<name` start tag (followed by whitespace, `/` or `>`).
fn find_tag(xml: &str, name: &str) -> Option<usize> {
    let open = format!("<{name}");
    let mut from = 0;
    while let Some(i) = xml[from..].find(&open) {
        let at = from + i;
        match xml[at + open.len()..].chars().next() {
            Some(c) if c.is_whitespace() || c == '>' || c == '/' => return Some(at),
            _ => from = at + open.len(),
        }
    }
    None
}

fn parse_scheme(name: &str, xml: &str) -> Scheme {
    let mut targets = Vec::new();
    let build_section = match (find_tag(xml, "BuildAction"), xml.find("</BuildAction>")) {
        (Some(a), Some(b)) if a < b => &xml[a..b],
        _ => "",
    };
    for chunk in build_section.split("<BuildableReference").skip(1) {
        let tag = chunk.split('>').next().unwrap_or("");
        if let Some(t) = xml_attr(tag, "BlueprintName") {
            if !targets.contains(&t) {
                targets.push(t);
            }
        }
    }
    let action_config = |action: &str| {
        find_tag(xml, action).and_then(|i| {
            xml_attr(
                xml[i..].split('>').next().unwrap_or(""),
                "buildConfiguration",
            )
        })
    };
    Scheme {
        name: name.into(),
        targets,
        archive_configuration: action_config("ArchiveAction"),
        launch_configuration: action_config("LaunchAction"),
    }
}

/// Finds the `.xcodeproj` in a directory when exactly one exists.
pub fn find_project_in(dir: &Path) -> Result<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "xcodeproj"))
        .collect();
    found.sort();
    match found.len() {
        0 => bail!(
            "the directory {} does not contain an Xcode project",
            dir.display()
        ),
        1 => Ok(found.remove(0)),
        _ => bail!(
            "the directory {} contains {} projects; specify one with -project",
            dir.display(),
            found.len()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scheme() {
        let xml = r#"<Scheme><BuildAction
      parallelizeBuildables = "YES"><BuildActionEntries><BuildActionEntry>
            <BuildableReference BuildableIdentifier = "primary" BlueprintIdentifier = "X" BuildableName = "Hello.app" BlueprintName = "Hello" ReferencedContainer = "container:Hello.xcodeproj">
            </BuildableReference></BuildActionEntry></BuildActionEntries></BuildAction>
            <LaunchAction buildConfiguration = "Debug"></LaunchAction><ArchiveAction buildConfiguration = "Release" revealArchiveInOrganizer = "YES"></ArchiveAction></Scheme>"#;
        let s = parse_scheme("Hello", xml);
        assert_eq!(s.targets, vec!["Hello"]);
        assert_eq!(s.archive_configuration.as_deref(), Some("Release"));
        assert_eq!(s.launch_configuration.as_deref(), Some("Debug"));
    }
}
