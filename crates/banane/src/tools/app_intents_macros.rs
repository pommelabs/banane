//! App Intents' schema and union value macros, for `banane-preview-macros`:
//! `@AppEntity(schema:)`, `@AppIntent(schema:)`, `@AppEnum(schema:)` and
//! `@UnionValue`, which cerise's AppIntents declares with
//! `#externalMacro(module: "BananePreviewMacros", type: "AppEntityMacro")`
//! and so on.
//!
//! Xcode expands these with a plugin of its own, which banane doesn't have.
//! These expansions are written from Apple's documentation of the macros:
//! they add the conformances each macro lists, as cerise declares them, and
//! cerise's AppIntents gives those protocols default implementations for
//! what a schema type leaves out (a title, a type display representation).
//! `@AppIntent(schema:)` also makes the intent's stored properties
//! parameters (`@Parameter`), so that the intent has the `init()` that
//! `AppIntent` requires, and `@AppEntity(schema:)` wraps an entity's
//! plain stored properties in cerise's `_AppSchemaEntityProperty`, so that
//! its initializer can set them in any order. `@UnionValue` adds a `Cases`
//! enum, one case per case of the union, and the members
//! `_IntentValueRepresentable` needs.

use anyhow::{bail, Context, Result};
use serde_json::Value;

use super::preview_macros::{matching, skip_string, skip_trivia, starts_string};

/// The macro types this module expands.
pub const MACROS: &[&str] = &[
    "AppEntityMacro",
    "AppIntentMacro",
    "AppEnumMacro",
    "UnionValueMacro",
];

/// Expands one role of one of `MACROS`.
pub fn expand(m: &Value) -> Result<String> {
    let type_name = m["macro"]["typeName"].as_str().unwrap_or("");
    let role = m["macroRole"].as_str().unwrap_or("");
    let decl = m["declSyntax"]["source"].as_str().unwrap_or("");
    match (type_name, role) {
        // An entity's plain stored properties get cerise's
        // `_AppSchemaEntityProperty` storage, which starts without a value,
        // so its initializer can set them in any order (VLC's SongEntity
        // sets its `@Property(indexingKey:)` ones before its plain ones).
        ("AppEntityMacro", "memberAttribute") => Ok(if is_plain_stored_var(decl) {
            "@AppIntents._AppSchemaEntityProperty".to_string()
        } else {
            String::new()
        }),
        ("AppIntentMacro", "memberAttribute") => Ok(if is_plain_stored_var(decl) {
            "@AppIntents.IntentParameter".to_string()
        } else {
            String::new()
        }),
        (_, "extension") => {
            let extended = m["extendedTypeSyntax"]["source"]
                .as_str()
                .unwrap_or("")
                .trim();
            let listed = m["conformanceListSyntax"]["source"].as_str().unwrap_or("");
            let wanted: &[&str] = match type_name {
                "AppEntityMacro" => &["AppEntity", "AssistantSchemaEntity"],
                "AppIntentMacro" => &["AppIntent", "AssistantSchemaIntent"],
                "AppEnumMacro" => &["AppEnum", "AssistantSchemaEnum"],
                "UnionValueMacro" => &["_IntentValueRepresentable", "AppUnionValue"],
                _ => bail!("unknown macro {type_name}"),
            };
            let conformances = conformances(listed, wanted);
            let members = if type_name == "UnionValueMacro" {
                union_members(decl, extended)?
            } else {
                String::new()
            };
            if conformances.is_empty() && members.is_empty() {
                return Ok(String::new());
            }
            let list = if conformances.is_empty() {
                String::new()
            } else {
                format!(": {}", conformances.join(", "))
            };
            Ok(format!("extension {extended}{list} {{\n{members}}}"))
        }
        _ => bail!("{type_name} doesn't have a {role} role"),
    }
}

/// The protocols in the compiler's list (those the type doesn't conform to
/// yet) that the macro adds, qualified with their module. A macro's
/// declaration may list more than these, for schemas cerise doesn't have.
///
/// The compiler sends the list as a placeholder declaration,
/// `struct Placeholder: AppEntity, AssistantSchemaEntity {}`.
fn conformances(listed: &str, wanted: &[&str]) -> Vec<String> {
    let listed = match listed.split_once(':') {
        Some((_, rest)) => rest.split('{').next().unwrap_or(rest),
        None => listed,
    };
    listed
        .split(',')
        .map(|p| p.trim())
        .filter(|p| {
            let name = p.rsplit('.').next().unwrap_or(p);
            wanted.contains(&name)
        })
        .map(|p| {
            if p.contains('.') {
                p.to_string()
            } else {
                format!("AppIntents.{p}")
            }
        })
        .collect()
}

