//! What Xcode decides before it signs: which certificate a
//! `CODE_SIGN_IDENTITY` names, which provisioning profile goes with the
//! product, and the entitlements the signature carries.
//!
//! On a Mac this is Xcode's own (closed) code; Swift Build asks its client
//! for it ("provisioning inputs") and then plans the signing steps itself.
//! banane answers the same questions from files, since Linux and Windows
//! have no keychain:
//!
//! - **Identities** (certificate and private key) come from banane's
//!   keychain folder, `BANANE_HOME/keychain` (`banane signing import`, or
//!   `security import`), and from `BANANE_SIGNING_P12`
//!   (with `BANANE_SIGNING_P12_PASSWORD`). The folder holds PKCS#12 files
//!   (`NAME.p12`, password in `NAME.p12.password` when it has one) and
//!   certificate and key pairs as fastlane match stores them (`ID.cer`, DER
//!   or PEM, beside `ID.p12` or `ID.key`, a PEM private key).
//! - **Profiles** come from Xcode's folders,
//!   `~/Library/Developer/Xcode/UserData/Provisioning Profiles` (Xcode 16
//!   and later, and fastlane) and `~/Library/MobileDevice/Provisioning
//!   Profiles` (earlier Xcodes), and from `BANANE_PROVISIONING_PROFILE`, a
//!   path, which wins over the rest.
//!
//! The matching follows Xcode's rules: `PROVISIONING_PROFILE_SPECIFIER`
//! (a name or UUID, optionally `TEAMID/name`) or `PROVISIONING_PROFILE` (a
//! UUID) pick a profile; otherwise the newest profile whose App ID matches
//! the bundle identifier, for `DEVELOPMENT_TEAM`, holding one of the
//! installed certificates that `CODE_SIGN_IDENTITY` names. "Apple
//! Development" and "iPhone Developer" name the same certificates, as do
//! "Apple Distribution" and "iPhone Distribution", as in Xcode 11 and later.

use anyhow::{anyhow, bail, Context, Result};
use apple_codesign::cryptography::{parse_pfx_data, InMemoryPrivateKey};
use apple_codesign::AppleCertificate;
use plist::{Dictionary, Value};
use std::path::{Path, PathBuf};
use x509_certificate::CapturedX509Certificate;

/// A signing certificate with its private key.
pub struct Identity {
    /// The certificate's common name, as `security find-identity` shows it
    /// ("Apple Development: Jane Doe (AB12CD34EF)").
    pub name: String,
    /// SHA-1 of the certificate, upper-case hex: what Xcode passes to
    /// `codesign --sign`.
    pub sha1: String,
    /// The team (the certificate's organizational unit).
    pub team: Option<String>,
    pub cert: CapturedX509Certificate,
    pub key: InMemoryPrivateKey,
    /// Where it was loaded from.
    pub source: PathBuf,
}

impl Identity {
    fn new(cert: CapturedX509Certificate, key: InMemoryPrivateKey, source: PathBuf) -> Self {
        Self {
            name: cert
                .subject_common_name()
                .unwrap_or_else(|| "certificate".into()),
            sha1: cert_sha1(&cert),
            team: cert.apple_team_id(),
            cert,
            key,
            source,
        }
    }

    /// Whether the certificate is valid now.
    pub fn is_valid(&self) -> bool {
        self.cert.time_constraints_valid(None)
    }

    /// Whether `CODE_SIGN_IDENTITY` (or `codesign --sign`) names this one:
    /// its SHA-1, its full name, or a prefix of it such as "Apple
    /// Development" (Xcode's generic names), with the old and new names of
    /// each kind treated alike.
    pub fn matches(&self, spec: &str) -> bool {
        let spec = spec.trim();
        if spec.is_empty() || spec == "-" {
            return false;
        }
        if spec.len() == 40 && spec.chars().all(|c| c.is_ascii_hexdigit()) {
            return spec.eq_ignore_ascii_case(&self.sha1);
        }
        let n = canonical_name(&self.name);
        let s = canonical_name(spec);
        n == s || n.starts_with(&format!("{s}:")) || (!s.contains(':') && n.starts_with(&s))
    }

    /// Whether the certificate is for distribution rather than development.
    pub fn is_distribution(&self) -> bool {
        canonical_name(&self.name).starts_with("Apple Distribution")
    }
}

/// Maps the names Xcode treats as one kind of certificate to one name.
fn canonical_name(n: &str) -> String {
    for (old, new) in [
        ("iPhone Developer", "Apple Development"),
        ("iOS Developer", "Apple Development"),
        ("iOS Development", "Apple Development"),
        ("iPhone Distribution", "Apple Distribution"),
        ("iOS Distribution", "Apple Distribution"),
    ] {
        if let Some(rest) = n.strip_prefix(old) {
            return format!("{new}{rest}");
        }
    }
    n.to_string()
}

