//! `PlistBuddy`: read and edit a property list with `-c` commands, as Run
//! Script phases do through `/usr/libexec/PlistBuddy` (for example to add
//! entries to the built app's Info.plist).
//!
//! Written from the PlistBuddy man page. The commands are Print, Set, Add,
//! Delete, Clear, Merge, Save and Exit; entries are `:Key:Sub:0` paths, and
//! an Add whose last component is empty (`:Array:`) appends to an array.
//! Interactive mode (no `-c`) isn't supported.

use anyhow::{anyhow, bail, Context, Result};
use plist::Value;
use std::path::{Path, PathBuf};

const USAGE: &str = "Usage: PlistBuddy [-cxh] <file.plist>
    -c \"<command>\" execute command, then exit
    -x output will be in the form of an xml plist where appropriate
    -h print the complete help info, with command guide

Commands:
    Print [<Entry>]                 Print the entry (the whole file by default)
    Set <Entry> <Value>             Set the value of an existing entry
    Add <Entry> <Type> [<Value>]    Add an entry; Type is string, array, dict,
                                    bool, real, integer, date or data
    Delete <Entry>                  Remove an entry
    Clear [<Type>]                  Replace the whole file with an empty container
    Merge <file.plist> [<Entry>]    Add the contents of a file to an entry
    Save                            Save the changes
    Exit                            Stop (unsaved changes are saved with -c)
";

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut commands = Vec::new();
    let mut xml = false;
    let mut file: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-c" => {
                i += 1;
                commands.push(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| anyhow!("-c needs a command"))?,
                );
            }
            "-x" => xml = true,
            "-h" => {
                print!("{USAGE}");
                return Ok(0);
            }
            a if file.is_none() && !a.starts_with('-') => file = Some(PathBuf::from(a)),
            a => {
                eprint!("PlistBuddy: unexpected argument {a}\n{USAGE}");
                return Ok(1);
            }
        }
        i += 1;
    }
    let Some(file) = file else {
        eprint!("{USAGE}");
        return Ok(1);
    };
    if commands.is_empty() {
        bail!("PlistBuddy's interactive mode isn't supported; pass commands with -c");
    }

    let mut doc = Document::open(&file)?;
    let mut status = 0;
    for command in &commands {
        match doc.run(command, xml) {
            Ok(Flow::Continue) => {}
            Ok(Flow::Exit) => break,
            Err(e) => {
                eprintln!("{e}");
                status = 1;
            }
        }
    }
    if doc.dirty {
        doc.save()?;
    }
    Ok(status)
}

enum Flow {
    Continue,
    Exit,
}

struct Document {
    path: PathBuf,
    root: Value,
    binary: bool,
    dirty: bool,
}

impl Document {
    fn open(path: &Path) -> Result<Document> {
        if !path.exists() {
            println!("File Doesn't Exist, Will Create: {}", path.display());
            return Ok(Document {
                path: path.into(),
                root: Value::Dictionary(Default::default()),
                binary: false,
                dirty: false,
            });
        }
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let root = Value::from_reader(std::io::Cursor::new(&bytes))
            .with_context(|| format!("{} isn't a property list", path.display()))?;
        Ok(Document {
            path: path.into(),
            root,
            binary: bytes.starts_with(b"bplist"),
            dirty: false,
        })
    }

    fn save(&mut self) -> Result<()> {
        if self.binary {
            self.root.to_file_binary(&self.path)
        } else {
            self.root.to_file_xml(&self.path)
        }
        .with_context(|| format!("writing {}", self.path.display()))?;
        self.dirty = false;
        Ok(())
    }

