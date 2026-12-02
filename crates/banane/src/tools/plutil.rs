//! `plutil`: check, convert and print property lists.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: plutil <command> <options> <file>...\n\nCommands:\n  -lint                      check the property list files for syntax errors (default)\n  -convert fmt               rewrite files in format fmt: xml1, binary1 or json\n  -p                         print the property list in a human-readable form\n  -extract keypath fmt       print the value at keypath in format fmt (raw, xml1, json)\n  -insert keypath -type v    insert a value (-string, -bool, -integer, -real, -json)\n  -replace keypath -type v   insert or replace a value\n\nOptions:\n  -o path                    write the output to path (with -convert)\n  -s                         silent (with -lint)\n";

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut cmd = "lint".to_string();
    let mut fmt = String::new();
    let mut keypath = String::new();
    let mut out: Option<PathBuf> = None;
    let mut silent = false;
    let mut newval = String::new();
    let mut files = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-lint" => cmd = "lint".into(),
            "-p" => cmd = "print".into(),
            "-convert" => {
                cmd = "convert".into();
                i += 1;
                fmt = args.get(i).cloned().unwrap_or_default();
            }
            "-extract" => {
                cmd = "extract".into();
                keypath = args.get(i + 1).cloned().unwrap_or_default();
                fmt = args.get(i + 2).cloned().unwrap_or_default();
                i += 2;
            }
            "-insert" | "-replace" => {
                cmd = args[i][1..].to_string();
                keypath = args.get(i + 1).cloned().unwrap_or_default();
                fmt = args.get(i + 2).cloned().unwrap_or_default();
                newval = args.get(i + 3).cloned().unwrap_or_default();
                i += 3;
            }
            "-o" => {
                i += 1;
                out = args.get(i).map(PathBuf::from);
            }
            "-s" => silent = true,
            "-r" => {}
            "-help" | "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(0);
            }
            "--" => {
                files.extend(args[i + 1..].iter().cloned());
                break;
            }
            a if a.starts_with('-') && a.len() > 1 => bail!("unrecognized option: {a}"),
            a => files.push(a.to_string()),
        }
        i += 1;
    }
    if files.is_empty() {
        eprint!("{USAGE}");
        return Ok(1);
    }
    let mut status = 0;
    for f in &files {
        let path = Path::new(f);
        let parsed = plist::Value::from_file(path);
        match cmd.as_str() {
            "lint" => match parsed {
                Ok(_) => {
                    if !silent {
                        println!("{f}: OK");
                    }
                }
                Err(e) => {
                    println!("{f}: {e}");
                    status = 1;
                }
            },
            "print" => println!(
                "{}",
                pretty(&parsed.with_context(|| format!("reading {f}"))?, 0)
            ),
            "convert" => {
                let v = parsed.with_context(|| format!("reading {f}"))?;
                let dest = out.clone().unwrap_or_else(|| path.to_path_buf());
                write_format(&v, &fmt, &dest)?;
            }
            "extract" => {
                let v = parsed.with_context(|| format!("reading {f}"))?;
                let Some(found) = extract(&v, &keypath) else {
                    eprintln!("{f}: Could not extract value, error: No value at that key path or invalid key path: {keypath}");
                    return Ok(1);
                };
                match fmt.as_str() {
                    "raw" => println!("{}", raw(found)),
                    "json" => println!("{}", serde_json::to_string(&to_json(found))?),
                    _ => {
                        let mut buf = Vec::new();
                        found.to_writer_xml(&mut buf)?;
                        println!("{}", String::from_utf8_lossy(&buf));
                    }
                }
            }
            "insert" | "replace" => {
                let mut v = parsed.with_context(|| format!("reading {f}"))?;
                let new = match fmt.as_str() {
                    "-string" => plist::Value::String(newval.clone()),
                    "-bool" => plist::Value::Boolean(newval == "YES" || newval == "true"),
                    "-integer" => plist::Value::Integer(newval.parse::<i64>()?.into()),
                    "-real" => plist::Value::Real(newval.parse()?),
                    "-json" => from_json(&serde_json::from_str(&newval)?),
                    other => bail!("unsupported value type {other}"),
                };
                if let Err(e) = set(&mut v, &keypath, new, cmd == "insert") {
                    eprintln!("{f}: Could not modify plist, error: {e}");
                    return Ok(1);
                }
                let binary = std::fs::read(path)?.starts_with(b"bplist");
                let dest = out.clone().unwrap_or_else(|| path.to_path_buf());
                write_format(&v, if binary { "binary1" } else { "xml1" }, &dest)?;
            }
            _ => unreachable!(),
        }
    }
    Ok(status)
}

/// Writes `v` to `dest`, or to stdout when `dest` is `-`, as Apple's
/// plutil does.
fn write_format(v: &plist::Value, fmt: &str, dest: &Path) -> Result<()> {
    let mut buf = Vec::new();
    match fmt {
        "xml1" => v.to_writer_xml(&mut buf)?,
        "binary1" => v.to_writer_binary(&mut buf)?,
        "json" => buf = serde_json::to_string(&to_json(v))?.into_bytes(),
        other => bail!("unknown format specifier: {other} (use xml1, binary1 or json)"),
    }
    if dest == Path::new("-") {
        use std::io::Write;
        std::io::stdout().write_all(&buf)?;
    } else {
        std::fs::write(dest, buf)?;
    }
    Ok(())
}