pub fn cert_sha1(cert: &CapturedX509Certificate) -> String {
    cert.sha1_fingerprint()
        .map(|d| hex_upper(d.as_ref()))
        .unwrap_or_default()
}

fn hex_upper(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// banane's keychain folder.
pub fn keychain_dir() -> PathBuf {
    std::env::var_os("BANANE_KEYCHAIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::env::home().join("keychain"))
}

/// Every identity banane can sign with, `BANANE_SIGNING_P12` first.
/// Files that can't be read are reported on stderr and skipped.
pub fn identities() -> Vec<Identity> {
    let mut v = Vec::new();
    if let Some(p) = std::env::var_os("BANANE_SIGNING_P12").filter(|v| !v.is_empty()) {
        let password = std::env::var("BANANE_SIGNING_P12_PASSWORD").unwrap_or_default();
        match load_p12(Path::new(&p), &password) {
            Ok(i) => v.push(i),
            Err(e) => eprintln!("warning: BANANE_SIGNING_P12: {e:#}"),
        }
    }
    let dir = keychain_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return v;
    };
    let mut files: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    files.sort();
    for f in &files {
        let ext = f.extension().and_then(|e| e.to_str()).unwrap_or("");
        let r = match ext {
            "cer" | "crt" => {
                // A certificate with its key beside it (fastlane match).
                let key = ["p12", "key", "pem"]
                    .iter()
                    .map(|e| f.with_extension(e))
                    .find(|k| k.is_file());
                match key {
                    Some(k) => load_cert_and_key(f, &k),
                    None => continue,
                }
            }
            "p12" | "pfx" => {
                // A match key has its certificate beside it: loaded above.
                if f.with_extension("cer").is_file() || f.with_extension("crt").is_file() {
                    continue;
                }
                let password = std::fs::read_to_string(password_file(f))
                    .map(|s| s.trim_end_matches(['\r', '\n']).to_string())
                    .unwrap_or_default();
                load_p12(f, &password)
            }
            _ => continue,
        };
        match r {
            Ok(i) if !v.iter().any(|o: &Identity| o.sha1 == i.sha1) => v.push(i),
            Ok(_) => {}
            Err(e) => eprintln!("warning: {}: {e:#}", f.display()),
        }
    }
    v
}

/// Whether no identity is installed at all: no `BANANE_SIGNING_P12` and no
/// certificate or PKCS#12 file in the keychain folder. When
/// [identities] is empty but this is false, an identity is installed but
/// couldn't be read (a wrong password, an unsupported encryption), and
/// signing with it must fail as Apple's tools fail for a missing identity,
/// not fall back to ad hoc.
pub fn keychain_is_empty() -> bool {
    if std::env::var_os("BANANE_SIGNING_P12").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    let Ok(rd) = std::fs::read_dir(keychain_dir()) else {
        return true;
    };
    !rd.filter_map(|e| e.ok()).any(|e| {
        matches!(
            e.path().extension().and_then(|x| x.to_str()),
            Some("p12" | "pfx" | "cer" | "crt")
        )
    })
}

fn password_file(p12: &Path) -> PathBuf {
    let mut s = p12.as_os_str().to_owned();
    s.push(".password");
    PathBuf::from(s)
}

pub fn load_p12(path: &Path, password: &str) -> Result<Identity> {
    let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let (cert, key) = parse_pfx_data(&data, password).map_err(|e| anyhow!("{e}"))?;
    Ok(Identity::new(cert, key, path.to_path_buf()))
}

pub fn parse_cert(data: &[u8]) -> Result<CapturedX509Certificate> {
    if data.starts_with(b"-----") {
        CapturedX509Certificate::from_pem(data).map_err(|e| anyhow!("{e}"))
    } else {
        CapturedX509Certificate::from_der(data.to_vec()).map_err(|e| anyhow!("{e}"))
    }
}

pub fn parse_key(data: &[u8]) -> Result<InMemoryPrivateKey> {
    let (tag, der) = if data.starts_with(b"-----") {
        let p = pem::parse(data).map_err(|e| anyhow!("{e}"))?;
        (p.tag().to_string(), p.contents().to_vec())
    } else {
        ("PRIVATE KEY".to_string(), data.to_vec())
    };
    match tag.as_str() {
        "RSA PRIVATE KEY" => InMemoryPrivateKey::from_pkcs1_der(&der),
        _ => InMemoryPrivateKey::from_pkcs8_der(&der),
    }
    .map_err(|e| anyhow!("{e}"))
}

fn load_cert_and_key(cert: &Path, key: &Path) -> Result<Identity> {
    let c = parse_cert(&std::fs::read(cert)?)?;
    let k = parse_key(&std::fs::read(key).with_context(|| format!("reading {}", key.display()))?)
        .with_context(|| format!("reading the private key {}", key.display()))?;
    Ok(Identity::new(c, k, cert.to_path_buf()))
}

/// A provisioning profile, decoded.
#[derive(Clone, Debug)]
pub struct Profile {
    pub path: PathBuf,
    pub name: String,
    pub uuid: String,
    pub team_ids: Vec<String>,
    pub team_name: String,
    pub app_id_prefixes: Vec<String>,
    pub entitlements: Dictionary,
    /// SHA-1s of `DeveloperCertificates`, upper-case hex.
    pub certificates: Vec<String>,
    pub has_devices: bool,
    pub all_devices: bool,
    pub expiration: Option<std::time::SystemTime>,
    pub creation: Option<std::time::SystemTime>,
    pub platforms: Vec<String>,
    #[allow(dead_code)]
    pub plist: Dictionary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileKind {
    Development,
    AdHoc,
    AppStore,
    Enterprise,
}

impl ProfileKind {
    /// From an export options `method`, old or new name.
    pub fn from_method(m: &str) -> Option<Self> {
        Some(match m {
            "development" | "debugging" => Self::Development,
            "ad-hoc" | "release-testing" => Self::AdHoc,
            "app-store" | "app-store-connect" | "validation" => Self::AppStore,
            "enterprise" => Self::Enterprise,
            _ => return None,
        })
    }
}

impl Profile {
    pub fn parse(path: &Path) -> Result<Self> {
        let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse_data(&data, path)
    }

    /// Decodes a profile: a CMS message wrapping an XML plist. Like
    /// `security cms -D` (and fastlane), this reads the content without
    /// checking the certificate chain.
    pub fn parse_data(data: &[u8], path: &Path) -> Result<Self> {
        let content = profile_plist_bytes(data)
            .with_context(|| format!("{} is not a provisioning profile", path.display()))?;
        let v = Value::from_reader(std::io::Cursor::new(content))
            .with_context(|| format!("reading the plist in {}", path.display()))?;
        let d = v
            .into_dictionary()
            .ok_or_else(|| anyhow!("{} has no dictionary", path.display()))?;
        let strings = |k: &str| -> Vec<String> {
            d.get(k)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_string().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let string = |k: &str| {
            d.get(k)
                .and_then(Value::as_string)
                .unwrap_or("")
                .to_string()
        };
        let date = |k: &str| d.get(k).and_then(Value::as_date).map(Into::into);
        let certificates = d
            .get("DeveloperCertificates")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_data())
                    .filter_map(|der| CapturedX509Certificate::from_der(der.to_vec()).ok())
                    .map(|c| cert_sha1(&c))
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            path: path.to_path_buf(),
            name: string("Name"),
            uuid: string("UUID"),
            team_ids: strings("TeamIdentifier"),
            team_name: string("TeamName"),
            app_id_prefixes: strings("ApplicationIdentifierPrefix"),
            entitlements: d
                .get("Entitlements")
                .and_then(Value::as_dictionary)
                .cloned()
                .unwrap_or_default(),
            certificates,
            has_devices: d.get("ProvisionedDevices").is_some(),
            all_devices: d
                .get("ProvisionsAllDevices")
                .and_then(Value::as_boolean)
                .unwrap_or(false),
            expiration: date("ExpirationDate"),
            creation: date("CreationDate"),
            platforms: strings("Platform"),
            plist: d,
        })
    }

    pub fn team(&self) -> &str {
        self.team_ids.first().map(String::as_str).unwrap_or("")
    }

    /// The App ID prefix ("AB12CD34EF"), from the profile's
    /// `application-identifier`, else its first prefix.
    pub fn app_id_prefix(&self) -> String {
        if let Some((p, _)) = self.app_id().split_once('.') {
            return p.to_string();
        }
        self.app_id_prefixes.first().cloned().unwrap_or_default()
    }

    /// The App ID, `PREFIX.bundle.id` or `PREFIX.*`.
    pub fn app_id(&self) -> String {
        self.entitlements
            .get("application-identifier")
            .or_else(|| self.entitlements.get("com.apple.application-identifier"))
            .and_then(Value::as_string)
            .unwrap_or("")
            .to_string()
    }

    /// Whether the App ID covers `bundle_id` (exactly, or by a wildcard).
    pub fn matches_bundle(&self, bundle_id: &str) -> bool {
        let app_id = self.app_id();
        let Some((_, pattern)) = app_id.split_once('.') else {
            return false;
        };
        wildcard_match(pattern, bundle_id)
    }

    pub fn is_wildcard(&self) -> bool {
        self.app_id().ends_with('*')
    }

    pub fn get_task_allow(&self) -> bool {
        self.entitlements
            .get("get-task-allow")
            .and_then(Value::as_boolean)
            .unwrap_or(false)
    }

    pub fn kind(&self) -> ProfileKind {
        if self.get_task_allow() {
            ProfileKind::Development
        } else if self.all_devices {
            ProfileKind::Enterprise
        } else if self.has_devices {
            ProfileKind::AdHoc
        } else {
            ProfileKind::AppStore
        }
    }

    pub fn is_expired(&self) -> bool {
        self.expiration
            .is_some_and(|e| e < std::time::SystemTime::now())
    }

    pub fn is_for_ios(&self) -> bool {
        self.platforms.is_empty()
            || self
                .platforms
                .iter()
                .any(|p| p == "iOS" || p == "xrOS" || p == "visionOS")
    }
}