    fn run(&mut self, line: &str, xml: bool) -> Result<Flow> {
        let line = line.trim();
        let (verb, rest) = split_word(line);
        match verb.to_ascii_lowercase().as_str() {
            "print" => {
                let (entry, _) = split_word(rest);
                let value = if entry.is_empty() {
                    &self.root
                } else {
                    lookup(&self.root, entry)
                        .ok_or_else(|| anyhow!("Print: Entry, \"{entry}\", Does Not Exist"))?
                };
                if xml {
                    let mut out = Vec::new();
                    value.to_writer_xml(&mut out)?;
                    println!("{}", String::from_utf8_lossy(&out).trim_end());
                } else {
                    println!("{}", print(value, 0));
                }
            }
            "set" => {
                let (entry, value) = split_word(rest);
                let slot = lookup_mut(&mut self.root, entry)
                    .ok_or_else(|| anyhow!("Set: Entry, \"{entry}\", Does Not Exist"))?;
                let new = match &*slot {
                    Value::Dictionary(_) | Value::Array(_) => {
                        bail!("Set: Cannot Perform Set On Containers")
                    }
                    other => parse_value(type_name(other), unquote(value))
                        .map_err(|e| anyhow!("Set: {e}"))?,
                };
                *slot = new;
                self.dirty = true;
            }
            "add" => {
                let (entry, rest) = split_word(rest);
                let (ty, value) = split_word(rest);
                if ty.is_empty() {
                    bail!("Add: No Type Specified");
                }
                let new = parse_value(&ty.to_ascii_lowercase(), unquote(value))
                    .map_err(|e| anyhow!("Add: {e}"))?;
                add(&mut self.root, entry, new)?;
                self.dirty = true;
            }
            "delete" => {
                let (entry, _) = split_word(rest);
                delete(&mut self.root, entry)?;
                self.dirty = true;
            }
            "clear" => {
                let (ty, _) = split_word(rest);
                let ty = if ty.is_empty() {
                    "dict".to_string()
                } else {
                    ty.to_ascii_lowercase()
                };
                self.root = parse_value(&ty, "").map_err(|e| anyhow!("Clear: {e}"))?;
                self.dirty = true;
            }
            "merge" => {
                let (other, rest) = split_word(rest);
                let (entry, _) = split_word(rest);
                let source = Value::from_file(unquote(other))
                    .with_context(|| format!("Merge: reading {other}"))?;
                let target = if entry.is_empty() {
                    &mut self.root
                } else {
                    lookup_mut(&mut self.root, entry)
                        .ok_or_else(|| anyhow!("Merge: Entry, \"{entry}\", Does Not Exist"))?
                };
                merge(target, source)?;
                self.dirty = true;
            }
            "save" => {
                self.save()?;
                println!("Saving...");
            }
            "exit" | "quit" | "bye" => return Ok(Flow::Exit),
            "help" => print!("{USAGE}"),
            "" => {}
            other => bail!("Unrecognized Command: {other}"),
        }
        Ok(Flow::Continue)
    }
}

/// The first whitespace-separated word of `s` (quotes keep spaces in a
/// word), and the rest.
fn split_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    if let Some(stripped) = s.strip_prefix('"') {
        if let Some(end) = stripped.find('"') {
            return (&stripped[..end], stripped[end + 1..].trim_start());
        }
    }
    match s.find(char::is_whitespace) {
        Some(i) => (&s[..i], s[i..].trim_start()),
        None => (s, ""),
    }
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

/// An entry's components: `:CFBundleURLTypes:0:CFBundleURLSchemes` gives
/// `["CFBundleURLTypes", "0", "CFBundleURLSchemes"]`. `\:` is a colon in a key.
fn components(entry: &str) -> Vec<String> {
    let entry = entry.strip_prefix(':').unwrap_or(entry);
    let mut parts = vec![String::new()];
    let mut chars = entry.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(n) = chars.next() {
                    parts.last_mut().unwrap().push(n);
                }
            }
            ':' => parts.push(String::new()),
            c => parts.last_mut().unwrap().push(c),
        }
    }
    if parts.len() == 1 && parts[0].is_empty() {
        parts.clear();
    }
    parts
}

fn child<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Dictionary(d) => d.get(key),
        Value::Array(a) => a.get(key.parse::<usize>().ok()?),
        _ => None,
    }
}

fn child_mut<'a>(v: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    match v {
        Value::Dictionary(d) => d.get_mut(key),
        Value::Array(a) => a.get_mut(key.parse::<usize>().ok()?),
        _ => None,
    }
}

