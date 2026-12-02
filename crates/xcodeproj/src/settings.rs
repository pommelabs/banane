//! Build settings: layering, `$(inherited)`, macro expansion and `.xcconfig` files.

use anyhow::{Context, Result};
use indexmap::IndexMap;
use std::path::Path;

/// Layered build settings. Later layers override earlier ones, and
/// `$(inherited)` in a layer refers to the value from the layers below it.
///
/// A layer can also hold conditional settings, such as
/// `KEY[sdk=iphoneos*][config=Release]`. Within a layer, the last one whose
/// conditions all match wins over the plain `KEY`, as in Xcode.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    layers: Vec<IndexMap<String, String>>,
    /// For each layer, its conditional keys by setting name, in order.
    conditional: Vec<IndexMap<String, Vec<String>>>,
}

/// The settings that conditions test, by condition name.
const CONDITIONS: &[(&str, &str)] = &[
    ("sdk", "SDK_NAME"),
    ("config", "CONFIGURATION"),
    ("arch", "CURRENT_ARCH"),
    ("variant", "CURRENT_VARIANT"),
];

impl Settings {
    pub fn new() -> Settings {
        Settings::default()
    }

    pub fn push_layer(&mut self, layer: IndexMap<String, String>) {
        let mut conditional: IndexMap<String, Vec<String>> = IndexMap::new();
        for k in layer.keys() {
            if let Some((base, _)) = k.split_once('[') {
                conditional
                    .entry(base.trim().to_string())
                    .or_default()
                    .push(k.clone());
            }
        }
        self.layers.push(layer);
        self.conditional.push(conditional);
    }

