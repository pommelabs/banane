//! Build settings: layering, `$(inherited)`, macro expansion and `.xcconfig` files.

use anyhow::{Context, Result};
use indexmap::IndexMap;
use std::path::Path;

/// Layered build settings. Later layers override earlier ones, and
/// `$(inherited)` in a layer refers to the value from the layers below it.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    layers: Vec<IndexMap<String, String>>,
}

impl Settings {
    pub fn new() -> Settings {
        Settings::default()
    }

    pub fn push_layer(&mut self, layer: IndexMap<String, String>) {
        self.layers.push(layer);
    }

    /// Sets a value in a new top layer.
    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        let mut m = IndexMap::new();
        m.insert(key.to_string(), value.into());
        self.layers.push(m);
    }

    /// Every setting name defined in any layer, in first-seen order.
    pub fn keys(&self) -> Vec<String> {
        let mut out: IndexMap<String, ()> = IndexMap::new();
        for l in &self.layers {
            for k in l.keys() {
                out.insert(k.clone(), ());
            }
        }
        let mut keys: Vec<String> = out.into_keys().collect();
        keys.sort();
        keys
    }

    /// The raw value at or below layer index `top` (exclusive), resolving `$(inherited)`.
    fn raw_below(&self, key: &str, top: usize) -> Option<(String, usize)> {
        for i in (0..top).rev() {
            if let Some(v) = self.layers[i].get(key) {
                return Some((v.clone(), i));
            }
        }
        None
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
/// Conditional settings (`KEY[sdk=...]`) are skipped for now.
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
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            if k.contains('[') {
                continue;
            }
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
    fn splits_lists() {
        assert_eq!(
            split_list(r#"-ObjC "-framework Foo" -lz"#),
            vec!["-ObjC", "-framework Foo", "-lz"]
        );
    }
}