/// The words before the declaration's keyword (`struct`, `enum`, `var`,
/// ...), and where its keyword is: attributes are skipped.
fn leading_words(source: &str) -> Result<(Vec<&str>, usize)> {
    let b = source.as_bytes();
    let mut words = Vec::new();
    let mut i = 0;
    loop {
        i = skip_trivia(b, i);
        if i >= b.len() {
            bail!("expected a declaration");
        }
        if b[i] == b'@' {
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'.') {
                i += 1;
            }
            let j = skip_trivia(b, i);
            if b.get(j) == Some(&b'(') {
                i = matching(b, j)? + 1;
            }
            words.push("@");
            continue;
        }
        let start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
            i += 1;
        }
        if start == i {
            bail!("expected a declaration");
        }
        let word = &source[start..i];
        match word {
            "struct" | "enum" | "class" | "actor" | "var" | "let" | "func" | "init"
            | "subscript" | "case" | "typealias" | "associatedtype" | "extension" | "protocol"
            | "deinit" | "macro" => return Ok((words, start)),
            _ => {}
        }
        words.push(word);
        let j = skip_trivia(b, i);
        if b.get(j) == Some(&b'(') {
            // `private(set)` and the like.
            i = matching(b, j)? + 1;
        }
    }
}

/// Whether a member of an `@AppIntent(schema:)` or `@AppEntity(schema:)`
/// struct becomes one of its parameters or properties: a stored instance
/// `var` without attributes of its own, without an initial value and
/// without accessors or observers.
fn is_plain_stored_var(source: &str) -> bool {
    let Ok((words, keyword)) = leading_words(source) else {
        return false;
    };
    if !source[keyword..].starts_with("var")
        || words
            .iter()
            .any(|w| matches!(*w, "@" | "static" | "class" | "lazy" | "override"))
    {
        return false;
    }
    // A single binding with a type and nothing after it.
    let b = source.as_bytes();
    let mut i = keyword + 3;
    let mut depth = 0i32;
    let mut has_type = false;
    while i < b.len() {
        match b[i] {
            b'"' | b'#' if starts_string(b, i) => {
                let Ok(j) = skip_string(b, i) else {
                    return false;
                };
                i = j;
                continue;
            }
            b'(' | b'[' | b'<' => depth += 1,
            b')' | b']' => depth -= 1,
            b'>' if b[i - 1] != b'-' => depth -= 1,
            b':' if depth == 0 => has_type = true,
            b'=' | b'{' | b',' if depth == 0 => return false,
            b'/' if b[i..].starts_with(b"//") || b[i..].starts_with(b"/*") => {
                i = skip_trivia(b, i);
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    has_type
}

/// One case of a union value: its name as written (backticks kept) and the
/// type of its value.
#[derive(Debug, PartialEq)]
struct UnionCase {
    name: String,
    ty: String,
}

/// The members `@UnionValue` adds to an enum.
fn union_members(decl: &str, extended: &str) -> Result<String> {
    let (words, _) = leading_words(decl)?;
    // The members must be as visible as the enum, to witness its
    // conformances.
    let access = if words.iter().any(|w| matches!(*w, "public" | "open")) {
        "public "
    } else if words.contains(&"package") {
        "package "
    } else {
        ""
    };
    let cases = union_cases(decl)?;
    if cases.is_empty() {
        bail!("a @UnionValue enum needs cases");
    }
    let mut s = String::new();
    s.push_str(&format!(
        "    {access}enum Cases: String, AppIntents.AppUnionValueCasesProviding {{\n"
    ));
    for c in &cases {
        s.push_str(&format!("        case {}\n", c.name));
    }
    s.push_str(&format!(
        "        {access}typealias UnionValue = {extended}\n    }}\n"
    ));
    let types: Vec<String> = cases.iter().map(|c| format!("{}.self", c.ty)).collect();
    s.push_str(&format!(
        "    {access}static var allIntentValueTypes: [any AppIntents._IntentValue.Type] {{\n        [{}]\n    }}\n",
        types.join(", ")
    ));
    s.push_str(&format!(
        "    {access}var asIntentValue: any AppIntents._IntentValue {{\n        switch self {{\n"
    ));
    for c in &cases {
        s.push_str(&format!(
            "        case .{}(let value):\n            return value\n",
            c.name
        ));
    }
    s.push_str("        }\n    }\n");
    Ok(s)
}

/// The cases of an enum declaration, each with the type of its one value.
fn union_cases(decl: &str) -> Result<Vec<UnionCase>> {
    let b = decl.as_bytes();
    let (_, keyword) = leading_words(decl)?;
    // The body is the first top-level `{` after the keyword.
    let mut i = keyword;
    let open = loop {
        if i >= b.len() {
            bail!("expected the enum's body");
        }
        match b[i] {
            b'{' => break i,
            b'(' | b'[' => i = matching(b, i)? + 1,
            b'/' if b[i..].starts_with(b"//") || b[i..].starts_with(b"/*") => i = skip_trivia(b, i),
            _ => i += 1,
        }
    };
    let close = matching(b, open)?;
    let mut cases = Vec::new();
    let mut i = open + 1;
    while i < close {
        i = skip_trivia(b, i);
        if i >= close {
            break;
        }
        match b[i] {
            b'{' | b'(' | b'[' => {
                i = matching(b, i)? + 1;
                continue;
            }
            b'"' | b'#' if starts_string(b, i) => {
                i = skip_string(b, i)?;
                continue;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {}
            _ => {
                i += 1;
                continue;
            }
        }
        let start = i;
        while i < close && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
            i += 1;
        }
        if &decl[start..i] != "case" {
            continue;
        }
        // `case a(A), b(B)`
        loop {
            i = skip_trivia(b, i);
            let start = i;
            if b.get(i) == Some(&b'`') {
                i += 1;
                while i < close && b[i] != b'`' {
                    i += 1;
                }
                i += 1;
            } else {
                while i < close && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
            }
            let name = decl[start..i].to_string();
            if name.is_empty() {
                bail!("expected a case name");
            }
            i = skip_trivia(b, i);
            if b.get(i) != Some(&b'(') {
                bail!("the case {name} of a @UnionValue enum needs a value");
            }
            let end = matching(b, i)?;
            let ty = payload_type(&decl[i + 1..end])
                .with_context(|| format!("the value of the case {name}"))?;
            cases.push(UnionCase { name, ty });
            i = skip_trivia(b, end + 1);
            if b.get(i) == Some(&b',') {
                i += 1;
                continue;
            }
            break;
        }
    }
    Ok(cases)
}

/// The type in a case's parentheses: `Song`, or `song: Song`.
fn payload_type(payload: &str) -> Result<String> {
    let b = payload.as_bytes();
    let mut depth = 0i32;
    let mut colon = None;
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'(' | b'[' | b'<' => depth += 1,
            b')' | b']' => depth -= 1,
            b'>' if i == 0 || b[i - 1] != b'-' => depth -= 1,
            b',' if depth == 0 => bail!("a union value's case holds one value"),
            b':' if depth == 0 && colon.is_none() => colon = Some(i),
            _ => {}
        }
    }
    let ty = match colon {
        // A label, unless the colon is a dictionary's (inside brackets,
        // so not at depth 0).
        Some(c) => &payload[c + 1..],
        None => payload,
    };
    let ty = ty.split('=').next().unwrap_or(ty).trim();
    if ty.is_empty() {
        bail!("expected a type");
    }
    Ok(ty.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_parameters() {
        assert!(is_plain_stored_var("var audioEntity: AudioItem"));
        assert!(is_plain_stored_var(
            "    var playbackAttributes: Set<PlaybackAttributes>"
        ));
        assert!(is_plain_stored_var(
            "var queueLocation: QueueInsertionLocation? // where"
        ));
        assert!(is_plain_stored_var("public var target: [String: Int]"));
        assert!(!is_plain_stored_var("@Parameter var target: AudioItem"));
        assert!(!is_plain_stored_var(
            "static var title: LocalizedStringResource = \"Play\""
        ));
        assert!(!is_plain_stored_var("var count: Int = 0"));
        assert!(!is_plain_stored_var("let id: Int"));
        assert!(!is_plain_stored_var("var name: String { \"a\" }"));
        assert!(!is_plain_stored_var(
            "func perform() async throws -> some IntentResult { .result() }"
        ));
        assert!(!is_plain_stored_var("var a: Int, b: Int"));
    }

    #[test]
    fn conformance_lists() {
        assert_eq!(
            conformances(
                "AppIntents.AppIntent, AppIntents.AssistantSchemaIntent, AppIntents.OpenIntent",
                &["AppIntent", "AssistantSchemaIntent"]
            ),
            ["AppIntents.AppIntent", "AppIntents.AssistantSchemaIntent"]
        );
        assert_eq!(
            conformances(
                "struct Placeholder: AssistantSchemaEntity {}",
                &["AppEntity", "AssistantSchemaEntity"]
            ),
            ["AppIntents.AssistantSchemaEntity"]
        );
    }

    #[test]
    fn union_value_cases() {
        let decl =
            "@available(iOS 27, *)\n@UnionValue\nenum AudioItem {\n    case song(SongEntity)\n    \
                    case album(AlbumEntity) // one\n    case a(x: [Int]), `repeat`(String)\n    \
                    var id: Int { switch self { case .song: 1 default: 2 } }\n}";
        let cases = union_cases(decl).unwrap();
        let names: Vec<_> = cases
            .iter()
            .map(|c| (c.name.as_str(), c.ty.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("song", "SongEntity"),
                ("album", "AlbumEntity"),
                ("a", "[Int]"),
                ("`repeat`", "String"),
            ]
        );
        let members =
            union_members("public enum Owner { case person(IntentPerson) }", "Owner").unwrap();
        assert!(
            members.contains("public enum Cases: String, AppIntents.AppUnionValueCasesProviding")
        );
        assert!(members.contains("[IntentPerson.self]"));
        assert!(members.contains("case .person(let value):"));
    }
}
