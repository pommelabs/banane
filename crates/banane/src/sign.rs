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
mod apple_layout_tests {
    use apple_codesign::{
        apple_cms_encoding, apple_signature_reservation, SigningSettings, APPLE_CMS_ALLOWANCE,
    };

    /// A superblob with blobs of the given (slot, length) sizes.
    fn superblob(blobs: &[(u32, usize)]) -> Vec<u8> {
        let header = 12 + 8 * blobs.len();
        let total = header + blobs.iter().map(|b| b.1).sum::<usize>();
        let mut v = Vec::new();
        v.extend_from_slice(&0xfade_0cc0u32.to_be_bytes());
        v.extend_from_slice(&(total as u32).to_be_bytes());
        v.extend_from_slice(&(blobs.len() as u32).to_be_bytes());
        let mut offset = header;
        for (slot, len) in blobs {
            v.extend_from_slice(&slot.to_be_bytes());
            v.extend_from_slice(&(offset as u32).to_be_bytes());
            offset += len;
        }
        for (_, len) in blobs {
            v.extend_from_slice(&0xfade_0b01u32.to_be_bytes());
            v.extend_from_slice(&(*len as u32).to_be_bytes());
            v.resize(v.len() + len - 8, 0);
        }
        v
    }

    #[test]
    fn reserves_what_apple_codesign_does() {
        // Blob sizes from Apple's codesign signing HelloObjC (Xcode 27.2).
        // Ad hoc: an empty CMS blob, 1648 reserved.
        let adhoc = superblob(&[(0, 873), (2, 12), (5, 491), (7, 201), (0x10000, 8)]);
        assert_eq!(
            apple_signature_reservation(&adhoc, &SigningSettings::default()),
            Some(1648)
        );
        // An Apple Development identity: 19664 reserved for a 4781-byte
        // CMS signature, the same allowance whatever the CMS size.
        let id = crate::provisioning::tests::identity();
        let mut settings = SigningSettings::default();
        settings.set_signing_key(&id.key, id.cert.clone());
        for cms in [4781, 2062, 9000] {
            let signed = superblob(&[(0, 884), (2, 180), (5, 390), (7, 143), (0x10000, 8 + cms)]);
            assert_eq!(
                apple_signature_reservation(&signed, &settings),
                Some(19664),
                "CMS of {cms} bytes"
            );
        }
        assert_eq!(APPLE_CMS_ALLOWANCE, 18000);
    }

    #[test]
    fn encodes_cms_outer_layers_as_apple_does() {
        // ContentInfo { signedData, [0] { SignedData { version,
        // digestAlgorithms, encapContentInfo { data }, certificates [0],
        // signerInfos } } }, with tiny stand-ins for the inner values.
        let oid_signed = [
            0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02,
        ];
        let oid_data = [
            0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01,
        ];
        let version = [0x02, 0x01, 0x01];
        let algs = [0x31, 0x00];
        let certs = [0xa0, 0x02, 0x04, 0x00];
        let signers = [0x31, 0x02, 0x30, 0x00];
        let wrap = |tag: u8, body: &[u8]| {
            let mut v = vec![tag, body.len() as u8];
            v.extend_from_slice(body);
            v
        };
        let encap = wrap(0x30, &oid_data);
        let sd = wrap(
            0x30,
            &[&version[..], &algs, &encap, &certs, &signers].concat(),
        );
        let der = wrap(0x30, &[&oid_signed[..], &wrap(0xa0, &sd)].concat());

        let expected = [
            &[0x30, 0x80][..],
            &oid_signed,
            &[0xa0, 0x80, 0x30, 0x80],
            &version,
            &algs,
            &[0x30, 0x80],
            &oid_data,
            &[0, 0],
            &certs,
            &signers,
            &[0, 0, 0, 0, 0, 0],
        ]
        .concat();
        assert_eq!(apple_cms_encoding(&der).unwrap(), expected);
        assert!(apple_cms_encoding(&[0x04, 0x01, 0x00]).is_none());
        assert!(apple_cms_encoding(&[]).is_none());
    }
}