/// The plist inside a profile's CMS envelope. An XML plist given as is
/// (a test profile, or one already decoded) is returned unchanged.
pub fn profile_plist_bytes(data: &[u8]) -> Result<Vec<u8>> {
    let trimmed = data.trim_ascii_start();
    if trimmed.starts_with(b"<?xml") || trimmed.starts_with(b"bplist") {
        return Ok(data.to_vec());
    }
    let sd =
        cryptographic_message_syntax::SignedData::parse_ber(data).map_err(|e| anyhow!("{e}"))?;
    sd.signed_content()
        .map(<[u8]>::to_vec)
        .ok_or_else(|| anyhow!("the CMS message has no content"))
}

/// `*` matches any run of characters, as in App IDs and entitlement values.
pub fn wildcard_match(pattern: &str, s: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == s,
        Some((head, tail)) => {
            let Some(rest) = s.strip_prefix(head) else {
                return false;
            };
            (0..=rest.len())
                .filter(|&i| rest.is_char_boundary(i))
                .any(|i| wildcard_match(tail, &rest[i..]))
        }
    }
}

/// Folders profiles are installed in, newest Xcode's first.
pub fn profile_dirs() -> Vec<PathBuf> {
    let home = PathBuf::from(
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .unwrap_or_default(),
    );
    vec![
        home.join("Library/Developer/Xcode/UserData/Provisioning Profiles"),
        home.join("Library/MobileDevice/Provisioning Profiles"),
    ]
}

