//! `banane-preview-macros`: a Swift compiler plugin that expands SwiftUI's
//! `#Preview` and `@Entry` macros, and App Intents' schema and union value
//! macros (`app_intents_macros`).
//!
//! Xcode expands `#Preview` with a plugin of its own. cerise's SwiftUI
//! declares the macro with `#externalMacro(module: "BananePreviewMacros",
//! type: "PreviewMacro")`, and banane passes swiftc
//! `-load-plugin-executable <this tool>#BananePreviewMacros`.
//!
//! The compiler talks to an executable plugin over stdin and stdout: each
//! message is a little-endian 64-bit length followed by that many bytes of
//! JSON, in the format of swift-syntax's `PluginMessages.swift`
//! (`HostToPluginMessage` / `PluginToHostMessage`, Codable enums encoded as
//! `{"caseName": {labels...}}`).
//!
//! The expansion is what Xcode 27.2 produces (see conformance's
//! `apps/hello-swiftui/reference/xcode-27.2/macro-expansions.txt`): a
//! `DeveloperToolsSupport.PreviewRegistry` type recording where the preview
//! is and how to make it. Nothing in an app calls it; Xcode's previews find
//! it, so a build has the same symbols as Xcode's.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{Read, Write};

/// The plugin message protocol version this plugin speaks.
const PROTOCOL_VERSION: u64 = 7;

pub fn main(_args: Vec<String>) -> Result<u8> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    while let Some(msg) = read_message(&mut input)? {
        let reply = handle(&msg);
        write_message(&mut output, &reply)?;
    }
    Ok(0)
}

fn read_message(r: &mut impl Read) -> Result<Option<Value>> {
    let mut header = [0u8; 8];
    match r.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e).context("reading a plugin message"),
    }
    let len = u64::from_le_bytes(header) as usize;
    // The compiler ends the session with an empty message.
    if len == 0 {
        return Ok(None);
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)
        .context("reading a plugin message")?;
    Ok(Some(
        serde_json::from_slice(&body).context("parsing a plugin message")?,
    ))
}

fn write_message(w: &mut impl Write, v: &Value) -> Result<()> {
    let body = serde_json::to_vec(v)?;
    w.write_all(&(body.len() as u64).to_le_bytes())?;
    w.write_all(&body)?;
    w.flush()?;
    Ok(())
}

fn handle(msg: &Value) -> Value {
    if msg.get("getCapability").is_some() {
        return json!({"getCapabilityResult": {"capability": {"protocolVersion": PROTOCOL_VERSION}}});
    }
    if let Some(m) = msg.get("expandFreestandingMacro") {
        let (source, diagnostics) = match expand_freestanding(m) {
            Ok(s) => (Value::String(s), vec![]),
            Err(e) => (Value::Null, vec![diagnostic(m, &freestanding_error(m, &e))]),
        };
        return json!({"expandMacroResult": {"expandedSource": source, "diagnostics": diagnostics}});
    }
    if let Some(m) = msg.get("expandAttachedMacro") {
        let (source, diagnostics) = match expand_attached(m) {
            Ok(s) => (Value::String(s), vec![]),
            Err(e) => (
                Value::Null,
                vec![diagnostic(
                    m,
                    &format!("banane can't expand this macro: {e:#}"),
                )],
            ),
        };
        return json!({"expandMacroResult": {"expandedSource": source, "diagnostics": diagnostics}});
    }
    if msg.get("loadPluginLibrary").is_some() {
        return json!({"loadPluginLibraryResult": {"loaded": false, "diagnostics": []}});
    }
    json!({"expandMacroResult": {"expandedSource": null, "diagnostics": []}})
}

/// The message for a freestanding macro banane couldn't expand.
fn freestanding_error(m: &Value, e: &anyhow::Error) -> String {
    let type_name = m["macro"]["typeName"].as_str().unwrap_or("");
    if super::predicate_macros::MACROS.contains(&type_name) || type_name == "RuleMacro" {
        // Foundation's own wording, as Xcode shows it.
        format!("{e:#}")
    } else {
        format!("banane can't expand this #Preview: {e:#}")
    }
}

