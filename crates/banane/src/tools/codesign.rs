//! `codesign`: sign bundles and binaries, and show or check signatures.
//!
//! `--sign` takes what Xcode and scripts pass: `-` for ad hoc, a
//! certificate's SHA-1 (as Swift Build and `EXPANDED_CODE_SIGN_IDENTITY`
//! give it), its full name, or a generic name such as "Apple Development",
//! looked up in banane's keychain (see `provisioning`).

use crate::provisioning;
use crate::sign::{read_signature, sign, SignRequest};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut identity: Option<String> = None;
    let mut entitlements: Option<String> = None;
    let mut identifier: Option<String> = None;
    // `--entitlements` with `-d` names where to print them (`-`, `:-`).
    let mut display = false;
    let mut verify = false;
    let mut verbose = 0;
    let mut xml = false;
    let mut paths = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-s" | "--sign" => {
                i += 1;
                identity = args.get(i).cloned();
            }
            "--entitlements" => {
                i += 1;
                entitlements = args.get(i).cloned();
            }
            "-i" | "--identifier" => {
                i += 1;
                identifier = args.get(i).cloned();
            }
            "--xml" => xml = true,
            "-f"
            | "--force"
            | "--deep"
            | "--generate-entitlement-der"
            | "--preserve-metadata"
            | "--strict"
            | "--all-architectures"
            | "--no-strict"
            // Removing Finder and resource fork xattrs, which banane's
            // builds don't make; Xcode passes it on every CodeSign step.
            | "--strip-disallowed-xattrs" => {}
            "-d" | "--display" => display = true,
            "--verify" => verify = true,
            "--verbose" => verbose += 1,
            "--keychain" | "--options" | "-o" | "--prefix" | "--requirements" | "-r"
            | "--file-list" | "--digest-algorithm" => i += 1,
            _ if a.starts_with("--timestamp")
                || a.starts_with("--preserve-metadata=")
                || a.starts_with("--options=")
                || a.starts_with("--verbose=")
                || a.starts_with("--digest-algorithm=") => {}
            // Clustered short options: -dvvv, -vvvv, -fs (with the identity next).
            _ if a.starts_with('-') && !a.starts_with("--") && a.len() > 1 => {
                for c in a[1..].chars() {
                    match c {
                        'd' => display = true,
                        'v' => verbose += 1,
                        'f' => {}
                        's' => {
                            i += 1;
                            identity = args.get(i).cloned();
                        }
                        _ => bail!("unrecognized option: {a}"),
                    }
                }
            }
            _ if a.starts_with('-') => bail!("unrecognized option: {a}"),
            _ => paths.push(a.to_string()),
        }
        i += 1;
    }
    // `-v` alone verifies; with -s or -d it only adds detail.
    if identity.is_none() && !display && verbose > 0 {
        verify = true;
    }
    if paths.is_empty() {
        eprintln!("Usage: codesign -s identity [-fv*] [-o flags] [-r reqs] [-i ident] path ...\n       codesign -d [options] path ...\n       codesign -v [options] path ...");
        return Ok(1);
    }
    let ids = if identity.as_deref().is_some_and(|s| s != "-") {
        provisioning::identities()
    } else {
        Vec::new()
    };
    for p in &paths {
        let path = Path::new(p);
        if let Some(spec) = &identity {
            let chosen = if spec == "-" {
                None
            } else {
                match ids.iter().find(|i| i.matches(spec)) {
                    Some(i) => Some(i),
                    // As Apple's codesign: an identity that isn't installed
                    // (or whose .p12 can't be read; the warning says why)
                    // is an error, never a silent ad hoc signature.
                    None => {
                        eprintln!("{spec}: no identity found");
                        if ids.is_empty() {
                            eprintln!(
                                "note: no signing identities are installed (see `banane signing import`); sign with `-s -` for ad hoc"
                            );
                        }
                        return Ok(1);
                    }
                }
            };
            let ent = match &entitlements {
                Some(e) => Some(
                    std::fs::read_to_string(e)
                        .with_context(|| format!("reading entitlements {e}"))?,
                ),
                None => None,
            };
            sign(&SignRequest {
                path,
                identity: chosen,
                entitlements_xml: ent,
                identifier: identifier.clone(),
                nested: Vec::new(),
            })?;
            if verbose > 0 {
                eprintln!("{p}: signed {}", kind_of(path));
            }
        } else if display || verify {
            let exe = executable_of(path)?;
            let Some(sig) = read_signature(&exe).ok().flatten() else {
                eprintln!("{p}: code object is not signed at all");
                return Ok(1);
            };
            if display {
                if verbose > 0 || entitlements.is_none() {
                    eprintln!("Executable={}", abs(&exe).display());
                    eprintln!("Identifier={}", sig.identifier);
                    eprintln!("Format={}", kind_of(path));
                    if verbose > 0 {
                        eprintln!("CDHash={}", sig.cdhash);
                        if sig.authorities.is_empty() {
                            eprintln!("Signature=adhoc");
                        }
                        for a in &sig.authorities {
                            eprintln!("Authority={a}");
                        }
                        eprintln!(
                            "TeamIdentifier={}",
                            sig.team.as_deref().unwrap_or("not set")
                        );
                    }
                }
                if let Some(dest) = &entitlements {
                    print_entitlements(&exe, sig.entitlements_xml.as_deref(), dest, xml)?;
                }
            } else {
                if verbose > 0 {
                    eprintln!("{p}: valid on disk");
                    eprintln!("{p}: satisfies its Designated Requirement");
                }
            }
        }
    }
    Ok(0)
}