    /// Sets a value in a new top layer.
    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        let mut m = IndexMap::new();
        m.insert(key.to_string(), value.into());
        self.push_layer(m);
    }

    /// Every setting name defined in any layer, sorted, without conditions.
    pub fn keys(&self) -> Vec<String> {
        let mut out: IndexMap<String, ()> = IndexMap::new();
        for l in &self.layers {
            for k in l.keys() {
                let base = k.split_once('[').map_or(k.as_str(), |(b, _)| b.trim());
                out.insert(base.to_string(), ());
            }
        }
        let mut keys: Vec<String> = out.into_keys().collect();
        keys.sort();
        keys
    }

    /// The raw value at or below layer index `top` (exclusive), resolving `$(inherited)`.
    fn raw_below(&self, key: &str, top: usize) -> Option<(String, usize)> {
        // A condition's own settings can't be conditional, or testing the
        // condition would recurse.
        let tested = CONDITIONS.iter().any(|(_, s)| *s == key);
        for i in (0..top).rev() {
            if !tested {
                if let Some(keys) = self.conditional[i].get(key) {
                    let hit = keys.iter().rev().find(|k| self.conditions_hold(k, key));
                    if let Some(k) = hit {
                        return Some((self.layers[i][k.as_str()].clone(), i));
                    }
                }
            }
            if let Some(v) = self.layers[i].get(key) {
                return Some((v.clone(), i));
            }
        }
        None
    }

    /// Whether every condition in `full` (`KEY[sdk=iphoneos*][config=Release]`,
    /// or `KEY[sdk=iphoneos*,arch=arm64]`) holds for these settings.
    fn conditions_hold(&self, full: &str, key: &str) -> bool {
        let rest = &full[full.find('[').unwrap_or(full.len())..];
        rest.split(['[', ']', ','])
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .all(|c| {
                let Some((name, pattern)) = c.split_once('=') else {
                    return false;
                };
                let Some((_, setting)) = CONDITIONS.iter().find(|(n, _)| *n == name.trim()) else {
                    return false;
                };
                if *setting == key {
                    return false;
                }
                let value = self.get(setting);
                let value = if value.is_empty() && *setting == "CURRENT_VARIANT" {
                    "normal".to_string()
                } else {
                    value
                };
                glob_match(pattern.trim(), &value)
            })
    }

    /// Fully expanded value of a setting, or empty if unset.
    pub fn get(&self, key: &str) -> String {
        self.expand_key(key, self.layers.len(), 0)
    }

    /// Whether a setting is defined anywhere.
    pub fn is_set(&self, key: &str) -> bool {
        self.layers.iter().any(|l| l.contains_key(key))
    }

    /// `YES`/`NO` boolean settings.
    pub fn bool(&self, key: &str) -> bool {
        matches!(
            self.get(key).trim().to_ascii_uppercase().as_str(),
            "YES" | "TRUE" | "1"
        )
    }

    /// A list setting split the way Xcode splits them (whitespace, with quotes).
    pub fn list(&self, key: &str) -> Vec<String> {
        split_list(&self.get(key))
    }

    fn expand_key(&self, key: &str, top: usize, depth: usize) -> String {
        if depth > 64 {
            return String::new();
        }
        match self.raw_below(key, top) {
            Some((raw, layer)) => self.expand_in(&raw, key, layer, depth + 1),
            None => String::new(),
        }
    }

    /// Expands macros in `text`, as if it were a value at layer `layer` of setting `key`.
    fn expand_in(&self, text: &str, key: &str, layer: usize, depth: usize) -> String {
        let mut out = String::new();
        let b = text.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'$' && i + 1 < b.len() && (b[i + 1] == b'(' || b[i + 1] == b'{') {
                let close = if b[i + 1] == b'(' { b')' } else { b'}' };
                let open = b[i + 1];
                let mut j = i + 2;
                let mut nest = 1;
                while j < b.len() {
                    if b[j] == open {
                        nest += 1;
                    } else if b[j] == close {
                        nest -= 1;
                        if nest == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                if j >= b.len() {
                    out.push_str(&text[i..]);
                    break;
                }
                let inner = self.expand_in(&text[i + 2..j], key, layer, depth + 1);
                out.push_str(&self.expand_ref(&inner, key, layer, depth));
                i = j + 1;
            } else {
                let ch = text[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        out
    }

    fn expand_ref(&self, reference: &str, key: &str, layer: usize, depth: usize) -> String {
        let mut parts = reference.split(':');
        let name = parts.next().unwrap_or("");
        let value = if name == "inherited" {
            self.expand_key(key, layer, depth + 1)
        } else {
            self.expand_key(name, self.layers.len(), depth + 1)
        };
        parts.fold(value, |v, op| apply_operator(&v, op))
    }
}

/// Matches `text` against a condition pattern, where `*` matches any run.
fn glob_match(pattern: &str, text: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == text,
        Some((head, tail)) => {
            let Some(rest) = text.strip_prefix(head) else {
                return false;
            };
            (0..=rest.len())
                .filter(|&i| rest.is_char_boundary(i))
                .any(|i| glob_match(tail, &rest[i..]))
        }
    }
}

/// Expands `$(NAME)` references in arbitrary text (e.g. Info.plist values).
pub fn expand(settings: &Settings, text: &str) -> String {
    settings.expand_in(text, "", settings.layers.len(), 0)
}

fn apply_operator(v: &str, op: &str) -> String {
    if let Some(d) = op.strip_prefix("default=") {
        return if v.is_empty() {
            d.to_string()
        } else {
            v.to_string()
        };
    }
    match op {
        "lower" => v.to_lowercase(),
        "upper" => v.to_uppercase(),
        "identifier" | "c99extidentifier" => v
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if c.is_ascii_alphanumeric() && !(i == 0 && c.is_ascii_digit()) || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect(),
        "rfc1034identifier" => v
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' {
                    c
                } else {
                    '-'
                }
            })
            .collect(),
        "quote" => {
            if v.contains(' ') {
                format!("\"{v}\"")
            } else {
                v.to_string()
            }
        }
        "base" => Path::new(v)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string(),
        "file" => Path::new(v)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string(),
        "dir" => Path::new(v)
            .parent()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string(),
        "suffix" => Path::new(v)
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default(),
        "standardizepath" | "absolutepath" => v.to_string(),
        _ => v.to_string(),
    }
}