fn extract<'a>(v: &'a plist::Value, keypath: &str) -> Option<&'a plist::Value> {
    let mut cur = v;
    for part in keypath.split('.').filter(|p| !p.is_empty()) {
        cur = match cur {
            plist::Value::Dictionary(d) => d.get(part)?,
            plist::Value::Array(a) => a.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn raw(v: &plist::Value) -> String {
    match v {
        plist::Value::String(s) => s.clone(),
        plist::Value::Boolean(b) => b.to_string(),
        plist::Value::Integer(i) => i.to_string(),
        plist::Value::Real(r) => r.to_string(),
        plist::Value::Array(a) => a.len().to_string(),
        plist::Value::Dictionary(d) => d.keys().cloned().collect::<Vec<_>>().join("\n"),
        other => format!("{other:?}"),
    }
}

fn to_json(v: &plist::Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        plist::Value::String(s) => J::String(s.clone()),
        plist::Value::Boolean(b) => J::Bool(*b),
        plist::Value::Integer(i) => i
            .as_signed()
            .map(J::from)
            .or_else(|| i.as_unsigned().map(J::from))
            .unwrap_or(J::Null),
        plist::Value::Real(r) => serde_json::Number::from_f64(*r)
            .map(J::Number)
            .unwrap_or(J::Null),
        plist::Value::Array(a) => J::Array(a.iter().map(to_json).collect()),
        plist::Value::Dictionary(d) => {
            J::Object(d.iter().map(|(k, v)| (k.clone(), to_json(v))).collect())
        }
        plist::Value::Date(d) => J::String(d.to_xml_format()),
        plist::Value::Data(b) => J::String(b.iter().map(|x| format!("{x:02x}")).collect()),
        _ => J::Null,
    }
}

fn pretty(v: &plist::Value, indent: usize) -> String {
    let pad = "  ".repeat(indent + 1);
    let end = "  ".repeat(indent);
    match v {
        plist::Value::Dictionary(d) => {
            let mut s = String::from("{\n");
            for (k, v) in d {
                s += &format!("{pad}\"{k}\" => {}\n", pretty(v, indent + 1));
            }
            s + &end + "}"
        }
        plist::Value::Array(a) => {
            let mut s = String::from("[\n");
            for (i, v) in a.iter().enumerate() {
                s += &format!("{pad}{i} => {}\n", pretty(v, indent + 1));
            }
            s + &end + "]"
        }
        plist::Value::String(s) => format!("\"{s}\""),
        other => raw(other),
    }
}

fn from_json(j: &serde_json::Value) -> plist::Value {
    use serde_json::Value as J;
    match j {
        J::Null => plist::Value::String(String::new()),
        J::Bool(b) => plist::Value::Boolean(*b),
        J::Number(n) => match n.as_i64() {
            Some(i) => plist::Value::Integer(i.into()),
            None => plist::Value::Real(n.as_f64().unwrap_or(0.0)),
        },
        J::String(s) => plist::Value::String(s.clone()),
        J::Array(a) => plist::Value::Array(a.iter().map(from_json).collect()),
        J::Object(o) => {
            plist::Value::Dictionary(o.iter().map(|(k, v)| (k.clone(), from_json(v))).collect())
        }
    }
}

/// Sets the value at a dotted keypath (array elements by index), as
/// `plutil -insert` (fails if present) and `-replace` (inserts or replaces).
fn set(v: &mut plist::Value, keypath: &str, new: plist::Value, insert: bool) -> Result<()> {
    let (head, last) = match keypath.rsplit_once('.') {
        Some((h, l)) => (Some(h), l),
        None => (None, keypath),
    };
    let mut cur = v;
    if let Some(h) = head {
        for k in h.split('.') {
            cur = match cur {
                plist::Value::Dictionary(d) => d.get_mut(k),
                plist::Value::Array(a) => k.parse::<usize>().ok().and_then(|i| a.get_mut(i)),
                _ => None,
            }
            .ok_or_else(|| {
                anyhow::anyhow!("No value at that key path or invalid key path: {keypath}")
            })?;
        }
    }
    match cur {
        plist::Value::Dictionary(d) => {
            if insert && d.contains_key(last) {
                bail!("Value already exists at key path {keypath}");
            }
            d.insert(last.to_string(), new);
        }
        plist::Value::Array(a) => {
            let i: usize = last.parse().context("invalid array index")?;
            if i > a.len() {
                bail!("Index out of range at key path {keypath}");
            }
            if insert || i == a.len() {
                a.insert(i, new);
            } else {
                a[i] = new;
            }
        }
        _ => bail!("Key path not a container: {keypath}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_and_replace() {
        let mut v = plist::Value::Dictionary(plist::Dictionary::new());
        set(
            &mut v,
            "NSBonjourServices",
            from_json(&serde_json::json!(["_a._tcp"])),
            true,
        )
        .unwrap();
        set(
            &mut v,
            "NSBonjourServices.0",
            plist::Value::String("_b._tcp".into()),
            true,
        )
        .unwrap();
        let arr = v.as_dictionary().unwrap()["NSBonjourServices"]
            .as_array()
            .unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0].as_string(), Some("_b._tcp"));
        // -insert refuses an existing key; -replace overwrites it.
        assert!(set(
            &mut v,
            "NSBonjourServices",
            plist::Value::Boolean(true),
            true
        )
        .is_err());
        set(
            &mut v,
            "NSBonjourServices",
            plist::Value::Boolean(true),
            false,
        )
        .unwrap();
        assert_eq!(
            v.as_dictionary().unwrap()["NSBonjourServices"].as_boolean(),
            Some(true)
        );
        assert!(set(&mut v, "Missing.Key", plist::Value::Boolean(true), true).is_err());
    }
}
