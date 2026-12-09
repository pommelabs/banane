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
use std::path::Path;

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