/// Every installed profile, `BANANE_PROVISIONING_PROFILE` first.
pub fn profiles() -> Vec<Profile> {
    let mut v: Vec<Profile> = Vec::new();
    if let Some(p) = std::env::var_os("BANANE_PROVISIONING_PROFILE").filter(|v| !v.is_empty()) {
        match Profile::parse(Path::new(&p)) {
            Ok(p) => v.push(p),
            Err(e) => eprintln!("warning: BANANE_PROVISIONING_PROFILE: {e:#}"),
        }
    }
    for dir in profile_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        files.sort();
        for f in files {
            if f.extension().and_then(|e| e.to_str()) != Some("mobileprovision") {
                continue;
            }
            match Profile::parse(&f) {
                Ok(p) if !v.iter().any(|o| o.uuid == p.uuid) => v.push(p),
                Ok(_) => {}
                Err(e) => eprintln!("warning: {e:#}"),
            }
        }
    }
    v
}

/// What a target asks for, from its build settings.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub bundle_id: String,
    /// `CODE_SIGN_IDENTITY`; empty or `-` signs ad hoc.
    pub identity: String,
    pub team: String,
    /// `PROVISIONING_PROFILE_SPECIFIER`.
    pub profile_specifier: String,
    /// `PROVISIONING_PROFILE` (a UUID).
    pub profile_uuid: String,
    /// The kind of profile wanted, when exporting.
    pub kind: Option<ProfileKind>,
    /// The product takes no profile (a framework): only the identity.
    pub no_profile: bool,
}

/// What to sign with.
pub struct Choice<'a> {
    pub identity: &'a Identity,
    pub profile: Option<Profile>,
}

