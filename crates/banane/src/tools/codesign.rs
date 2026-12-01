//! `codesign`: sign bundles and binaries.

use crate::sign::{sign, SignRequest};
use anyhow::{bail, Context, Result};
use std::path::Path;

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut identity: Option<String> = None;
    let mut entitlements: Option<String> = None;
    let mut identifier: Option<String> = None;
    let mut display = false;
    let mut verify = false;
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
            "-f"
            | "--force"
            | "--deep"
            | "--generate-entitlement-der"
            | "--preserve-metadata"
            | "-v"
            | "--verbose"
            | "-vv"
            | "-vvv"
            | "-vvvv" => {
                if a.starts_with("-v") || a == "--verbose" {
                    verify = identity.is_none() && !display;
                }
            }
            "-d" | "--display" | "-dv" | "-dvv" | "-dvvv" => display = true,
            "--verify" => verify = true,
            "--keychain" | "--options" | "-o" | "--prefix" | "--requirements" | "-r" => i += 1,
            _ if a.starts_with("--timestamp")
                || a.starts_with("--preserve-metadata=")
                || a.starts_with("--options=") => {}
            _ if a.starts_with('-') => bail!("unrecognized option: {a}"),
            _ => paths.push(a.to_string()),
        }
        i += 1;
    }
    if paths.is_empty() {
        eprintln!("Usage: codesign -s identity [-fv*] [-o flags] [-r reqs] [-i ident] path ...\n       codesign -d [options] path ...\n       codesign -v [options] path ...");
        return Ok(1);
    }
    for p in &paths {
        let path = Path::new(p);
        if let Some(id) = &identity {
            let ent = match &entitlements {
                Some(e) => Some(
                    std::fs::read_to_string(e)
                        .with_context(|| format!("reading entitlements {e}"))?,
                ),
                None => None,
            };
            sign(&SignRequest {
                path,
                identity: id,
                entitlements_xml: ent,
                identifier: identifier.clone(),
            })?;
        } else if display || verify {
            let exe = executable_of(path)?;
            let data = std::fs::read(&exe).with_context(|| format!("reading {}", exe.display()))?;
            let signed = has_code_signature(&data);
            if !signed {
                eprintln!("{p}: code object is not signed at all");
                return Ok(1);
            }
            if display {
                eprintln!("Executable={}", exe.display());
            } else {
                eprintln!("{p}: valid on disk");
            }
        }
    }
    Ok(0)
}

fn executable_of(path: &Path) -> Result<std::path::PathBuf> {
    if path.is_dir() {
        let info = plist::Value::from_file(path.join("Info.plist"))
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

/// Whether a 64-bit little-endian Mach-O has an LC_CODE_SIGNATURE load command.
fn has_code_signature(data: &[u8]) -> bool {
    let u32_at = |o: usize| {
        data.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    if u32_at(0) != Some(0xfeedfacf) {
        return false;
    }
    let ncmds = u32_at(16).unwrap_or(0);
    let mut off = 32;
    for _ in 0..ncmds {
        let (Some(cmd), Some(size)) = (u32_at(off), u32_at(off + 4)) else {
            return false;
        };
        if cmd == 0x1d {
            return true;
        }
        off += size as usize;
    }
    false
}