fn print_entitlements(exe: &Path, xml: Option<&str>, dest: &str, as_xml: bool) -> Result<()> {
    let Some(xml) = xml else {
        return Ok(());
    };
    let text = if as_xml || dest.starts_with(':') {
        xml.to_string()
    } else {
        // codesign's default (since macOS 12) is a readable dump; the XML
        // plist carries the same keys.
        let v = plist::Value::from_reader_xml(xml.as_bytes())?;
        format!("Executable={}\n{}", abs(exe).display(), describe(&v, 0))
    };
    match dest.trim_start_matches(':') {
        "-" => print!("{text}"),
        file => std::fs::write(file, text)?,
    }
    Ok(())
}

fn describe(v: &plist::Value, indent: usize) -> String {
    let pad = "    ".repeat(indent);
    match v {
        plist::Value::Dictionary(d) => d
            .iter()
            .map(|(k, v)| match v {
                plist::Value::Dictionary(_) | plist::Value::Array(_) => {
                    format!("{pad}[Key] {k}\n{pad}[Value]\n{}", describe(v, indent + 1))
                }
                _ => format!("{pad}[Key] {k}\n{pad}[Value]\n{pad}    {}\n", scalar(v)),
            })
            .collect(),
        plist::Value::Array(a) => a.iter().map(|x| format!("{pad}{}\n", scalar(x))).collect(),
        _ => format!("{pad}{}\n", scalar(v)),
    }
}

fn scalar(v: &plist::Value) -> String {
    match v {
        plist::Value::String(s) => format!("[String] {s}"),
        plist::Value::Boolean(b) => format!("[Bool] {b}"),
        plist::Value::Integer(i) => format!("[Integer] {i}"),
        _ => format!("{v:?}"),
    }
}

fn kind_of(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("app") => "app bundle with Mach-O thin (arm64)",
        Some("appex") => "bundle with Mach-O thin (arm64)",
        Some("framework") => "bundle with Mach-O thin (arm64)",
        _ => "Mach-O thin (arm64)",
    }
}

fn abs(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

fn executable_of(path: &Path) -> Result<PathBuf> {
    if path.is_dir() {
        let info = plist::Value::from_file(path.join("Info.plist"))
            .or_else(|_| plist::Value::from_file(path.join("Resources/Info.plist")))
            .with_context(|| format!("{} has no Info.plist", path.display()))?;
        let exe = info
            .as_dictionary()
            .and_then(|d| d.get("CFBundleExecutable"))
            .and_then(|v| v.as_string())
            .unwrap_or("")
            .to_string();
        Ok(path.join(exe))
    } else {
        Ok(path.to_path_buf())
    }
}
