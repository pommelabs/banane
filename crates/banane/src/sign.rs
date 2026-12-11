//! Code signing through the apple-codesign crate (rcodesign's library).
//!
//! An identity of `None` signs ad hoc ("Sign to Run Locally"). Which
//! identity, profile and entitlements to use is decided in
//! [`crate::provisioning`]; this only applies them.
//!
//! A bundle is signed inside-out in one pass: apple-codesign signs nested
//! bundles (frameworks, app extensions) before the bundle holding them, as
//! Xcode's CodeSign steps run for each embedded product before the app.
//! Each nested bundle gets its own entitlements, from [`Nested`]; nested
//! bundles without any are signed without entitlements, as Xcode signs
//! frameworks.

use crate::provisioning::Identity;
use anyhow::{anyhow, Result};
use apple_codesign::{Blob, SettingsScope, SigningSettings, UnifiedSigner};
use std::path::{Path, PathBuf};

/// A bundle inside the one being signed, by its path relative to it
/// (`PlugIns/Widget.appex`).
pub struct Nested {
    pub path: String,
    pub entitlements_xml: Option<String>,
}

pub struct SignRequest<'a> {
    pub path: &'a Path,
    /// `None` signs ad hoc.
    pub identity: Option<&'a Identity>,
    pub entitlements_xml: Option<String>,
    pub identifier: Option<String>,
    pub nested: Vec<Nested>,
}

/// Signs a bundle or binary in place. Returns the identity's name, or `-`.
pub fn sign(req: &SignRequest) -> Result<String> {
    // A static framework's "executable" is an ar archive. Apple's codesign
    // signs it with a detached signature, which apple-codesign can't make;
    // it is linked into the app and never shipped, so leave it unsigned.
    if let Some(exe) = bundle_executable(req.path) {
        if !is_macho(&exe) {
            eprintln!(
                "codesign: note: {} has no Mach-O executable (a static framework?); not signed",
                req.path.display()
            );
            return Ok(match req.identity {
                Some(id) => id.name.clone(),
                None => "-".to_string(),
            });
        }
    }
    let mut settings = SigningSettings::default();
    if let Some(xml) = &req.entitlements_xml {
        settings
            .set_entitlements_xml(SettingsScope::Main, xml)
            .map_err(|e| anyhow!("{e}"))?;
    }
    for n in &req.nested {
        if let Some(xml) = &n.entitlements_xml {
            settings
                .set_entitlements_xml(SettingsScope::Path(n.path.clone()), xml)
                .map_err(|e| anyhow!("{e}"))?;
        }
    }
    if let Some(id) = &req.identifier {
        settings.set_binary_identifier(SettingsScope::Main, id);
    }
    let described = match req.identity {
        Some(id) => {
            settings.set_signing_key(&id.key, id.cert.clone());
            settings.chain_apple_certificates();
            settings.set_team_id_from_signing_certificate();
            id.name.clone()
        }
        None => "-".to_string(),
    };
    UnifiedSigner::new(settings)
        .sign_path_in_place(req.path)
        .map_err(|e| anyhow!("signing {}: {e}", req.path.display()))?;
    Ok(described)
}

/// What a signed Mach-O's signature says, as `codesign -d` shows it.
#[derive(Debug, Default)]
pub struct SignatureInfo {
    pub identifier: String,
    pub team: Option<String>,
    /// The signing certificate's chain, leaf first, by common name; empty
    /// for an ad hoc signature.
    pub authorities: Vec<String>,
    pub entitlements_xml: Option<String>,
    pub cdhash: String,
    pub flags: String,
}

/// Reads the signature of a Mach-O file (the first slice of a universal
/// one). `None` when it isn't signed.
pub fn read_signature(path: &Path) -> Result<Option<SignatureInfo>> {
    use anyhow::Context;
    let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let mach = apple_codesign::MachFile::parse(&data).map_err(|e| anyhow!("{e}"))?;
    let Some(macho) = mach.iter_macho().next() else {
        return Ok(None);
    };
    let Some(sig) = macho.code_signature().map_err(|e| anyhow!("{e}"))? else {
        return Ok(None);
    };
    let mut info = SignatureInfo::default();
    if let Some(cd) = sig.code_directory().map_err(|e| anyhow!("{e}"))? {
        info.identifier = cd.ident.to_string();
        info.team = cd.team_name.as_ref().map(|t| t.to_string());
        info.flags = format!("{:?}", cd.flags);
        if let Ok(h) = cd.digest_with(cd.digest_type) {
            info.cdhash = h.iter().take(20).map(|b| format!("{b:02x}")).collect();
        }
    }
    if let Some(e) = sig.entitlements().map_err(|e| anyhow!("{e}"))? {
        info.entitlements_xml = Some(e.as_str().to_string());
    }
    if let Some(sd) = sig.signed_data().map_err(|e| anyhow!("{e}"))? {
        let certs: Vec<_> = sd.certificates().collect();
        // The leaf is the one that issued no other in the chain.
        let mut ordered = Vec::new();
        if let Some(leaf) = certs.iter().find(|c| {
            !certs.iter().any(|o| {
                o.issuer_name() == c.subject_name() && o.subject_name() != c.subject_name()
            })
        }) {
            let mut cur = *leaf;
            loop {
                ordered.push(cur.subject_common_name().unwrap_or_default());
                match certs.iter().find(|c| {
                    c.subject_name() == cur.issuer_name() && c.subject_name() != cur.subject_name()
                }) {
                    Some(next) if ordered.len() < 8 => cur = next,
                    _ => break,
                }
            }
        }
        info.authorities = ordered;
    }
    Ok(Some(info))
}

