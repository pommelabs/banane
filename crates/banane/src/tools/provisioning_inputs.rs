//! `banane-provisioning-inputs`: answers Swift Build's request for a
//! target's provisioning inputs, the part of signing Xcode's IDE decides:
//! which identity signs it, which profile is embedded, and the entitlements
//! the signature (or, in the Simulator, the executable) carries.
//!
//! banane's patched `swbuild` (patches/swift-build/0003) runs this with the
//! path of an XML plist holding the target's provisioning source data and
//! reads the inputs back as an XML plist on stdout. Swift Build then plans
//! Xcode's own steps from them: ProcessProductEntitlements, the profile copy
//! to `embedded.mobileprovision`, and a CodeSign per product, inside-out,
//! which runs banane's `codesign`.

use crate::provisioning::{self, Identity};
use anyhow::{Context, Result};
use plist::{Dictionary, Value};

pub fn main(args: Vec<String>) -> Result<u8> {
    let path = args
        .get(1)
        .context("usage: banane-provisioning-inputs REQUEST.plist")?;
    let req = Value::from_file(path)
        .with_context(|| format!("reading {path}"))?
        .into_dictionary()
        .context("the request is not a dictionary")?;
    let reply = answer(&req, &provisioning::identities(), &provisioning::profiles());
    Value::Dictionary(reply).to_writer_xml(std::io::stdout())?;
    Ok(0)
}

fn string(d: &Dictionary, k: &str) -> String {
    d.get(k)
        .and_then(Value::as_string)
        .unwrap_or("")
        .to_string()
}

fn dict(d: &Dictionary, k: &str) -> Dictionary {
    d.get(k)
        .and_then(Value::as_dictionary)
        .cloned()
        .unwrap_or_default()
}

