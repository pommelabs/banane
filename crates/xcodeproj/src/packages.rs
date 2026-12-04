//! Swift package references in a project (`XCRemoteSwiftPackageReference`,
//! `XCLocalSwiftPackageReference`) and the package products its targets use
//! (`XCSwiftPackageProductDependency`).

use crate::Project;
use anyhow::{anyhow, bail, Result};
use std::path::PathBuf;

/// The package identity of products that come from a local package in the
/// project's file tree, whichever one it is ([`Project::tree_packages`]).
pub const TREE_PACKAGE: &str = "";

/// Which versions of a remote package a project accepts.
#[derive(Debug, Clone, PartialEq)]
pub enum Requirement {
    Exact(String),
    UpToNextMajor(String),
    UpToNextMinor(String),
    /// `minimum..<maximum`.
    Range(String, String),
    Branch(String),
    Revision(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PackageSource {
    Remote {
        url: String,
        requirement: Requirement,
    },
    Local {
        path: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PackageRef {
    /// SwiftPM's identity: the last path component, without `.git`, lowercased.
    pub identity: String,
    pub source: PackageSource,
}

/// SwiftPM's identity for a package URL or path.
pub fn identity(location: &str) -> String {
    let last = location
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\', ':'])
        .next()
        .unwrap_or(location);
    last.strip_suffix(".git").unwrap_or(last).to_lowercase()
}

impl Project {
    /// The packages the project refers to, in the project's order, then
    /// the local packages in its file tree.
    pub fn package_references(&self) -> Result<Vec<PackageRef>> {
        let mut out: Vec<PackageRef> = Vec::new();
        for id in crate::pif::strs(self.root_obj()?.get("packageReferences")) {
            out.push(self.package_reference(&id)?);
        }
        for r in self.tree_packages() {
            if !out.iter().any(|x| x.identity == r.identity) {
                out.push(r);
            }
        }
        Ok(out)
    }

    /// Local packages added to the project by dragging their folder into the
    /// file tree, as Xcode allows: a file reference to a directory holding a
    /// `Package.swift`, with no package reference. Their products are used
    /// through `XCSwiftPackageProductDependency` objects with no `package`.
    pub fn tree_packages(&self) -> Vec<PackageRef> {
        let mut ids: Vec<&String> = self
            .objects
            .iter()
            .filter(|(_, o)| o.get_str("isa") == Some("PBXFileReference"))
            .filter(|(_, o)| {
                let t = o
                    .get_str("lastKnownFileType")
                    .or_else(|| o.get_str("explicitFileType"))
                    .unwrap_or("");
                t == "wrapper" || t.starts_with("folder")
            })
            .map(|(id, _)| id)
            .collect();
        ids.sort();
        let mut out: Vec<PackageRef> = Vec::new();
        for id in ids {
            let Ok((path, tree)) = self.file_path(id) else {
                continue;
            };
            if !matches!(tree.as_str(), "<group>" | "SOURCE_ROOT" | "<absolute>")
                || !path.join("Package.swift").is_file()
            {
                continue;
            }
            let path = crate::pif::canonicalize(&path).unwrap_or(path);
            let r = PackageRef {
                identity: identity(&path.to_string_lossy()),
                source: PackageSource::Local { path },
            };
            if !out.iter().any(|x| x.identity == r.identity) {
                out.push(r);
            }
        }
        out
    }

    pub(crate) fn package_reference(&self, id: &str) -> Result<PackageRef> {
        let o = self.obj(id)?;
        match o.get_str("isa") {
            Some("XCRemoteSwiftPackageReference") => {
                let url = o
                    .get_str("repositoryURL")
                    .ok_or_else(|| anyhow!("package reference {id} has no repositoryURL"))?;
                let r = o
                    .get("requirement")
                    .ok_or_else(|| anyhow!("package {url} has no requirement"))?;
                let field = |k: &str| {
                    r.get_str(k)
                        .map(str::to_string)
                        .ok_or_else(|| anyhow!("package {url}: requirement has no {k}"))
                };
                let requirement = match r.get_str("kind").unwrap_or("") {
                    "exactVersion" => Requirement::Exact(field("version")?),
                    "upToNextMajorVersion" => Requirement::UpToNextMajor(field("minimumVersion")?),
                    "upToNextMinorVersion" => Requirement::UpToNextMinor(field("minimumVersion")?),
                    "versionRange" => {
                        Requirement::Range(field("minimumVersion")?, field("maximumVersion")?)
                    }
                    "branch" => Requirement::Branch(field("branch")?),
                    "revision" => Requirement::Revision(field("revision")?),
                    other => bail!("package {url}: unknown requirement kind {other:?}"),
                };
                Ok(PackageRef {
                    identity: identity(url),
                    source: PackageSource::Remote {
                        url: url.to_string(),
                        requirement,
                    },
                })
            }
            Some("XCLocalSwiftPackageReference") => {
                let rel = o
                    .get_str("relativePath")
                    .ok_or_else(|| anyhow!("local package reference {id} has no relativePath"))?;
                let path = self.dir.join(rel);
                let path = crate::pif::canonicalize(&path).unwrap_or(path);
                Ok(PackageRef {
                    identity: identity(&path.to_string_lossy()),
                    source: PackageSource::Local { path },
                })
            }
            other => bail!("{id} is a {other:?}, not a package reference"),
        }
    }

    /// The `(package identity, product name)` of an
    /// `XCSwiftPackageProductDependency`. A product of a local package in the
    /// file tree has no package; its identity is [`TREE_PACKAGE`].
    pub(crate) fn package_product(&self, id: &str) -> Result<(String, String)> {
        let o = self.obj(id)?;
        let product = o
            .get_str("productName")
            .ok_or_else(|| anyhow!("package product {id} has no productName"))?;
        // Plugins are spelled "plugin:Name".
        let product = product.strip_prefix("plugin:").unwrap_or(product);
        let package = match o.get_str("package") {
            Some(p) => self.package_reference(p)?.identity,
            // No package: a local package dragged into the project tree.
            None => TREE_PACKAGE.to_string(),
        };
        Ok((package, product.to_string()))
    }

    /// Every package product a target in this project links.
    pub fn package_products(&self) -> Result<Vec<(String, String)>> {
        let mut out = Vec::new();
        for t in crate::pif::strs(self.root_obj()?.get("targets")) {
            for p in crate::pif::strs(self.obj(&t)?.get("packageProductDependencies")) {
                let pp = self.package_product(&p)?;
                if !out.contains(&pp) {
                    out.push(pp);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::identity;

    #[test]
    fn identities() {
        assert_eq!(
            identity("https://github.com/apple/swift-collections.git"),
            "swift-collections"
        );
        assert_eq!(identity("git@github.com:Foo/Bar"), "bar");
        assert_eq!(identity("/src/MyPackage/"), "mypackage");
        assert_eq!(
            identity(r"D:\a\SourcePackages\checkouts\swift-collections"),
            "swift-collections"
        );
    }
}
