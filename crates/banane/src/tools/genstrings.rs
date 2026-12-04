//! `genstrings`: writes `.strings` files from the localized strings in
//! source files, as macOS's /usr/bin/genstrings does.
//!
//! Apps run it in script phases to keep their base `Localizable.strings`
//! up to date (VLC's "Generate Localized Strings" phase does). Linux and
//! Windows have no `genstrings`.
//!
//! Written for banane from genstrings' manual page. It finds calls to
//! `NSLocalizedString`, `NSLocalizedStringFromTable`,
//! `NSLocalizedStringFromTableInBundle`, `NSLocalizedStringWithDefaultValue`,
//! their `CFCopyLocalizedString` counterparts and the routines named with
//! `-s`, in Objective-C (`@"..."`) and Swift (`"..."`, with argument
//! labels), outside string literals. Like Apple's, it also finds calls in
//! comments: VLC keeps keys whose only use is commented out, and its
//! strings script drops the keys genstrings doesn't report. For each table it writes `<table>.strings`
//! in `-o`'s folder (the current one by default): entries sorted by key,
//! each with its comments, the value being the key (or the default value),
//! with several format specifiers numbered (`%1$@`) unless
//! `-noPositionalParameters` is given. Files are UTF-16 with a byte order
//! mark, little-endian unless `-bigEndian` is given. `-a` appends to
//! existing files. A key made with Swift string interpolation is skipped
//! with a warning, as it can't be looked up. `-u`, `-q` and `-macRoman`
//! are accepted; `-SwiftUI` (`Text("...")`) is not supported.

use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut out_dir = PathBuf::from(".");
    let mut routines = vec![
        "NSLocalizedString".to_string(),
        "CFCopyLocalizedString".to_string(),
    ];
    let (mut append, mut big_endian, mut positional) = (false, false, true);
    let mut skip_tables = Vec::new();
    let mut files = Vec::new();
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" => out_dir = PathBuf::from(it.next().context("genstrings: -o needs a folder")?),
            "-s" => routines.push(it.next().context("genstrings: -s needs a routine")?.clone()),
            "-skipTable" => skip_tables.push(
                it.next()
                    .context("genstrings: -skipTable needs a table")?
                    .clone(),
            ),
            "-a" => append = true,
            "-bigEndian" => big_endian = true,
            "-littleEndian" => big_endian = false,
            "-noPositionalParameters" => positional = false,
            "-u" | "-q" | "-macRoman" | "-j" => {}
            "-SwiftUI" => bail!("genstrings: -SwiftUI is not supported"),
            s if s.starts_with('-') && s.len() > 1 => bail!("genstrings: unknown option {s}"),
            _ => files.push(PathBuf::from(a)),
        }
    }

    let mut tables: BTreeMap<String, BTreeMap<String, Entry>> = BTreeMap::new();
    for f in &files {
        let text = read_source(f)?;
        for s in scan(&text, &routines) {
            if s.key.contains("\\(") {
                eprintln!(
                    "genstrings: warning: {}: key \"{}\" uses string interpolation; skipped",
                    f.display(),
                    s.key
                );
                continue;
            }
            if skip_tables.contains(&s.table) {
                continue;
            }
            let entry = tables
                .entry(s.table)
                .or_default()
                .entry(s.key.clone())
                .or_insert_with(|| Entry {
                    value: s.value.clone().unwrap_or_else(|| s.key.clone()),
                    comments: Vec::new(),
                });
            if let Some(c) = s.comment {
                if !entry.comments.contains(&c) {
                    entry.comments.push(c);
                }
            }
        }
    }

    std::fs::create_dir_all(&out_dir)
        .with_context(|| format!("genstrings: {}", out_dir.display()))?;
    for (table, entries) in tables {
        let path = out_dir.join(format!("{table}.strings"));
        let mut text = String::new();
        if append {
            if let Ok(bytes) = std::fs::read(&path) {
                text = decode(&bytes);
            }
        }
        for (key, e) in entries {
            if e.comments.is_empty() {
                text.push_str("/* No comment provided by engineer. */\n");
            }
            for c in &e.comments {
                text.push_str(&format!("/* {c} */\n"));
            }
            let value = if positional {
                number_specifiers(&e.value)
            } else {
                e.value.clone()
            };
            text.push_str(&format!("\"{key}\" = \"{value}\";\n\n"));
        }
        std::fs::write(&path, encode(&text, big_endian))
            .with_context(|| format!("genstrings: {}", path.display()))?;
    }
    Ok(0)
}

struct Entry {
    value: String,
    comments: Vec<String>,
}

/// One localized string found in a source file.
#[derive(Debug, PartialEq)]
struct Found {
    key: String,
    table: String,
    value: Option<String>,
    comment: Option<String>,
}

fn read_source(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("genstrings: {}", path.display()))?;
    Ok(decode(&bytes))
}

