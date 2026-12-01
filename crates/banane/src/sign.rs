//! Code signing through the apple-codesign crate.
//!
//! Identity `-` (or no configured certificate) signs ad hoc. A real identity
//! comes from a PKCS#12 file: `BANANE_SIGNING_P12` (path) and
//! `BANANE_SIGNING_P12_PASSWORD`, since Linux and Windows have no keychain
//! that Xcode-style identity names could be looked up in.

use anyhow::{anyhow, Context, Result};
use apple_codesign::{SettingsScope, SigningSettings, UnifiedSigner};
use std::path::Path;

pub struct SignRequest<'a> {
    pub path: &'a Path,
    /// `-` for ad hoc; anything else uses the PKCS#12 identity if configured.
    pub identity: &'a str,
    pub entitlements_xml: Option<String>,
    pub identifier: Option<String>,
}

/// Signs a bundle or binary in place. Returns a description of the identity used.
pub fn sign(req: &SignRequest) -> Result<String> {
    let mut settings = SigningSettings::default();
    if let Some(xml) = &req.entitlements_xml {
        settings
            .set_entitlements_xml(SettingsScope::Main, xml)
            .map_err(|e| anyhow!("{e}"))?;
    }
    if let Some(id) = &req.identifier {
        settings.set_binary_identifier(SettingsScope::Main, id);
    }
    let p12 = std::env::var_os("BANANE_SIGNING_P12").filter(|v| !v.is_empty());
    let described;
    // The key must outlive the settings that borrow it.
    let key_holder;
    match (&p12, req.identity) {
        (Some(path), id) if id != "-" => {
            let data = std::fs::read(path).with_context(|| {
                format!("reading BANANE_SIGNING_P12 {}", Path::new(path).display())
            })?;
            let password = std::env::var("BANANE_SIGNING_P12_PASSWORD").unwrap_or_default();
            let (cert, key) = apple_codesign::cryptography::parse_pfx_data(&data, &password)
                .map_err(|e| anyhow!("{e}"))?;
            described = cert
                .subject_common_name()
                .unwrap_or_else(|| "certificate".into());
            key_holder = key;
            settings.set_signing_key(&key_holder, cert);
            settings.chain_apple_certificates();
            settings.set_team_id_from_signing_certificate();
        }
        _ => described = "-".to_string(),
    }
    UnifiedSigner::new(settings)
        .sign_path_in_place(req.path)
        .map_err(|e| anyhow!("signing {}: {e}", req.path.display()))?;
    Ok(described)
}
