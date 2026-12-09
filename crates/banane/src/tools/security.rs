//! `security`: the parts of macOS's keychain tool that build scripts and
//! fastlane run, over banane's file keychain (see `provisioning`).
//!
//! - `find-identity [-v] [-p codesigning]` lists signing identities, as
//!   Flutter, fastlane and CocoaPods scripts read them.
//! - `cms -D -i PROFILE [-o FILE]` prints a provisioning profile's plist.
//! - `find-certificate -a -c NAME -Z -p` prints certificates and hashes.
//! - `import FILE [-P PASSWORD]` adds a `.p12`, a `.cer` with its key, or a
//!   profile.
//! - Keychain housekeeping (`create-keychain`, `unlock-keychain`,
//!   `set-key-partition-list`, `list-keychains`, `default-keychain` and so
//!   on) succeeds without doing anything: banane has one keychain, a folder.
//!   `create-keychain` leaves an empty file where the keychain would be,
//!   since fastlane checks for it.
//! - `-i` reads commands from stdin, as fastlane's `security` gem sends
//!   those with passwords.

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
        // `find-certificate [-a] [-c NAME] [-Z] [-p]`: the certificates of
        // banane's identities whose name contains NAME, with their hashes
        // (-Z) and as PEM (-p), as fastlane looks certificates up.
        "find-certificate" => {
            let name = value("-c").unwrap_or_default();
            let all = rest.iter().any(|a| a == "-a");
            let hashes = rest.iter().any(|a| a == "-Z");
            let pem = rest.iter().any(|a| a == "-p");
            let mut found = 0;
            for i in provisioning::identities()
                .iter()
                .filter(|i| i.name.contains(&name))
            {
                if hashes {
                    let sha256 = i
                        .cert
                        .fingerprint(x509_certificate::DigestAlgorithm::Sha256)
                        .map(|d| {
                            d.as_ref()
                                .iter()
                                .map(|b| format!("{b:02X}"))
                                .collect::<String>()
                        })
                        .unwrap_or_default();
                    println!("SHA-256 hash: {sha256}\nSHA-1 hash: {}", i.sha1);
                }
                if pem {
                    print!("{}", i.cert.encode_pem());
                } else if !hashes {
                    println!(
                        "keychain: \"{}\"\n    \"labl\"<blob>=\"{}\"",
                        provisioning::keychain_dir().display(),
                        i.name
                    );
                }
                found += 1;
                if !all {
                    break;
                }
            }
            if found == 0 {
                eprintln!("security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.");
                return Ok(44);
            }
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
        // fastlane checks that a keychain it made exists: leave a file
        // where one would be. Items always go to banane's keychain folder.
        "create-keychain" => {
            if let Some(path) = last_path(rest) {
                if let Some(dir) = Path::new(&path).parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&path, b"")?;
            }
            Ok(0)
        }
        "delete-keychain" => {
            if let Some(path) = last_path(rest) {
                let _ = std::fs::remove_file(path);
            }
            Ok(0)
        }
        "unlock-keychain"
        | "lock-keychain"
        | "set-keychain-settings"
        | "set-key-partition-list"
        | "show-keychain-info" => Ok(0),
        // Commands on stdin, one per line, as macOS's `security -i` reads
        // them (fastlane passes passwords this way).
        "-i" => {
            let mut status = 0;
            for line in std::io::stdin().lines() {
                let words = split_quoted(&line?);
                if words.is_empty() {
                    continue;
                }
                let mut argv = vec![args[0].clone()];
                argv.extend(words);
                let code = main(argv)?;
                if code != 0 {
                    status = code;
                }
            }
            Ok(status)
        }
        "-h" | "help" => {
            println!("security commands (banane): find-identity, cms, import, create-keychain, delete-keychain, unlock-keychain, lock-keychain, set-keychain-settings, set-key-partition-list, list-keychains, default-keychain, login-keychain, show-keychain-info");
            Ok(0)
        }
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

/// The last argument that isn't an option or an option's value (`-p PW`).
fn last_path(args: &[String]) -> Option<String> {
    let mut path = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if ["-p", "-k", "-t", "-S", "-s"].contains(&a.as_str()) {
            i += 2;
            continue;
        }
        if !a.starts_with('-') {
            path = Some(a.clone());
        }
        i += 1;
    }
    path
}

/// Splits a `security -i` line into words: double quotes group, a
/// backslash escapes the next character.
fn split_quoted(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quoted = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
                in_word = true;
            }
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            c if c.is_whitespace() && !quoted => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

#[cfg(test)]
mod tests {
    #[test]
    fn interactive_words() {
        assert_eq!(
            super::split_quoted(r#""import" "/tmp/a b.p12" "-P" "pa\"ss""#),
            vec!["import", "/tmp/a b.p12", "-P", "pa\"ss"]
        );
    }
}