/// Text from UTF-8, or UTF-16 with a byte order mark.
fn decode(bytes: &[u8]) -> String {
    let utf16 = |be: bool| {
        let (pairs, _) = bytes[2..].as_chunks::<2>();
        let units: Vec<u16> = pairs
            .iter()
            .map(|&c| {
                if be {
                    u16::from_be_bytes(c)
                } else {
                    u16::from_le_bytes(c)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, ..] => utf16(false),
        [0xfe, 0xff, ..] => utf16(true),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn encode(text: &str, big_endian: bool) -> Vec<u8> {
    let mut out = if big_endian {
        vec![0xfe, 0xff]
    } else {
        vec![0xff, 0xfe]
    };
    for u in text.encode_utf16() {
        out.extend_from_slice(&if big_endian {
            u.to_be_bytes()
        } else {
            u.to_le_bytes()
        });
    }
    out
}

/// The localized strings in `src`: calls to the routines (and their
/// `FromTable`, `FromTableInBundle` and `WithDefaultValue` forms) outside
/// string literals, comments included.
fn scan(src: &str, routines: &[String]) -> Vec<Found> {
    let b = src.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => i = skip_string(b, i),
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let word = &src[start..i];
                let mut j = i;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if b.get(j) != Some(&b'(') {
                    continue;
                }
                let Some(form) = routines.iter().find_map(|r| word.strip_prefix(r.as_str())) else {
                    continue;
                };
                let (args, end) = arguments(src, j + 1);
                i = end;
                if let Some(f) = interpret(form, &args) {
                    found.push(f);
                }
            }
            _ => i += 1,
        }
    }
    found
}

/// The index just past the string literal starting at `i` (a `"`).
fn skip_string(b: &[u8], mut i: usize) -> usize {
    // Swift's multi-line literals.
    if b[i..].starts_with(b"\"\"\"") {
        i += 3;
        while i < b.len() && !b[i..].starts_with(b"\"\"\"") {
            i += if b[i] == b'\\' { 2 } else { 1 };
        }
        return (i + 3).min(b.len());
    }
    i += 1;
    while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
        i += if b[i] == b'\\' { 2 } else { 1 };
    }
    (i + 1).min(b.len())
}

/// One argument of a call: its Swift label, if any, and its text.
#[derive(Debug)]
struct Arg {
    label: Option<String>,
    text: String,
}