/// Splits a list-valued setting on whitespace, honouring double quotes.
pub fn split_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut has = false;
    for c in s.chars() {
        match c {
            '"' => {
                in_q = !in_q;
                has = true;
            }
            c if c.is_whitespace() && !in_q => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// Reads an `.xcconfig` file, following `#include` (and `#include?`) lines.
/// Conditional settings (`KEY[sdk=...]`) are kept as they are written, for
/// [`Settings`] to resolve.
pub fn read_xcconfig(path: &Path) -> Result<IndexMap<String, String>> {
    let mut out = IndexMap::new();
    read_xcconfig_into(path, &mut out, 0)?;
    Ok(out)
}

fn read_xcconfig_into(path: &Path, out: &mut IndexMap<String, String>, depth: usize) -> Result<()> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#include") {
            let optional = rest.starts_with('?');
            let target = rest.trim_start_matches('?').trim().trim_matches('"');
            let inc = path.parent().unwrap_or(Path::new(".")).join(target);
            if depth < 16 && (inc.exists() || !optional) {
                read_xcconfig_into(&inc, out, depth + 1)?;
            }
            continue;
        }
        // The `=` that ends the name comes after any `[cond=value]`.
        let mut name_end = line.find(['[', '=']).unwrap_or(0);
        while line[name_end..].starts_with('[') {
            match line[name_end..].find(']') {
                Some(i) => name_end += i + 1,
                None => break,
            }
        }
        let split = line[name_end..]
            .find('=')
            .map(|i| (&line[..name_end + i], &line[name_end + i + 1..]));
        if let Some((k, v)) = split {
            let k = k.trim();
            out.insert(
                k.to_string(),
                v.trim().trim_end_matches(';').trim().to_string(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn layers_and_inherited() {
        let mut s = Settings::new();
        s.push_layer(layer(&[("FLAGS", "-a"), ("TARGET_NAME", "My App")]));
        s.push_layer(layer(&[("FLAGS", "$(inherited) -b")]));
        s.push_layer(layer(&[
            ("FLAGS", "$(inherited) -c"),
            ("PRODUCT_NAME", "$(TARGET_NAME)"),
        ]));
        assert_eq!(s.get("FLAGS"), "-a -b -c");
        assert_eq!(s.get("PRODUCT_NAME"), "My App");
        assert_eq!(
            expand(&s, "dev.pomme.$(PRODUCT_NAME:rfc1034identifier)"),
            "dev.pomme.My-App"
        );
        assert_eq!(expand(&s, "${PRODUCT_NAME:c99extidentifier}"), "My_App");
        assert_eq!(s.get("UNSET"), "");
        assert_eq!(expand(&s, "$(UNSET:default=x)"), "x");
    }

    #[test]
    fn conditional_settings() {
        let mut s = Settings::new();
        s.push_layer(layer(&[
            ("SDK_NAME", "iphoneos27.2"),
            ("CONFIGURATION", "Release"),
            ("CURRENT_ARCH", "arm64"),
        ]));
        s.push_layer(layer(&[
            ("FLAVOR", "release"),
            ("FLAVOR[config=Debug]", "debug"),
            ("FW[sdk=iphonesimulator*]", "sim/$(FLAVOR)"),
            ("FW[sdk=iphoneos*]", "device/$(FLAVOR)"),
            ("FLAGS", "-a"),
            ("FLAGS[sdk=iphoneos*][arch=arm64]", "$(inherited) -b"),
            ("FLAGS[sdk=iphoneos*,arch=x86_64]", "-x"),
            ("ONLY[config=Debug]", "yes"),
        ]));
        s.push_layer(layer(&[("FLAGS", "$(inherited) -c")]));
        assert_eq!(s.get("FLAVOR"), "release");
        assert_eq!(s.get("FW"), "device/release");
        assert_eq!(s.get("FLAGS").trim(), "-b -c");
        assert_eq!(s.get("ONLY"), "");
        assert!(s.keys().contains(&"FW".to_string()));
        assert!(!s.keys().iter().any(|k| k.contains('[')));
        s.set("CONFIGURATION", "Debug");
        assert_eq!(s.get("FW"), "device/debug");
        assert_eq!(s.get("ONLY"), "yes");
        assert!(glob_match("iphone*", "iphoneos27.2"));
        assert!(glob_match("*os*", "iphoneos"));
        assert!(!glob_match("iphonesimulator*", "iphoneos27.2"));
    }

    #[test]
    fn reads_conditional_xcconfig_lines() {
        let dir = std::env::temp_dir().join(format!("xcconfig-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.xcconfig");
        std::fs::write(
            &path,
            "A = 1\nC = x[0]=y\nA[sdk=iphoneos*][config=Release] = $(X)/b=c // note\nB[arch=arm64]=2\n",
        )
        .unwrap();
        let m = read_xcconfig(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(m["A"], "1");
        assert_eq!(m["A[sdk=iphoneos*][config=Release]"], "$(X)/b=c");
        assert_eq!(m["B[arch=arm64]"], "2");
        assert_eq!(m["C"], "x[0]=y");
    }

    #[test]
    fn splits_lists() {
        assert_eq!(
            split_list(r#"-ObjC "-framework Foo" -lz"#),
            vec!["-ObjC", "-framework Foo", "-lz"]
        );
    }
}