fn lookup<'a>(root: &'a Value, entry: &str) -> Option<&'a Value> {
    components(entry).iter().try_fold(root, |v, k| child(v, k))
}

fn lookup_mut<'a>(root: &'a mut Value, entry: &str) -> Option<&'a mut Value> {
    components(entry)
        .iter()
        .try_fold(root, |v, k| child_mut(v, k))
}

fn parent_and_last<'a>(
    root: &'a mut Value,
    entry: &str,
    verb: &str,
) -> Result<(&'a mut Value, String)> {
    let mut parts = components(entry);
    let last = parts
        .pop()
        .ok_or_else(|| anyhow!("{verb}: No Entry Specified"))?;
    let mut cur = root;
    for k in &parts {
        cur = child_mut(cur, k)
            .ok_or_else(|| anyhow!("{verb}: Entry, \"{entry}\", Does Not Exist"))?;
    }
    Ok((cur, last))
}

fn add(root: &mut Value, entry: &str, new: Value) -> Result<()> {
    let (parent, last) = parent_and_last(root, entry, "Add")?;
    match parent {
        Value::Dictionary(d) => {
            if d.contains_key(&last) {
                bail!("Add: \"{entry}\" Entry Already Exists");
            }
            d.insert(last, new);
        }
        Value::Array(a) => {
            if last.is_empty() {
                a.push(new);
            } else {
                let i: usize = last
                    .parse()
                    .map_err(|_| anyhow!("Add: Entry, \"{entry}\", Is Not An Array Index"))?;
                a.insert(i.min(a.len()), new);
            }
        }
        _ => bail!("Add: Can't Add Entry, \"{entry}\", To Parent"),
    }
    Ok(())
}

fn delete(root: &mut Value, entry: &str) -> Result<()> {
    let (parent, last) = parent_and_last(root, entry, "Delete")?;
    let removed = match parent {
        Value::Dictionary(d) => d.remove(&last).is_some(),
        Value::Array(a) => match last.parse::<usize>() {
            Ok(i) if i < a.len() => {
                a.remove(i);
                true
            }
            _ => false,
        },
        _ => false,
    };
    if !removed {
        bail!("Delete: Entry, \"{entry}\", Does Not Exist");
    }
    Ok(())
}

fn merge(target: &mut Value, source: Value) -> Result<()> {
    match (target, source) {
        (Value::Dictionary(t), Value::Dictionary(s)) => {
            for (k, v) in s {
                if t.contains_key(&k) {
                    eprintln!("Duplicate Entry Was Skipped: {k}");
                } else {
                    t.insert(k, v);
                }
            }
        }
        (Value::Array(t), Value::Array(s)) => t.extend(s),
        (Value::Array(t), v) => t.push(v),
        _ => bail!("Merge: Can't Merge Into That Entry"),
    }
    Ok(())
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Dictionary(_) => "dict",
        Value::Array(_) => "array",
        Value::Boolean(_) => "bool",
        Value::Integer(_) => "integer",
        Value::Real(_) => "real",
        Value::Date(_) => "date",
        Value::Data(_) => "data",
        _ => "string",
    }
}

fn parse_value(ty: &str, s: &str) -> Result<Value> {
    Ok(match ty {
        "string" => Value::String(s.to_string()),
        "dict" | "dictionary" => Value::Dictionary(Default::default()),
        "array" => Value::Array(Vec::new()),
        "bool" | "boolean" => Value::Boolean(matches!(
            s.to_ascii_lowercase().as_str(),
            "true" | "yes" | "1"
        )),
        "integer" => Value::Integer(if s.is_empty() {
            0i64.into()
        } else {
            s.parse::<i64>()
                .map_err(|_| anyhow!("Invalid Integer: {s}"))?
                .into()
        }),
        "real" => Value::Real(if s.is_empty() {
            0.0
        } else {
            s.parse().map_err(|_| anyhow!("Invalid Real: {s}"))?
        }),
        "date" => Value::Date(if s.is_empty() {
            std::time::SystemTime::now().into()
        } else {
            plist::Date::from_xml_format(s).map_err(|_| anyhow!("Invalid Date: {s}"))?
        }),
        "data" => Value::Data(s.as_bytes().to_vec()),
        other => bail!("Unrecognized Type: {other}"),
    })
}