/// The arguments of the call whose `(` is just before `start`, and the
/// index past its `)`.
fn arguments(src: &str, start: usize) -> (Vec<Arg>, usize) {
    let b = src.as_bytes();
    let (mut depth, mut i, mut arg_start) = (0usize, start, start);
    let mut args = Vec::new();
    let push = |s: &str, args: &mut Vec<Arg>| {
        let s = s.trim();
        // A Swift label: an identifier and a colon, outside any literal.
        let label_end = s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
        let (label, text) = match label_end {
            Some(n)
                if n > 0
                    && s[n..].trim_start().starts_with(':')
                    && !s[n..].trim_start().starts_with("::") =>
            {
                (
                    Some(s[..n].to_string()),
                    s[n..].trim_start()[1..].trim().to_string(),
                )
            }
            _ => (None, s.to_string()),
        };
        if !(label.is_none() && text.is_empty()) {
            args.push(Arg { label, text });
        }
    };
    while i < b.len() {
        match b[i] {
            b'"' => {
                i = skip_string(b, i);
                continue;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b')' => {
                push(&src[arg_start..i], &mut args);
                return (args, i + 1);
            }
            b',' if depth == 0 => {
                push(&src[arg_start..i], &mut args);
                arg_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    (args, i)
}

/// The contents of a string literal argument: `"..."`, `@"..."`, or
/// several adjacent Objective-C literals, joined. None for anything else
/// (`nil`, a variable, a call).
fn literal(text: &str) -> Option<String> {
    let mut rest = text.trim();
    let mut out = String::new();
    let mut any = false;
    while !rest.is_empty() {
        rest = rest.strip_prefix('@').unwrap_or(rest);
        if !rest.starts_with('"') || rest.starts_with("\"\"\"") {
            return None;
        }
        let end = skip_string(rest.as_bytes(), 0);
        out.push_str(&rest[1..end - 1]);
        any = true;
        rest = rest[end..].trim_start();
    }
    any.then_some(out)
}

/// The string a call to a routine's `form` (`""`, `"FromTable"`, ...)
/// declares.
fn interpret(form: &str, args: &[Arg]) -> Option<Found> {
    let labeled = |name: &str| args.iter().find(|a| a.label.as_deref() == Some(name));
    if args.iter().any(|a| a.label.is_some()) {
        // Swift: NSLocalizedString(_ key:, tableName:, bundle:, value:, comment:).
        let key = literal(&args.first()?.text)?;
        return Some(Found {
            key,
            table: labeled("tableName")
                .and_then(|a| literal(&a.text))
                .unwrap_or_else(|| "Localizable".into()),
            value: labeled("value")
                .and_then(|a| literal(&a.text))
                .filter(|v| !v.is_empty()),
            comment: labeled("comment")
                .and_then(|a| literal(&a.text))
                .filter(|c| !c.is_empty()),
        });
    }
    let text = |n: usize| args.get(n).and_then(|a| literal(&a.text));
    let (table, value, comment) = match form {
        "" => (None, None, 1),
        "FromTable" => (Some(1), None, 2),
        "FromTableInBundle" => (Some(1), None, 3),
        "WithDefaultValue" => (Some(1), Some(3), 4),
        _ => return None,
    };
    Some(Found {
        key: text(0)?,
        table: table.and_then(text).unwrap_or_else(|| "Localizable".into()),
        value: value.and_then(text),
        comment: text(comment).filter(|c| !c.is_empty()),
    })
}

/// `s` with its format specifiers numbered (`%@ of %d` becomes
/// `%1$@ of %2$d`) when it has more than one and none is numbered yet.
fn number_specifiers(s: &str) -> String {
    let b = s.as_bytes();
    let mut specs = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            i += 1;
            continue;
        }
        if b.get(i + 1) == Some(&b'%') {
            i += 2;
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < b.len() && (b[j].is_ascii_digit() || b"$.-+ #'lhqLzjt".contains(&b[j])) {
            if b[j] == b'$' {
                return s.to_string();
            }
            j += 1;
        }
        if j < b.len() && (b[j].is_ascii_alphabetic() || b[j] == b'@') {
            specs.push(start);
            i = j + 1;
        } else {
            i = j;
        }
    }
    if specs.len() < 2 {
        return s.to_string();
    }
    let mut out = String::new();
    let mut last = 0;
    for (n, at) in specs.iter().enumerate() {
        out.push_str(&s[last..*at]);
        out.push_str(&format!("{}$", n + 1));
        last = *at;
    }
    out.push_str(&s[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routines() -> Vec<String> {
        vec!["NSLocalizedString".into(), "CFCopyLocalizedString".into()]
    }

    #[test]
    fn finds_objc_and_swift_calls_outside_string_literals() {
        let src = r#"
            label.text = NSLocalizedString(@"PLAY", @"play button");
            // NSLocalizedString(@"OLD", nil);
            /* NSLocalizedString(@"OLDER", nil); */
            NSString *s = @"NSLocalizedString(@\"NOT\", nil)";
            t = NSLocalizedStringFromTable(@"T_KEY", @"Other", nil);
            let x = NSLocalizedString("SWIFT_KEY", comment: "")
            let y = NSLocalizedString("WITH_TABLE", tableName: "Extra", value: "Default", comment: "c")
            let z = NSLocalizedString("A, (B)", comment: "commas")
        "#;
        let found = scan(src, &routines());
        let keys: Vec<_> = found.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "PLAY",
                "OLD",
                "OLDER",
                "T_KEY",
                "SWIFT_KEY",
                "WITH_TABLE",
                "A, (B)"
            ]
        );
        assert_eq!(found[0].comment.as_deref(), Some("play button"));
        assert_eq!(found[3].table, "Other");
        assert_eq!(found[4].comment, None);
        assert_eq!(found[5].table, "Extra");
        assert_eq!(found[5].value.as_deref(), Some("Default"));
    }

    #[test]
    fn numbers_several_format_specifiers() {
        assert_eq!(number_specifiers("%@ of %d"), "%1$@ of %2$d");
        assert_eq!(number_specifiers("%d%% done"), "%d%% done");
        assert_eq!(number_specifiers("%1$@ %2$@"), "%1$@ %2$@");
        assert_eq!(number_specifiers("%.1f MB of %lld"), "%1$.1f MB of %2$lld");
    }

    #[test]
    fn writes_sorted_utf16_tables() {
        let dir = std::env::temp_dir().join(format!("banane-genstrings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.m");
        std::fs::write(
            &src,
            "NSLocalizedString(@\"B\", @\"second\");\nNSLocalizedString(@\"A\", nil);\nNSLocalizedString(@\"B\", @\"again\");\n",
        )
        .unwrap();
        let out = dir.join("out");
        let args = [
            "genstrings",
            "-u",
            "-o",
            out.to_str().unwrap(),
            src.to_str().unwrap(),
        ];
        assert_eq!(
            main(args.iter().map(|s| s.to_string()).collect()).unwrap(),
            0
        );
        let bytes = std::fs::read(out.join("Localizable.strings")).unwrap();
        assert_eq!(&bytes[..2], &[0xff, 0xfe]);
        assert_eq!(
            decode(&bytes),
            "/* No comment provided by engineer. */\n\"A\" = \"A\";\n\n/* second */\n/* again */\n\"B\" = \"B\";\n\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