fn diagnostic(m: &Value, message: &str) -> Value {
    let syntax = if m.get("syntax").is_some() {
        &m["syntax"]
    } else {
        &m["attributeSyntax"]
    };
    let loc = &syntax["location"];
    let file = loc["fileName"].as_str().unwrap_or("");
    let offset = loc["offset"].as_u64().unwrap_or(0);
    json!({
        "message": message,
        "severity": "error",
        "position": {"fileName": file, "offset": offset},
        "highlights": [],
        "notes": [],
        "fixIts": [],
    })
}

fn expand_freestanding(m: &Value) -> Result<String> {
    let type_name = m["macro"]["typeName"].as_str().unwrap_or("");
    if super::predicate_macros::MACROS.contains(&type_name) {
        return super::predicate_macros::expand(m);
    }
    if type_name == "RuleMacro" {
        return expand_tip_rule(m["syntax"]["source"].as_str().unwrap_or(""));
    }
    // UIKit declares `#Preview` for closures that return a view controller
    // or a view; their body is not a SwiftUI view builder.
    let swiftui = match type_name {
        "PreviewMacro" => true,
        "UIKitPreviewMacro" => false,
        _ => bail!("unknown macro {type_name}"),
    };
    let discriminator = m["discriminator"].as_str().unwrap_or("");
    let syntax = &m["syntax"];
    let source = syntax["source"].as_str().unwrap_or("");
    let loc = &syntax["location"];
    let file_id = loc["fileID"].as_str().unwrap_or("");
    let line = loc["line"].as_u64().unwrap_or(0);
    let column = loc["column"].as_u64().unwrap_or(0);
    let call = parse_preview(source)?;
    Ok(expansion(
        discriminator,
        file_id,
        line,
        column,
        &call,
        swiftui,
    ))
}

/// TipKit's `#Rule(Self.$parameter, ...) { body }`: the same arguments
/// and trailing closure, given to `Tips.Rule`'s initializer.
fn expand_tip_rule(source: &str) -> Result<String> {
    let rest = source
        .trim_start()
        .strip_prefix("#Rule")
        .context("expected #Rule")?;
    let rest = rest.trim_start();
    if !(rest.starts_with('(') || rest.starts_with('{')) {
        bail!("#Rule needs a parameter list or a closure");
    }
    Ok(format!("TipKit.Tips.Rule{rest}"))
}

/// The parts of `#Preview(args) { body }`.
#[derive(Debug, PartialEq)]
struct PreviewCall {
    /// The parenthesized arguments, parentheses included, or empty.
    args: String,
    /// The trailing closure's statements.
    body: String,
}

fn parse_preview(source: &str) -> Result<PreviewCall> {
    let mut s = source.trim();
    // Attributes written on the macro, such as `@available(iOS 17, *)`.
    while let Some(attr) = s.strip_prefix('@') {
        let b = attr.as_bytes();
        let mut i = 0;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
            i += 1;
        }
        i = skip_trivia(b, i);
        if b.get(i) == Some(&b'(') {
            i = matching(b, i)? + 1;
        }
        s = attr[i..].trim_start();
    }
    let rest = s
        .strip_prefix('#')
        .and_then(|r| r.trim_start().strip_prefix("Preview"))
        .context("not a #Preview")?;
    let b = rest.as_bytes();
    let mut i = skip_trivia(b, 0);
    let mut args = String::new();
    if b.get(i) == Some(&b'(') {
        let end = matching(b, i)?;
        args = rest[i..=end].to_string();
        i = skip_trivia(b, end + 1);
    }
    if b.get(i) != Some(&b'{') {
        // `#Preview(body: { ... })` and other forms without a trailing closure.
        bail!("expected a trailing closure");
    }
    let end = matching(b, i)?;
    let body = rest[i + 1..end].to_string();
    if !rest[end + 1..].trim().is_empty() {
        bail!("unexpected text after the closure");
    }
    Ok(PreviewCall { args, body })
}

pub(super) fn skip_trivia(b: &[u8], mut i: usize) -> usize {
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            i = skip_block_comment(b, i);
        } else {
            return i;
        }
    }
}