/// PlistBuddy's own text form: `Dict {` / `Array {` blocks indented by four
/// spaces, `key = value` in dictionaries, and bare values otherwise.
fn print(v: &Value, indent: usize) -> String {
    let pad = "    ".repeat(indent + 1);
    let end = "    ".repeat(indent);
    match v {
        Value::Dictionary(d) => {
            let mut s = String::from("Dict {\n");
            for (k, v) in d {
                s += &format!("{pad}{k} = {}\n", print(v, indent + 1));
            }
            s + &end + "}"
        }
        Value::Array(a) => {
            let mut s = String::from("Array {\n");
            for v in a {
                s += &format!("{pad}{}\n", print(v, indent + 1));
            }
            s + &end + "}"
        }
        Value::String(s) => s.clone(),
        Value::Boolean(b) => b.to_string(),
        Value::Integer(i) => i.to_string(),
        Value::Real(r) => r.to_string(),
        Value::Date(d) => d.to_xml_format(),
        Value::Data(b) => String::from_utf8_lossy(b).into_owned(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(xml: &str) -> Document {
        Document {
            path: PathBuf::new(),
            root: Value::from_reader_xml(xml.as_bytes()).unwrap(),
            binary: false,
            dirty: false,
        }
    }

    const INFO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Client</string>
<key>NSUserActivityTypes</key><array><string>org.mozilla.a</string></array>
</dict></plist>"#;

    #[test]
    fn appends_to_an_array_and_finds_entries_by_index() {
        // What Firefox's add-browser-data-transfer-activities.sh does.
        let mut d = doc(INFO);
        assert!(lookup(&d.root, ":NSUserActivityTypes:0").is_some());
        assert!(lookup(&d.root, ":NSUserActivityTypes:1").is_none());
        d.run("Add :NSUserActivityTypes: string org.mozilla.b", false)
            .ok();
        let types = d.root.as_dictionary().unwrap()["NSUserActivityTypes"]
            .as_array()
            .unwrap();
        assert_eq!(types.len(), 2);
        assert_eq!(types[1].as_string(), Some("org.mozilla.b"));
        assert!(d.dirty);
    }

    #[test]
    fn set_keeps_the_type_and_add_refuses_duplicates() {
        let mut d = doc(INFO);
        d.run("Add :Count integer 3", false).unwrap();
        d.run("Set :Count 7", false).unwrap();
        assert_eq!(
            d.root.as_dictionary().unwrap()["Count"].as_signed_integer(),
            Some(7)
        );
        assert!(d.run("Add :CFBundleName string Other", false).is_err());
        assert!(d.run("Set :Missing x", false).is_err());
        d.run("Set :CFBundleName \"Firefox Beta\"", false).unwrap();
        assert_eq!(
            d.root.as_dictionary().unwrap()["CFBundleName"].as_string(),
            Some("Firefox Beta")
        );
    }

    #[test]
    fn deletes_and_nests() {
        let mut d = doc(INFO);
        d.run("Add :URLTypes array", false).unwrap();
        d.run("Add :URLTypes:0 dict", false).unwrap();
        d.run("Add :URLTypes:0:Schemes array", false).unwrap();
        d.run("Add :URLTypes:0:Schemes: string firefox", false)
            .unwrap();
        assert_eq!(
            lookup(&d.root, ":URLTypes:0:Schemes:0").and_then(Value::as_string),
            Some("firefox")
        );
        d.run("Delete :URLTypes:0", false).unwrap();
        assert_eq!(
            lookup(&d.root, ":URLTypes")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0)
        );
        assert!(d.run("Delete :URLTypes:0", false).is_err());
    }

    #[test]
    fn prints_like_plistbuddy() {
        let d = doc(INFO);
        assert_eq!(
            print(&d.root, 0),
            "Dict {\n    CFBundleName = Client\n    NSUserActivityTypes = Array {\n        org.mozilla.a\n    }\n}"
        );
    }
}