/// The main executable of a bundle: Info.plist's CFBundleExecutable, else
/// the bundle's name without its extension. None for a file or a bundle
/// without one.
fn bundle_executable(path: &Path) -> Option<PathBuf> {
    if !path.is_dir() {
        return None;
    }
    let name = ["Info.plist", "Contents/Info.plist", "Resources/Info.plist"]
        .iter()
        .find_map(|p| plist::Value::from_file(path.join(p)).ok())
        .and_then(|v| {
            v.as_dictionary()?
                .get("CFBundleExecutable")?
                .as_string()
                .map(str::to_string)
        })
        .or_else(|| Some(path.file_stem()?.to_str()?.to_string()))?;
    [path.join(&name), path.join("Contents/MacOS").join(&name)]
        .into_iter()
        .find(|p| p.is_file())
}

/// Whether a file starts with a Mach-O or universal binary magic number.
fn is_macho(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map(|_| {
            matches!(
                u32::from_be_bytes(magic),
                0xfeedface | 0xfeedfacf | 0xcefaedfe | 0xcffaedfe | 0xcafebabe | 0xbebafeca
            )
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod static_framework_tests {
    use super::*;

    #[test]
    fn leaves_static_frameworks_unsigned() {
        let dir = std::env::temp_dir().join(format!("banane-static-fw-{}", std::process::id()));
        let fw = dir.join("Pods_Runner.framework");
        std::fs::create_dir_all(&fw).unwrap();
        std::fs::write(fw.join("Pods_Runner"), b"!<arch>\n").unwrap();
        assert_eq!(bundle_executable(&fw), Some(fw.join("Pods_Runner")));
        assert!(!is_macho(&fw.join("Pods_Runner")));
        let req = SignRequest {
            path: &fw,
            identity: None,
            entitlements_xml: None,
            identifier: None,
            nested: Vec::new(),
        };
        assert_eq!(sign(&req).unwrap(), "-");
        assert!(!fw.join("_CodeSignature").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod reserved_size_tests {
    use apple_codesign::apple_reserved_size;

    fn superblob(cms_len: Option<usize>) -> Vec<u8> {
        let mut blobs: Vec<(u32, Vec<u8>)> = vec![(0, {
            let mut b = 0xfade0c02u32.to_be_bytes().to_vec();
            b.extend(100u32.to_be_bytes());
            b.resize(100, 0);
            b
        })];
        if let Some(n) = cms_len {
            let mut b = 0xfade0b01u32.to_be_bytes().to_vec();
            b.extend((n as u32).to_be_bytes());
            b.resize(n, 0);
            blobs.push((0x10000, b));
        }
        let header = 12 + 8 * blobs.len();
        let total = header + blobs.iter().map(|b| b.1.len()).sum::<usize>();
        let mut out = 0xfade0cc0u32.to_be_bytes().to_vec();
        out.extend((total as u32).to_be_bytes());
        out.extend((blobs.len() as u32).to_be_bytes());
        let mut off = header;
        for (slot, b) in &blobs {
            out.extend(slot.to_be_bytes());
            out.extend((off as u32).to_be_bytes());
            off += b.len();
        }
        for (_, b) in &blobs {
            out.extend(b);
        }
        out
    }

    #[test]
    fn reserves_like_apple_codesign() {
        // Ad hoc: the superblob's own size, rounded up to 16.
        let adhoc = superblob(Some(8));
        assert_eq!(adhoc.len(), 12 + 16 + 100 + 8);
        assert_eq!(apple_reserved_size(&adhoc, false).unwrap(), 144);
        // With an identity, the CMS blob counts as 18000 bytes.
        let signed = superblob(Some(4789));
        assert_eq!(
            apple_reserved_size(&signed, true).unwrap(),
            (12 + 16 + 100 + 18000_usize).div_ceil(16) * 16
        );
        let bare = superblob(None);
        assert_eq!(
            apple_reserved_size(&bare, true).unwrap(),
            (12 + 8 + 100 + 8 + 18000_usize).div_ceil(16) * 16
        );
    }
}