fn skip_block_comment(b: &[u8], mut i: usize) -> usize {
    // Swift block comments nest.
    let mut depth = 0;
    while i < b.len() {
        if b[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else if b[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    i
}

/// The index of the bracket that closes the one at `open`, skipping
/// strings and comments.
pub(super) fn matching(b: &[u8], open: usize) -> Result<usize> {
    let mut stack = vec![b[open]];
    let mut i = open + 1;
    while i < b.len() {
        match b[i] {
            b'(' | b'[' | b'{' => {
                stack.push(b[i]);
                i += 1;
            }
            c @ (b')' | b']' | b'}') => {
                let want = match c {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                if stack.pop() != Some(want) {
                    bail!("unbalanced brackets");
                }
                if stack.is_empty() {
                    return Ok(i);
                }
                i += 1;
            }
            b'"' | b'#' if starts_string(b, i) => i = skip_string(b, i)?,
            b'/' if b[i..].starts_with(b"//") => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b[i..].starts_with(b"/*") => i = skip_block_comment(b, i),
            _ => i += 1,
        }
    }
    bail!("unbalanced brackets")
}

/// Whether a string literal starts at `i`: `"`, or raw `#"`.
pub(super) fn starts_string(b: &[u8], i: usize) -> bool {
    let mut j = i;
    while j < b.len() && b[j] == b'#' {
        j += 1;
    }
    j < b.len() && b[j] == b'"'
}

/// Skips a string literal starting at `i` (plain, multi-line or raw, with
/// interpolations) and returns the index after it.
pub(super) fn skip_string(b: &[u8], mut i: usize) -> Result<usize> {
    let mut hashes = 0;
    while b[i] == b'#' {
        hashes += 1;
        i += 1;
    }
    let multi = b[i..].starts_with(b"\"\"\"");
    let quote: &[u8] = if multi { b"\"\"\"" } else { b"\"" };
    i += quote.len();
    let close: Vec<u8> = quote
        .iter()
        .copied()
        .chain(std::iter::repeat_n(b'#', hashes))
        .collect();
    let mut escape = vec![b'\\'];
    escape.extend(std::iter::repeat_n(b'#', hashes));
    while i < b.len() {
        if b[i..].starts_with(&close) {
            return Ok(i + close.len());
        }
        if b[i..].starts_with(&escape) {
            let after = i + escape.len();
            if b.get(after) == Some(&b'(') {
                i = matching(b, after)? + 1;
            } else {
                i = after + 1;
            }
            continue;
        }
        i += 1;
    }
    bail!("unterminated string literal")
}

fn expansion(
    discriminator: &str,
    file_id: &str,
    line: u64,
    column: u64,
    call: &PreviewCall,
    swiftui: bool,
) -> String {
    let name = format!("{discriminator}15PreviewRegistryfMu_");
    let content = if swiftui {
        format!(
            r#"
            func __b_buildView(@SwiftUI.ViewBuilder body: () -> any SwiftUI.View) -> any SwiftUI.View {{
                body()
            }}
            return __b_buildView {{{}}}"#,
            call.body
        )
    } else {
        call.body.to_string()
    };
    let file_id = file_id.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        r#"@available(iOS 17.0, macOS 14.0, tvOS 17.0, visionOS 1.0, watchOS 10.0, *)
nonisolated struct {name}: DeveloperToolsSupport.PreviewRegistry {{
    static var fileID: String {{
        "{file_id}"
    }}
    static var line: Int {{
        {line}
    }}
    static var column: Int {{
        {column}
    }}

    @MainActor static func makePreview() throws -> DeveloperToolsSupport.Preview {{
        DeveloperToolsSupport.Preview{args} {{{content}
        }}
    }}
}}"#,
        args = call.args,
    )
}

/// `@Entry var name: Type = value`, written in an extension of
/// `EnvironmentValues`, `Transaction`, `ContainerValues` or `FocusedValues`:
/// a key type for the entry (the peer) and the property's accessors, which
/// read and write the values through that key.
fn expand_attached(m: &Value) -> Result<String> {
    let type_name = m["macro"]["typeName"].as_str().unwrap_or("");
    if super::app_intents_macros::MACROS.contains(&type_name) {
        return super::app_intents_macros::expand(m);
    }
    if type_name != "EntryMacro" {
        bail!("unknown macro {type_name}");
    }
    let decl = parse_entry(m["declSyntax"]["source"].as_str().unwrap_or(""))?;
    let key = format!("__Key_{}", decl.name);
    match m["macroRole"].as_str().unwrap_or("") {
        "accessor" => Ok(format!(
            "get {{\n    self[{key}.self]\n}}\nset {{\n    self[{key}.self] = newValue\n}}"
        )),
        "peer" => {
            let context = m["lexicalContext"]
                .as_array()
                .and_then(|c| c.first())
                .and_then(|c| c["source"].as_str())
                .unwrap_or("");
            let protocol = entry_key_protocol(context);
            let value = match (&decl.ty, &decl.value) {
                (Some(ty), Some(v)) => {
                    format!("typealias Value = {ty}\n    static var defaultValue: Value {{ {v} }}")
                }
                (Some(ty), None) if ty.ends_with('?') => {
                    format!("typealias Value = {ty}\n    static var defaultValue: Value {{ nil }}")
                }
                (None, Some(v)) => format!("static let defaultValue = {v}"),
                _ => bail!("an @Entry property needs a default value"),
            };
            Ok(format!(
                "private struct {key}: {protocol} {{\n    {value}\n}}"
            ))
        }
        role => bail!("@Entry doesn't have a {role} role"),
    }
}

/// The key protocol for the type the entry extends.
fn entry_key_protocol(context: &str) -> &'static str {
    let extended = context
        .trim_start()
        .strip_prefix("extension")
        .map(|r| r.trim_start())
        .unwrap_or("");
    let extended = extended.strip_prefix("SwiftUI.").unwrap_or(extended);
    let extended = extended.strip_prefix("SwiftUICore.").unwrap_or(extended);
    if extended.starts_with("Transaction") {
        "SwiftUI.TransactionKey"
    } else if extended.starts_with("ContainerValues") {
        "SwiftUI.ContainerValueKey"
    } else if extended.starts_with("FocusedValues") {
        "SwiftUI.FocusedValueKey"
    } else {
        "SwiftUI.EnvironmentKey"
    }
}

#[derive(Debug, PartialEq)]
struct EntryDecl {
    name: String,
    ty: Option<String>,
    value: Option<String>,
}

fn parse_entry(source: &str) -> Result<EntryDecl> {
    let b = source.as_bytes();
    // Skip attributes and modifiers up to `var`.
    let mut i = 0;
    loop {
        i = skip_trivia(b, i);
        if b.get(i) == Some(&b'@') {
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'.') {
                i += 1;
            }
            let j = skip_trivia(b, i);
            if b.get(j) == Some(&b'(') {
                i = matching(b, j)? + 1;
            }
            continue;
        }
        let start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
            i += 1;
        }
        if start == i {
            bail!("expected `var`");
        }
        let word = &source[start..i];
        let j = skip_trivia(b, i);
        if b.get(j) == Some(&b'(') {
            // `private(set)` and the like.
            i = matching(b, j)? + 1;
            continue;
        }
        if word == "var" {
            break;
        }
        if word == "let" {
            bail!("@Entry goes on a `var`");
        }
    }
    i = skip_trivia(b, i);
    let start = i;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'`') {
        i += 1;
    }
    let name = source[start..i].trim_matches('`').to_string();
    if name.is_empty() {
        bail!("expected the property's name");
    }
    i = skip_trivia(b, i);
    let mut ty = None;
    if b.get(i) == Some(&b':') {
        // The type runs to a top-level `=`, or to the end.
        let start = i + 1;
        let mut j = start;
        let mut depth = 0i32;
        while j < b.len() {
            match b[j] {
                b'(' | b'[' | b'<' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b'>' if j > 0 && b[j - 1] != b'-' => depth -= 1,
                b'=' if depth == 0 => break,
                _ => {}
            }
            j += 1;
        }
        ty = Some(source[start..j].trim().to_string());
        i = j;
    }
    let mut value = None;
    if b.get(i) == Some(&b'=') {
        value = Some(source[i + 1..].trim().to_string());
    }
    Ok(EntryDecl { name, ty, value })
}