/// Picks the identity and profile for a request, as Xcode does, or says
/// why none fits in Xcode's words.
pub fn choose<'a>(req: &Request, ids: &'a [Identity], profiles: &[Profile]) -> Result<Choice<'a>> {
    let want: Vec<&Identity> = ids
        .iter()
        .filter(|i| i.is_valid() && (req.identity.is_empty() || i.matches(&req.identity)))
        .filter(|i| req.team.is_empty() || i.team.as_deref() == Some(req.team.as_str()))
        .collect();
    // BANANE_SIGNING_P12 is the identity to use whatever the project names.
    let forced = std::env::var_os("BANANE_SIGNING_P12")
        .filter(|v| !v.is_empty())
        .and_then(|p| ids.iter().find(|i| i.source == Path::new(&p)));
    let want: Vec<&Identity> = if want.is_empty() {
        forced.into_iter().collect()
    } else {
        want
    };
    if want.is_empty() {
        let team = if req.team.is_empty() {
            String::new()
        } else {
            format!(" with a private key was found for team \"{}\"", req.team)
        };
        bail!(
            "No signing certificate \"{}\" found: No \"{}\" signing certificate matching team ID \"{}\"{team}. \
             Import one with `banane signing import FILE.p12` (see `banane signing list`).",
            req.identity,
            req.identity,
            req.team
        );
    }
    let profile = if req.no_profile {
        None
    } else {
        find_profile(req, &want, profiles)?
    };
    let identity = match &profile {
        Some(p) => *want
            .iter()
            .find(|i| p.certificates.contains(&i.sha1))
            .ok_or_else(|| {
                anyhow!(
                    "Provisioning profile \"{}\" doesn't include signing certificate \"{}\".",
                    p.name,
                    want[0].name
                )
            })?,
        None => want[0],
    };
    Ok(Choice { identity, profile })
}

fn find_profile(
    req: &Request,
    want: &[&Identity],
    profiles: &[Profile],
) -> Result<Option<Profile>> {
    let for_bundle = |p: &&Profile| p.is_for_ios() && p.matches_bundle(&req.bundle_id);
    let spec = req.profile_specifier.trim();
    if !spec.is_empty() || !req.profile_uuid.is_empty() {
        let (team, name) = match spec.split_once('/') {
            Some((t, n)) if !t.contains(' ') => (t, n),
            _ => ("", spec),
        };
        let found = profiles.iter().find(|p| {
            (if spec.is_empty() {
                p.uuid.eq_ignore_ascii_case(&req.profile_uuid)
            } else {
                p.name == name || p.uuid.eq_ignore_ascii_case(name)
            }) && (team.is_empty() || p.team() == team)
        });
        let p = found.ok_or_else(|| {
            anyhow!(
                "No profile for team '{}' matching '{}' found: banane couldn't find any \
                 provisioning profiles matching '{}'. Install the profile (by placing it in \
                 ~/Library/Developer/Xcode/UserData/Provisioning Profiles, or with \
                 `banane signing import`).",
                if team.is_empty() { &req.team } else { team },
                if spec.is_empty() {
                    &req.profile_uuid
                } else {
                    spec
                },
                if spec.is_empty() {
                    &req.profile_uuid
                } else {
                    spec
                }
            )
        })?;
        if !for_bundle(&p) {
            bail!(
                "Provisioning profile \"{}\" has app ID \"{}\", which does not match the bundle ID \"{}\".",
                p.name,
                p.app_id(),
                req.bundle_id
            );
        }
        if p.is_expired() {
            bail!("Provisioning profile \"{}\" has expired.", p.name);
        }
        return Ok(Some(p.clone()));
    }
    let kind = req
        .kind
        .unwrap_or(if want.iter().all(|i| i.is_distribution()) {
            // A distribution identity at build time (manual signing without a
            // named profile): Xcode takes an App Store one first.
            ProfileKind::AppStore
        } else {
            ProfileKind::Development
        });
    let mut c: Vec<&Profile> = profiles
        .iter()
        .filter(for_bundle)
        .filter(|p| !p.is_expired())
        .filter(|p| req.team.is_empty() || p.team() == req.team)
        .filter(|p| want.iter().any(|i| p.certificates.contains(&i.sha1)))
        .filter(|p| {
            p.kind() == kind
                || (req.kind.is_none()
                    && kind == ProfileKind::AppStore
                    && p.kind() != ProfileKind::Development)
        })
        .collect();
    // An explicit App ID before a wildcard one, then the newest.
    c.sort_by(|a, b| {
        a.is_wildcard()
            .cmp(&b.is_wildcard())
            .then(b.creation.cmp(&a.creation))
    });
    match c.first() {
        Some(p) => Ok(Some((*p).clone())),
        None => bail!(
            "No profiles for '{}' were found: banane couldn't find any {} provisioning profiles \
             matching '{}'{}. Install one in ~/Library/Developer/Xcode/UserData/Provisioning \
             Profiles (`banane signing import PROFILE.mobileprovision`); banane can't create \
             profiles (-allowProvisioningUpdates needs Apple's servers).",
            req.bundle_id,
            match kind {
                ProfileKind::Development => "iOS App Development",
                ProfileKind::AdHoc => "iOS Ad Hoc",
                ProfileKind::AppStore => "iOS App Store",
                ProfileKind::Enterprise => "iOS In House",
            },
            req.bundle_id,
            if req.team.is_empty() {
                String::new()
            } else {
                format!(" for team '{}'", req.team)
            }
        ),
    }
}

