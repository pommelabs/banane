//! `security`: the parts of macOS's keychain tool that build scripts and
//! fastlane run, over banane's file keychain (see `provisioning`).
//!
//! - `find-identity [-v] [-p codesigning]` lists signing identities, as
//!   Flutter, fastlane and CocoaPods scripts read them.
//! - `cms -D -i PROFILE [-o FILE]` prints a provisioning profile's plist.
//! - `import FILE [-P PASSWORD]` adds a `.p12`, a `.cer` with its key, or a
//!   profile.
//! - Keychain housekeeping (`create-keychain`, `unlock-keychain`,
//!   `set-key-partition-list`, `list-keychains`, `default-keychain` and so
//!   on) succeeds without doing anything: banane has one keychain, a folder.

use crate::provisioning;
use anyhow::{bail, Result};
use std::io::Write;
use std::path::Path;

pub fn main(args: Vec<String>) -> Result<u8> {
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    let rest = &args[args.len().min(2)..];
    let value = |flag: &str| {
        rest.iter()
            .position(|a| a == flag)
            .and_then(|i| rest.get(i + 1))
            .cloned()
    };
    match cmd {
        "find-identity" => {
            let valid_only = rest.iter().any(|a| a == "-v");
            let ids = provisioning::identities();
            let policy = value("-p");
            let mut out = String::new();
            if policy.as_deref() == Some("codesigning") {
                out.push_str("\nPolicy: Code Signing\n");
            }
            let list = |out: &mut String, valid: bool| {
                let mut n = 0;
                for i in ids.iter().filter(|i| !valid || i.is_valid()) {
                    n += 1;
                    let note = if i.is_valid() {
                        ""
                    } else {
                        " (CSSMERR_TP_CERT_EXPIRED)"
                    };
                    out.push_str(&format!("  {n}) {} \"{}\"{note}\n", i.sha1, i.name));
                }
                n
            };
            if !valid_only {
                out.push_str("  Matching identities\n");
                let n = list(&mut out, false);
                out.push_str(&format!("     {n} identities found\n\n"));
                out.push_str("  Valid identities only\n");
            }
            let n = list(&mut out, true);
            out.push_str(&format!("     {n} valid identities found\n"));
            print!("{out}");
            Ok(0)
        }
        "cms" => {
            if !rest.iter().any(|a| a == "-D") {
                bail!("security cms: only -D (decode) is supported");
            }
            let Some(input) = value("-i") else {
                bail!("security cms -D: -i FILE is required");
            };
            let data = std::fs::read(&input)?;
            let content = provisioning::profile_plist_bytes(&data)?;
            match value("-o") {
                Some(o) => std::fs::write(o, content)?,
                None => std::io::stdout().write_all(&content)?,
            }
            Ok(0)
        }
        "import" => {
            let Some(file) = rest.first().filter(|f| !f.starts_with('-')) else {
                bail!("usage: security import FILE [-P PASSWORD]");
            };
            let msg = provisioning::import(Path::new(file), value("-P").as_deref())?;
            println!("1 identity imported.");
            eprintln!("banane: {msg}");
            Ok(0)
        }
        "list-keychains" | "default-keychain" | "login-keychain" => {
            if !rest.iter().any(|a| a == "-s" || a == "-d") {
                println!("    \"{}\"", provisioning::keychain_dir().display());
            }
            Ok(0)
        }
        "create-keychain"
        | "delete-keychain"
        | "unlock-keychain"
        | "lock-keychain"
        | "set-keychain-settings"
        | "set-key-partition-list"
        | "show-keychain-info" => Ok(0),
        "" => {
            eprintln!("usage: security COMMAND [ARGS]\n(banane supports find-identity, cms -D, import and keychain housekeeping)");
            Ok(1)
        }
        other => {
            eprintln!("security: {other} is not supported by banane");
            Ok(1)
        }
    }
}