#[cfg(test)]
mod tests {
    #[test]
    fn expands_tip_rule() {
        assert_eq!(
            expand_tip_rule("#Rule(Self.$timesLaunched) {\n    $0 > 3\n}").unwrap(),
            "TipKit.Tips.Rule(Self.$timesLaunched) {\n    $0 > 3\n}"
        );
        assert!(expand_tip_rule("#Rule x").is_err());
    }

    #[test]
    fn entry_declarations() {
        let d = parse_entry("@Entry var asyncSVGURLSession: URLSession = .shared").unwrap();
        assert_eq!(d.name, "asyncSVGURLSession");
        assert_eq!(d.ty.as_deref(), Some("URLSession"));
        assert_eq!(d.value.as_deref(), Some(".shared"));
        let d = parse_entry("@Entry public var handler: (Int) -> Void = { _ in }").unwrap();
        assert_eq!(d.ty.as_deref(), Some("(Int) -> Void"));
        assert_eq!(d.value.as_deref(), Some("{ _ in }"));
        let d = parse_entry("@Entry var items: [String: Int]? ").unwrap();
        assert_eq!(d.ty.as_deref(), Some("[String: Int]?"));
        assert_eq!(d.value, None);
        let d = parse_entry("@Entry var count = 3").unwrap();
        assert_eq!(d.ty, None);
        assert_eq!(d.value.as_deref(), Some("3"));
        assert_eq!(
            entry_key_protocol("extension EnvironmentValues {\n}"),
            "SwiftUI.EnvironmentKey"
        );
        assert_eq!(
            entry_key_protocol("extension Transaction {}"),
            "SwiftUI.TransactionKey"
        );
    }