/// Keys banane sets from the profile, which a project's entitlements file
/// needn't (and the profile always) has.
const PROFILE_KEYS: &[&str] = &[
    "application-identifier",
    "com.apple.developer.team-identifier",
    "get-task-allow",
    "keychain-access-groups",
    "beta-reports-active",
];

/// The entitlements a product is signed with, as Xcode's
/// ProcessProductEntitlements step makes them: the project's (already
/// expanded), checked against the profile, plus the App ID, the team and
/// `get-task-allow` from the profile.
pub fn signed_entitlements(
    project: Option<&Dictionary>,
    profile: &Profile,
    bundle_id: &str,
) -> Result<Dictionary> {
    let prefix = profile.app_id_prefix();
    let mut out = Dictionary::new();
    out.insert(
        "application-identifier".into(),
        format!("{prefix}.{bundle_id}").into(),
    );
    if !profile.team().is_empty() {
        out.insert(
            "com.apple.developer.team-identifier".into(),
            profile.team().into(),
        );
    }
    if let Some(v) = profile.entitlements.get("get-task-allow") {
        out.insert("get-task-allow".into(), v.clone());
    }
    if let Some(project) = project {
        for (k, v) in project {
            if k == "get-task-allow" || k == "application-identifier" {
                continue;
            }
            let Some(allowed) = profile.entitlements.get(k) else {
                if PROFILE_KEYS.contains(&k.as_str()) {
                    out.insert(k.clone(), v.clone());
                    continue;
                }
                bail!(
                    "Provisioning profile \"{}\" doesn't include the {k} entitlement.",
                    profile.name
                );
            };
            // The profile's push environment wins: a distribution profile
            // signs for production whatever the project says.
            if k == "aps-environment" {
                out.insert(k.clone(), allowed.clone());
                continue;
            }
            if !value_allowed(v, allowed) {
                bail!(
                    "Provisioning profile \"{}\" doesn't match the entitlements file's value for the {k} entitlement.",
                    profile.name
                );
            }
            out.insert(k.clone(), v.clone());
        }
    }
    // Xcode adds no keychain group of its own: with no entitlements file,
    // Xcode 27.2 signs with only the App ID, the team and get-task-allow,
    // even when the profile grants keychain-access-groups.
    Ok(out)
}

/// Whether a requested entitlement value is within what the profile grants
/// (`*` in the profile matching any run of characters).
fn value_allowed(v: &Value, allowed: &Value) -> bool {
    let grants = |s: &str| match allowed {
        Value::String(a) => wildcard_match(a, s),
        Value::Array(a) => a
            .iter()
            .any(|x| x.as_string().is_some_and(|a| wildcard_match(a, s))),
        _ => false,
    };
    match v {
        Value::String(s) => grants(s),
        Value::Array(a) => a.iter().all(|x| match x {
            Value::String(s) => grants(s),
            _ => true,
        }),
        Value::Boolean(b) => {
            !*b || allowed.as_boolean() == Some(true) || allowed.as_string().is_some()
        }
        _ => true,
    }
}

/// The entitlements an exported product is re-signed with: those it was
/// built with, moved to the distribution profile's App ID, team and
/// `get-task-allow`, its push environment, and (for the App Store)
/// TestFlight's `beta-reports-active`, as Xcode's export does.
pub fn export_entitlements(
    built: &Dictionary,
    profile: &Profile,
    bundle_id: &str,
) -> Result<Dictionary> {
    let old_prefix = built
        .get("application-identifier")
        .and_then(Value::as_string)
        .and_then(|a| a.split_once('.'))
        .map(|(p, _)| p.to_string());
    let prefix = profile.app_id_prefix();
    let mut project = Dictionary::new();
    for (k, v) in built {
        if [
            "application-identifier",
            "com.apple.developer.team-identifier",
            "get-task-allow",
        ]
        .contains(&k.as_str())
        {
            continue;
        }
        let mut v = v.clone();
        // Keychain groups and the like name the team: move them with it.
        if let Some(old) = &old_prefix {
            if *old != prefix {
                rename_prefix(&mut v, &format!("{old}."), &format!("{prefix}."));
            }
        }
        project.insert(k.clone(), v);
    }
    let mut out = signed_entitlements(Some(&project), profile, bundle_id)?;
    if profile.kind() == ProfileKind::AppStore {
        if let Some(b) = profile.entitlements.get("beta-reports-active") {
            out.insert("beta-reports-active".into(), b.clone());
        }
    }
    Ok(out)
}