/// Expands the settings Xcode resolves in entitlements from the profile:
/// `$(AppIdentifierPrefix)`, `$(TeamIdentifierPrefix)` and the bundle
/// identifier.
fn expand(v: &mut Value, vars: &[(&str, &str)]) {
    match v {
        Value::String(s) => {
            for (k, val) in vars {
                for form in [format!("$({k})"), format!("${{{k}}}")] {
                    if s.contains(&form) {
                        *s = s.replace(&form, val);
                    }
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| expand(x, vars)),
        Value::Dictionary(d) => d.iter_mut().for_each(|(_, x)| expand(x, vars)),
        _ => {}
    }
}

/// The inputs for one target. Never fails: problems go in `errors`, which
/// Swift Build reports as signing errors.
pub fn answer(
    req: &Dictionary,
    ids: &[Identity],
    profiles: &[provisioning::Profile],
) -> Dictionary {
    let mut out = Dictionary::new();
    let bundle_id = string(req, "bundleIdentifier");
    let simulator = string(req, "sdkRoot").contains("simulator");
    let supports = req
        .get("supportsEntitlements")
        .and_then(Value::as_boolean)
        .unwrap_or(false);
    let mut project = dict(req, "projectEntitlements");
    let mut base = dict(req, "productTypeEntitlements");
    let errors = |msg: String| {
        let mut d = Dictionary::new();
        d.insert("identityHash".into(), "-".into());
        d.insert("errors".into(), Value::Array(vec![msg.into()]));
        d
    };
    let ad_hoc = |out: &mut Dictionary, project: Dictionary, base: Dictionary| {
        // As swbuild's own answer for `-`: the App ID is the bundle
        // identifier, and the entitlements go where the platform wants them.
        let mut e = base;
        e.insert("application-identifier".into(), bundle_id.clone().into());
        e.extend(project);
        out.insert("identityHash".into(), "-".into());
        out.insert("identityName".into(), "-".into());
        if string(req, "entitlementsDestination") == "__entitlements" {
            out.insert("simulatedEntitlements".into(), e.into());
            let mut signed = Dictionary::new();
            if simulator {
                signed.insert("get-task-allow".into(), true.into());
            }
            out.insert("signedEntitlements".into(), signed.into());
        } else {
            out.insert("signedEntitlements".into(), e.into());
        }
    };
    let bundle_vars = [
        ("CFBundleIdentifier", bundle_id.as_str()),
        ("PRODUCT_BUNDLE_IDENTIFIER", bundle_id.as_str()),
    ];
    if simulator || ids.is_empty() {
        let team = string(req, "teamID");
        let prefix = if team.is_empty() {
            String::new()
        } else {
            format!("{team}.")
        };
        let vars = [
            ("AppIdentifierPrefix", prefix.as_str()),
            ("TeamIdentifierPrefix", prefix.as_str()),
            bundle_vars[0],
            bundle_vars[1],
        ];
        let mut v = Value::Dictionary(project);
        expand(&mut v, &vars);
        project = v.into_dictionary().unwrap_or_default();
        if !simulator {
            eprintln!(
                "warning: no signing identities are installed (see `banane signing import`); signing {bundle_id} ad hoc"
            );
            out.insert(
                "warnings".into(),
                Value::Array(vec![format!(
                    "No signing identities are installed; {bundle_id} is signed ad hoc (Sign to Run Locally)."
                )
                .into()]),
            );
        }
        ad_hoc(&mut out, project, std::mem::take(&mut base));
        return out;
    }
    let manual = string(req, "provisioningStyle") == "manual";
    let request = provisioning::Request {
        bundle_id: bundle_id.clone(),
        identity: string(req, "signingCertificateIdentifier"),
        team: string(req, "teamID"),
        profile_specifier: if manual {
            string(req, "provisioningProfileSpecifier")
        } else {
            String::new()
        },
        profile_uuid: if manual {
            string(req, "provisioningProfileUUID")
        } else {
            String::new()
        },
        kind: None,
        no_profile: string(req, "provisioningProfileSupport") == "unsupported",
    };
    let choice = match provisioning::choose(&request, ids, profiles) {
        Ok(c) => c,
        Err(e) => return errors(format!("{e:#}")),
    };
    let id = choice.identity;
    out.insert("identityHash".into(), id.sha1.clone().into());
    out.insert("identityName".into(), id.name.clone().into());
    let team = id.team.clone().unwrap_or_default();
    if let Some(p) = &choice.profile {
        let prefix = format!("{}.", p.app_id_prefix());
        let team_prefix = format!("{}.", p.team());
        let vars = [
            ("AppIdentifierPrefix", prefix.as_str()),
            ("TeamIdentifierPrefix", team_prefix.as_str()),
            bundle_vars[0],
            bundle_vars[1],
        ];
        let mut v = Value::Dictionary(project);
        expand(&mut v, &vars);
        let project = v.into_dictionary().unwrap_or_default();
        let ents = if supports {
            match provisioning::signed_entitlements(Some(&project), p, &bundle_id) {
                Ok(e) => e,
                Err(e) => return errors(format!("{e:#}")),
            }
        } else {
            Dictionary::new()
        };
        out.insert("signedEntitlements".into(), ents.into());
        out.insert("simulatedEntitlements".into(), Dictionary::new().into());
        out.insert("profileName".into(), p.name.clone().into());
        out.insert("profileUUID".into(), p.uuid.clone().into());
        out.insert("profilePath".into(), p.path.display().to_string().into());
        out.insert("appIdentifierPrefix".into(), prefix.into());
        out.insert("teamIdentifierPrefix".into(), team_prefix.into());
        out.insert(
            "isEnterpriseTeam".into(),
            (p.kind() == provisioning::ProfileKind::Enterprise).into(),
        );
    } else {
        // A framework or other product without a profile: signed with the
        // identity, entitlements as the project gives them.
        out.insert(
            "signedEntitlements".into(),
            if supports { project } else { Dictionary::new() }.into(),
        );
        if !team.is_empty() {
            out.insert("teamIdentifierPrefix".into(), format!("{team}.").into());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provisioning::tests::{identity, profile};

    fn request(bundle: &str) -> Dictionary {
        let mut r = Dictionary::new();
        r.insert("bundleIdentifier".into(), bundle.into());
        r.insert(
            "signingCertificateIdentifier".into(),
            "Apple Development".into(),
        );
        r.insert("teamID".into(), "AB12CD34EF".into());
        r.insert("provisioningStyle".into(), "automatic".into());
        r.insert("provisioningProfileSupport".into(), "required".into());
        r.insert("sdkRoot".into(), "iphoneos27.2".into());
        r.insert("supportsEntitlements".into(), true.into());
        r.insert("entitlementsDestination".into(), "Signature".into());
        let mut e = Dictionary::new();
        e.insert(
            "keychain-access-groups".into(),
            Value::Array(vec!["$(AppIdentifierPrefix)dev.banane.shared".into()]),
        );
        r.insert("projectEntitlements".into(), e.into());
        r
    }

    #[test]
    fn answers_like_xcode() {
        let ids = vec![identity()];
        let profiles = vec![profile("dev"), profile("wildcard")];
        let a = answer(&request("dev.banane.hello"), &ids, &profiles);
        assert_eq!(string(&a, "identityHash"), ids[0].sha1);
        assert_eq!(string(&a, "profileName"), "Banane Test Development");
        assert!(string(&a, "profilePath").ends_with("dev.mobileprovision"));
        assert_eq!(string(&a, "appIdentifierPrefix"), "AB12CD34EF.");
        let e = dict(&a, "signedEntitlements");
        assert_eq!(
            e.get("keychain-access-groups"),
            Some(&Value::Array(vec!["AB12CD34EF.dev.banane.shared".into()]))
        );
        assert_eq!(
            e.get("get-task-allow").and_then(Value::as_boolean),
            Some(true)
        );
        assert!(a.get("errors").is_none());

        // A framework: the identity, no profile.
        let mut fw = request("dev.banane.Kit");
        fw.insert("provisioningProfileSupport".into(), "unsupported".into());
        fw.insert("supportsEntitlements".into(), false.into());
        let a = answer(&fw, &ids, &profiles);
        assert_eq!(string(&a, "identityHash"), ids[0].sha1);
        assert!(a.get("profilePath").is_none());

        // No matching profile: an error Swift Build reports.
        let a = answer(&request("dev.banane.hello"), &ids, &[]);
        assert!(a.get("errors").is_some());

        // No identities: ad hoc, with a warning.
        let a = answer(&request("dev.banane.hello"), &[], &profiles);
        assert_eq!(string(&a, "identityHash"), "-");
        assert!(a.get("warnings").is_some());
    }
}