    use super::*;

    #[test]
    fn parses_preview_with_attributes() {
        let call =
            parse_preview("@available(iOS 15.0, macOS 12.0, *)\n#Preview {\n    Text(\"Hi\")\n}")
                .unwrap();
        assert_eq!(call.args, "");
        assert!(call.body.contains("Text(\"Hi\")"));
    }

    #[test]
    fn parses_previews() {
        let c = parse_preview("#Preview {\n    ContentView()\n}").unwrap();
        assert_eq!(c.args, "");
        assert_eq!(c.body, "\n    ContentView()\n");

        let c = parse_preview(r#"#Preview("Dark (\("mode"))") { Text("}") /* } */ }"#).unwrap();
        assert_eq!(c.args, r#"("Dark (\("mode"))")"#);
        assert_eq!(c.body, r#" Text("}") /* } */ "#);

        let c = parse_preview("#Preview(\"A\", traits: .landscapeLeft) {\n  V(s: #\"\\\"}\"#)\n}")
            .unwrap();
        assert_eq!(c.args, "(\"A\", traits: .landscapeLeft)");

        assert!(parse_preview("#Preview(body: { V() })").is_err());
    }

    #[test]
    fn expands_like_xcode() {
        let call = parse_preview("#Preview {\n    ContentView()\n}").unwrap();
        let out = expansion("$s1A1BfMf_", "A/B.swift", 27, 1, &call, true);
        assert!(out.contains("nonisolated struct $s1A1BfMf_15PreviewRegistryfMu_: DeveloperToolsSupport.PreviewRegistry {"));
        assert!(out.contains("        \"A/B.swift\"\n"));
        assert!(out.contains("        DeveloperToolsSupport.Preview {\n"));
        assert!(out.contains("return __b_buildView {\n    ContentView()\n}"));
    }

    #[test]
    fn uikit_previews_return_their_body() {
        let call =
            parse_preview("#Preview(\"VC\") {\n    let vc = ViewController()\n    return vc\n}")
                .unwrap();
        let out = expansion("$s1A1BfMf_", "A/B.swift", 27, 1, &call, false);
        assert!(!out.contains("__b_buildView"));
        assert!(out.contains("DeveloperToolsSupport.Preview(\"VC\") {\n    let vc = ViewController()\n    return vc\n\n        }"));
    }

    #[test]
    fn speaks_the_plugin_protocol() {
        let mut input = Vec::new();
        for m in [
            json!({"getCapability": {"capability": {"protocolVersion": 8}}}),
            json!({"expandFreestandingMacro": {
                "macro": {"moduleName": "BananePreviewMacros", "typeName": "PreviewMacro", "name": "Preview"},
                "macroRole": "declaration",
                "discriminator": "$s1D",
                "syntax": {"kind": "declaration", "source": "#Preview { V() }",
                           "location": {"fileID": "M/F.swift", "fileName": "/x/F.swift", "offset": 0, "line": 3, "column": 1}},
            }}),
        ] {
            let body = serde_json::to_vec(&m).unwrap();
            input.extend((body.len() as u64).to_le_bytes());
            input.extend(body);
        }
        let mut r = &input[..];
        let mut replies = Vec::new();
        while let Some(m) = read_message(&mut r).unwrap() {
            replies.push(handle(&m));
        }
        assert_eq!(
            replies[0]["getCapabilityResult"]["capability"]["protocolVersion"],
            7
        );
        let src = replies[1]["expandMacroResult"]["expandedSource"]
            .as_str()
            .unwrap();
        assert!(src.contains("static var line: Int {\n        3\n    }"));
    }
}