fn rename_prefix(v: &mut Value, old: &str, new: &str) {
    match v {
        Value::String(s) => {
            if let Some(rest) = s.strip_prefix(old) {
                *s = format!("{new}{rest}");
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| rename_prefix(x, old, new)),
        _ => {}
    }
}

pub fn to_xml(d: &Dictionary) -> Result<String> {
    let mut buf = Vec::new();
    Value::Dictionary(d.clone()).to_writer_xml(&mut buf)?;
    Ok(String::from_utf8(buf)?)
}

/// Installs a signing file where banane (and Xcode) look for it:
/// a profile into Xcode's profiles folder as `UUID.mobileprovision`, an
/// identity into banane's keychain. Returns a description.
pub fn import(path: &Path, password: Option<&str>) -> Result<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "mobileprovision" | "provisionprofile" => {
            let p = Profile::parse(path)?;
            let dir = &profile_dirs()[0];
            std::fs::create_dir_all(dir)?;
            let dest = dir.join(format!("{}.mobileprovision", p.uuid));
            std::fs::copy(path, &dest)?;
            Ok(format!(
                "profile \"{}\" ({}) -> {}",
                p.name,
                p.uuid,
                dest.display()
            ))
        }
        "p12" | "pfx" => {
            let pw = password.unwrap_or("");
            let id = match load_p12(path, pw) {
                Ok(id) => id,
                // fastlane match's .p12 is a PEM private key: it needs its .cer.
                Err(_) if path.with_extension("cer").is_file() => {
                    return import(&path.with_extension("cer"), password)
                }
                Err(e) => return Err(e),
            };
            let dir = keychain_dir();
            create_private_dir(&dir)?;
            let dest = dir.join(format!("{}.p12", id.sha1));
            std::fs::copy(path, &dest)?;
            if !pw.is_empty() {
                write_private(&password_file(&dest), pw.as_bytes())?;
            }
            Ok(format!(
                "identity \"{}\" ({}) -> {}",
                id.name,
                id.sha1,
                dest.display()
            ))
        }
        "cer" | "crt" => {
            let key = ["p12", "key", "pem"]
                .iter()
                .map(|e| path.with_extension(e))
                .find(|k| k.is_file())
                .ok_or_else(|| {
                    anyhow!(
                        "{} has no private key beside it (.p12, .key or .pem)",
                        path.display()
                    )
                })?;
            let id = load_cert_and_key(path, &key)?;
            let dir = keychain_dir();
            create_private_dir(&dir)?;
            std::fs::copy(path, dir.join(format!("{}.cer", id.sha1)))?;
            write_private(&dir.join(format!("{}.key", id.sha1)), &std::fs::read(&key)?)?;
            Ok(format!(
                "identity \"{}\" ({}) -> {}",
                id.name,
                id.sha1,
                dir.display()
            ))
        }
        _ => bail!(
            "{}: expected a .p12, a .cer with its key, or a .mobileprovision",
            path.display()
        ),
    }
}

fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    std::fs::write(path, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Test fixtures from scripts/make-signing-fixtures.sh: a self-signed
    /// "Apple Development" identity for team AB12CD34EF and profiles for it.
    pub fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/signing")
    }

    pub fn identity() -> Identity {
        load_p12(&fixtures().join("dev.p12"), "banane").unwrap()
    }

    pub fn profile(name: &str) -> Profile {
        Profile::parse(&fixtures().join(format!("{name}.mobileprovision"))).unwrap()
    }

    #[test]
    fn wildcards() {
        assert!(wildcard_match("*", "com.example.app"));
        assert!(wildcard_match("com.example.*", "com.example.app"));
        assert!(!wildcard_match("com.example.*", "com.other.app"));
        assert!(wildcard_match("com.example.app", "com.example.app"));
    }

    #[test]
    fn identity_names() {
        let id = identity();
        assert_eq!(id.team.as_deref(), Some("AB12CD34EF"));
        for spec in [
            "Apple Development",
            "iPhone Developer",
            "iOS Development",
            "Apple Development: Banane Test (AB12CD34EF)",
            "iPhone Developer: Banane Test (AB12CD34EF)",
        ] {
            assert!(id.matches(spec), "{spec}");
        }
        assert!(id.matches(&id.sha1.to_lowercase()));
        for spec in ["Apple Distribution", "iPhone Distribution", "-", ""] {
            assert!(!id.matches(spec), "{spec}");
        }
    }

    #[test]
    fn match_layout() {
        // fastlane match: a DER .cer beside a PEM private key named .p12.
        let m = fixtures().join("match");
        let id = load_cert_and_key(&m.join("DEVCERT1.cer"), &m.join("DEVCERT1.p12")).unwrap();
        assert_eq!(id.sha1, identity().sha1);
    }

    #[test]
    fn profiles_decode() {
        let p = profile("dev");
        assert_eq!(p.name, "Banane Test Development");
        assert_eq!(p.team(), "AB12CD34EF");
        assert_eq!(p.kind(), ProfileKind::Development);
        assert!(p.matches_bundle("dev.banane.hello"));
        assert!(!p.matches_bundle("dev.banane.other"));
        assert!(p.certificates.contains(&identity().sha1));
        assert_eq!(profile("appstore").kind(), ProfileKind::AppStore);
        assert_eq!(profile("adhoc").kind(), ProfileKind::AdHoc);
        assert!(profile("wildcard").is_wildcard());
    }

    #[test]
    fn chooses_like_xcode() {
        let ids = vec![identity()];
        let profiles = vec![profile("wildcard"), profile("dev"), profile("appstore")];
        let req = Request {
            bundle_id: "dev.banane.hello".into(),
            identity: "iPhone Developer".into(),
            team: "AB12CD34EF".into(),
            ..Default::default()
        };
        let c = choose(&req, &ids, &profiles).unwrap();
        // The explicit App ID wins over the wildcard one.
        assert_eq!(c.profile.unwrap().name, "Banane Test Development");
        // Another bundle falls back to the wildcard profile.
        let other = Request {
            bundle_id: "dev.banane.other".into(),
            ..req.clone()
        };
        assert_eq!(
            choose(&other, &ids, &profiles)
                .unwrap()
                .profile
                .unwrap()
                .name,
            "Banane Test Wildcard"
        );
        // A named profile must cover the bundle.
        let named = Request {
            profile_specifier: "Banane Test Development".into(),
            ..other.clone()
        };
        assert!(choose(&named, &ids, &profiles).is_err());
        let wrong_team = Request {
            team: "ZZZZZZZZZZ".into(),
            ..req.clone()
        };
        assert!(choose(&wrong_team, &ids, &profiles).is_err());
    }

    #[test]
    fn entitlements_merge_like_xcode() {
        let p = profile("dev");
        let mut project = Dictionary::new();
        project.insert("aps-environment".into(), "development".into());
        project.insert(
            "com.apple.developer.associated-domains".into(),
            Value::Array(vec!["applinks:example.com".into()]),
        );
        let e = signed_entitlements(Some(&project), &p, "dev.banane.hello").unwrap();
        assert_eq!(
            e.get("application-identifier").and_then(Value::as_string),
            Some("AB12CD34EF.dev.banane.hello")
        );
        assert_eq!(
            e.get("get-task-allow").and_then(Value::as_boolean),
            Some(true)
        );
        assert_eq!(
            e.get("com.apple.developer.team-identifier")
                .and_then(Value::as_string),
            Some("AB12CD34EF")
        );
        // No keychain group unless the project asks for one, as in Xcode.
        assert_eq!(e.get("keychain-access-groups"), None);
        let mut bad = Dictionary::new();
        bad.insert(
            "com.apple.developer.icloud-container-identifiers".into(),
            Value::Array(vec!["iCloud.x".into()]),
        );
        let err = signed_entitlements(Some(&bad), &p, "dev.banane.hello").unwrap_err();
        assert!(err.to_string().contains("doesn't include"), "{err}");

        // Export to the App Store: production push, no debugging, TestFlight.
        let store = profile("appstore");
        let x = export_entitlements(&e, &store, "dev.banane.hello").unwrap();
        assert_eq!(
            x.get("get-task-allow").and_then(Value::as_boolean),
            Some(false)
        );
        assert_eq!(
            x.get("aps-environment").and_then(Value::as_string),
            Some("production")
        );
        assert_eq!(
            x.get("beta-reports-active").and_then(Value::as_boolean),
            Some(true)
        );
    }
}
