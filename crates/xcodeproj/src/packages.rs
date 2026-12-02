//! Swift package references in a project (`XCRemoteSwiftPackageReference`,
//! `XCLocalSwiftPackageReference`) and the package products its targets use
//! (`XCSwiftPackageProductDependency`).

use crate::Project;
use anyhow::{anyhow, bail, Result};
use std::path::PathBuf;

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
    /// The packages the project refers to, in the project's order.
    pub fn package_references(&self) -> Result<Vec<PackageRef>> {
        let mut out = Vec::new();
        for id in crate::pif::strs(self.root_obj()?.get("packageReferences")) {
            out.push(self.package_reference(&id)?);
        }
        Ok(out)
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
    /// `XCSwiftPackageProductDependency`.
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
            None => bail!("package product {product} has no package reference"),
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
