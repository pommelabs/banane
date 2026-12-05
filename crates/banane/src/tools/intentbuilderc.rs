//! `intentbuilderc`, Xcode's tool for SiriKit intent definition files
//! (`.intentdefinition`, a property list of custom intents, enums and
//! types). Swift Build runs it twice for each file:
//!
//! - `intentbuilderc compile -input F -output DIR/ -classPrefix P` puts
//!   the definition in the product's resources, where the system reads it.
//! - `intentbuilderc generate -input F -output DIR -classPrefix P
//!   -language Swift -swiftVersion V -visibility public|private|project
//!   [-moduleName M] [-dryRun]` writes the intent classes the app's code
//!   uses. With `-dryRun` it only prints the files it would write, one per
//!   line, which is how Swift Build learns them while planning.
//!
//! The generated Swift follows the classes Apple documents for custom
//! intents (developer.apple.com/documentation/sirikit/adding-user-interactivity-with-siri-shortcuts-and-the-shortcuts-app):
//! for each intent an `INIntent` subclass with `@NSManaged` parameters, its
//! `Handling` protocol and its `INIntentResponse` subclass with a response
//! code enum; for each enum an `@objc` Int enum and its
//! `INEnumResolutionResult` subclass; for each custom type an `INObject`
//! subclass. Objective-C generation and some parameter types are not
//! supported yet and are reported as errors.

use anyhow::{anyhow, bail, Context, Result};
use plist::{Dictionary, Value};
use std::path::{Path, PathBuf};

pub fn main(args: Vec<String>) -> Result<u8> {
    let rest = &args[1..];
    let (cmd, opts) = match rest.split_first() {
        Some((c, o)) => (c.as_str(), Options::parse(o)?),
        None => bail!("intentbuilderc: expected `compile` or `generate`"),
    };
    match cmd {
        "compile" => compile(&opts),
        "generate" => generate(&opts),
        other => bail!("intentbuilderc: banane supports `compile` and `generate` (got {other})"),
    }
}

#[derive(Default, Debug)]
struct Options {
    input: PathBuf,
    output: PathBuf,
    class_prefix: String,
    language: String,
    visibility: String,
    dry_run: bool,
}

impl Options {
    fn parse(args: &[String]) -> Result<Options> {
        let mut o = Options::default();
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            let value = || -> Result<String> {
                args.get(i + 1)
                    .cloned()
                    .ok_or_else(|| anyhow!("intentbuilderc: {a} needs a value"))
            };
            match a {
                "-input" => o.input = value()?.into(),
                "-output" => o.output = value()?.into(),
                "-classPrefix" => o.class_prefix = value()?,
                "-language" => o.language = value()?,
                "-visibility" => o.visibility = value()?,
                "-swiftVersion" | "-moduleName" => {
                    value()?;
                }
                "-dryRun" => {
                    o.dry_run = true;
                    i += 1;
                    continue;
                }
                // Unknown flags without values (diagnostic options and the like).
                _ => {
                    i += 1;
                    continue;
                }
            }
            i += 2;
        }
        if o.input.as_os_str().is_empty() || o.output.as_os_str().is_empty() {
            bail!("intentbuilderc: -input and -output are required");
        }
        Ok(o)
    }
}

fn read(input: &Path) -> Result<Dictionary> {
    let v = Value::from_file(input).with_context(|| format!("reading {}", input.display()))?;
    v.into_dictionary()
        .ok_or_else(|| anyhow!("{}: not an intent definition", input.display()))
}

/// Copies the definition into the product's resources, as a binary
/// property list.
fn compile(o: &Options) -> Result<u8> {
    let def = read(&o.input)?;
    std::fs::create_dir_all(&o.output)?;
    let name = o
        .input
        .file_name()
        .ok_or_else(|| anyhow!("{}: no file name", o.input.display()))?;
    let out = o.output.join(name);
    Value::Dictionary(def)
        .to_file_binary(&out)
        .with_context(|| format!("writing {}", out.display()))?;
    Ok(0)
}

fn generate(o: &Options) -> Result<u8> {
    if !o.language.is_empty() && o.language != "Swift" {
        eprintln!(
            "{}: error: generating {} intent classes is not supported by banane yet",
            o.input.display(),
            o.language
        );
        return Ok(1);
    }
    let def = read(&o.input)?;
    let files = match swift_files(&def, o) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{}: error: {e:#}", o.input.display());
            return Ok(1);
        }
    };
    if o.dry_run {
        for (name, _) in &files {
            println!("{}", o.output.join(name).display());
        }
        return Ok(0);
    }
    std::fs::create_dir_all(&o.output)?;
    for (name, text) in files {
        let path = o.output.join(&name);
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(0)
}

fn str_of<'a>(d: &'a Dictionary, key: &str) -> &'a str {
    d.get(key).and_then(Value::as_string).unwrap_or("")
}

fn bool_of(d: &Dictionary, key: &str) -> bool {
    d.get(key).and_then(Value::as_boolean).unwrap_or(false)
}

fn dicts<'a>(d: &'a Dictionary, key: &str) -> Vec<&'a Dictionary> {
    d.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_dictionary).collect())
        .unwrap_or_default()
}

const HEADER: &str = "//\n// This file was generated by banane's intentbuilderc from an intent\n// definition. Do not edit it.\n//\n\nimport Foundation\nimport Intents\n\n";

const AVAILABILITY: &str =
    "@available(iOS 12.0, macOS 11.0, watchOS 5.0, *) @available(tvOS, unavailable)";

/// INEnumResolutionResult and INObject, which custom enums and types use,
/// are from iOS 13.
const AVAILABILITY_13: &str =
    "@available(iOS 13.0, macOS 11.0, watchOS 6.0, *) @available(tvOS, unavailable)";

/// The Swift files for a definition: (file name, contents).
fn swift_files(def: &Dictionary, o: &Options) -> Result<Vec<(String, String)>> {
    let access = if o.visibility == "public" {
        "public "
    } else {
        ""
    };
    let prefix = &o.class_prefix;
    let mut files = Vec::new();
    let enums: Vec<String> = dicts(def, "INEnums")
        .iter()
        .map(|e| str_of(e, "INEnumName").to_string())
        .collect();
    let types: Vec<String> = dicts(def, "INTypes")
        .iter()
        .map(|t| str_of(t, "INTypeName").to_string())
        .collect();
    for e in dicts(def, "INEnums") {
        let name = format!("{prefix}{}", str_of(e, "INEnumName"));
        files.push((format!("{name}.swift"), swift_enum(e, &name, access)));
    }
    for t in dicts(def, "INTypes") {
        let name = format!("{prefix}{}", str_of(t, "INTypeName"));
        let props = dicts(t, "INTypeProperties")
            .into_iter()
            .map(|p| {
                let ty = swift_type(
                    p,
                    "INTypePropertyType",
                    "INTypePropertyEnumType",
                    "INTypePropertyObjectType",
                    "INTypePropertySupportsMultipleValues",
                    prefix,
                    &enums,
                    &types,
                )?;
                Ok((str_of(p, "INTypePropertyName").to_string(), ty))
            })
            .collect::<Result<Vec<_>>>()
            .with_context(|| format!("type {name}"))?;
        let mut s = String::from(HEADER);
        s += &format!("{AVAILABILITY_13}\n@objc({name})\n{access}class {name}: INObject {{\n");
        for (p, ty) in props {
            s += &format!("\n    @NSManaged {access}var {p}: {ty}\n");
        }
        s += "\n}\n";
        files.push((format!("{name}.swift"), s));
    }
    for intent in dicts(def, "INIntents") {
        if str_of(intent, "INIntentType") != "Custom" {
            continue;
        }
        let base = format!("{prefix}{}", str_of(intent, "INIntentName"));
        let s = swift_intent(intent, &base, access, prefix, &enums, &types)
            .with_context(|| format!("intent {base}Intent"))?;
        files.push((format!("{base}Intent.swift"), s));
    }
    Ok(files)
}

/// The Swift type of a parameter or property.
#[allow(clippy::too_many_arguments)]
fn swift_type(
    p: &Dictionary,
    type_key: &str,
    enum_key: &str,
    object_key: &str,
    multiple_key: &str,
    prefix: &str,
    enums: &[String],
    types: &[String],
) -> Result<String> {
    let enum_type = str_of(p, enum_key);
    if !enum_type.is_empty() && enums.iter().any(|e| e == enum_type) {
        // A single enum value is a plain Int-backed enum; a list of them
        // is an array of NSNumbers, as with Xcode.
        return Ok(if bool_of(p, multiple_key) {
            "[NSNumber]?".to_string()
        } else {
            format!("{prefix}{enum_type}")
        });
    }
    let base = match str_of(p, type_key) {
        "String" => "String".to_string(),
        "Integer" | "Boolean" | "Decimal" | "Duration" => "NSNumber".to_string(),
        "URL" => "URL".to_string(),
        "DateComponents" => "DateComponents".to_string(),
        "Object" => {
            let t = str_of(p, object_key);
            if !types.iter().any(|x| x == t) {
                bail!("custom type {t} is not in the definition");
            }
            format!("{prefix}{t}")
        }
        "Person" => "INPerson".to_string(),
        "File" => "INFile".to_string(),
        other => bail!("parameters of type {other} are not supported by banane yet"),
    };
    Ok(if bool_of(p, multiple_key) {
        format!("[{base}]?")
    } else {
        format!("{base}?")
    })
}

fn swift_enum(e: &Dictionary, name: &str, access: &str) -> String {
    let mut s = String::from(HEADER);
    s += &format!("{AVAILABILITY}\n@objc {access}enum {name}: Int {{\n");
    for (i, v) in dicts(e, "INEnumValues").iter().enumerate() {
        let index = v
            .get("INEnumValueIndex")
            .and_then(Value::as_signed_integer)
            .unwrap_or(i as i64);
        s += &format!("    case `{}` = {index}\n", str_of(v, "INEnumValueName"));
    }
    s += "}\n\n";
    s += &format!(
        "{AVAILABILITY_13}\n@objc({name}ResolutionResult)\n{access}class {name}ResolutionResult: INEnumResolutionResult {{\n\n    \
         /// The parameter was resolved to `resolvedValue`.\n    \
         @objc(successWithResolved{name}:)\n    \
         {access}class func success(with resolvedValue: {name}) -> Self {{\n        \
         return __success(withResolvedValue: resolvedValue.rawValue)\n    }}\n\n    \
         /// The user must confirm `valueToConfirm`.\n    \
         @objc(confirmationRequiredWith{name}ToConfirm:)\n    \
         {access}class func confirmationRequired(with valueToConfirm: {name}) -> Self {{\n        \
         return __confirmationRequiredWithValue(toConfirm: valueToConfirm.rawValue)\n    }}\n}}\n"
    );
    s
}

const STANDARD_CODES: &[&str] = &[
    "unspecified",
    "ready",
    "continueInApp",
    "inProgress",
    "success",
    "failure",
    "failureRequiringAppLaunch",
];

fn swift_intent(
    intent: &Dictionary,
    base: &str,
    access: &str,
    prefix: &str,
    enums: &[String],
    types: &[String],
) -> Result<String> {
    let class = format!("{base}Intent");
    let name = str_of(intent, "INIntentName");
    let mut s = String::from(HEADER);
    s += &format!("{AVAILABILITY}\n@objc({class})\n{access}class {class}: INIntent {{\n");
    for p in dicts(intent, "INIntentParameters") {
        let ty = swift_type(
            p,
            "INIntentParameterType",
            "INIntentParameterEnumType",
            "INIntentParameterObjectType",
            "INIntentParameterSupportsMultipleValues",
            prefix,
            enums,
            types,
        )?;
        s += &format!(
            "\n    @NSManaged {access}var {}: {ty}\n",
            str_of(p, "INIntentParameterName")
        );
    }
    s += "\n}\n\n";

    // The handling protocol. Its resolve methods are left out: they take
    // INIntents' typed resolution results, which cerise doesn't have yet.
    s += &format!(
        "/// The protocol an intent handler adopts to handle {class}.\n\
         {AVAILABILITY}\n@objc({class}Handling)\n\
         {access}protocol {class}Handling: NSObjectProtocol {{\n\n    \
         @objc(handle{name}:completion:)\n    \
         func handle(intent: {class}, completion: @escaping ({class}Response) -> Swift.Void)\n\n    \
         @objc(confirm{name}:completion:)\n    \
         optional func confirm(intent: {class}, completion: @escaping ({class}Response) -> Swift.Void)\n}}\n\n"
    );

    // The response code enum: the standard codes, then the definition's own.
    s += &format!("{AVAILABILITY}\n@objc {access}enum {class}ResponseCode: Int {{\n");
    for (i, c) in STANDARD_CODES.iter().enumerate() {
        s += &format!("    case `{c}` = {i}\n");
    }
    let response = intent
        .get("INIntentResponse")
        .and_then(Value::as_dictionary);
    let mut custom = 100;
    if let Some(r) = response {
        for c in dicts(r, "INIntentResponseCodes") {
            let code = str_of(c, "INIntentResponseCodeName");
            if !STANDARD_CODES.contains(&code) {
                s += &format!("    case `{code}` = {custom}\n");
                custom += 1;
            }
        }
    }
    s += "}\n\n";

    s += &format!(
        "{AVAILABILITY}\n@objc({class}Response)\n{access}class {class}Response: INIntentResponse {{\n\n    \
         @objc {access}fileprivate(set) var code: {class}ResponseCode = .unspecified\n\n    \
         @objc(initWithCode:userActivity:)\n    \
         {access}convenience init(code: {class}ResponseCode, userActivity: NSUserActivity?) {{\n        \
         self.init()\n        self.code = code\n        self.userActivity = userActivity\n    }}\n}}\n"
    );
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition() -> Dictionary {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>INEnums</key><array><dict>
  <key>INEnumName</key><string>QuickActionType</string>
  <key>INEnumValues</key><array>
    <dict><key>INEnumValueName</key><string>unknown</string></dict>
    <dict><key>INEnumValueIndex</key><integer>1</integer><key>INEnumValueName</key><string>search</string></dict>
  </array>
</dict></array>
<key>INIntents</key><array><dict>
  <key>INIntentName</key><string>QuickAction</string>
  <key>INIntentType</key><string>Custom</string>
  <key>INIntentParameters</key><array><dict>
    <key>INIntentParameterName</key><string>actionType</string>
    <key>INIntentParameterType</key><string>Integer</string>
    <key>INIntentParameterEnumType</key><string>QuickActionType</string>
  </dict><dict>
    <key>INIntentParameterName</key><string>query</string>
    <key>INIntentParameterType</key><string>String</string>
  </dict></array>
  <key>INIntentResponse</key><dict><key>INIntentResponseCodes</key><array>
    <dict><key>INIntentResponseCodeName</key><string>success</string></dict>
    <dict><key>INIntentResponseCodeName</key><string>tooMany</string></dict>
  </array></dict>
</dict></array>
<key>INTypes</key><array/>
</dict></plist>"#;
        Value::from_reader_xml(xml.as_bytes())
            .unwrap()
            .into_dictionary()
            .unwrap()
    }

    #[test]
    fn generates_swift_for_intents_and_enums() {
        let o = Options {
            visibility: "public".into(),
            ..Default::default()
        };
        let files = swift_files(&definition(), &o).unwrap();
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["QuickActionType.swift", "QuickActionIntent.swift"]);
        let e = &files[0].1;
        assert!(e.contains("@objc public enum QuickActionType: Int"));
        assert!(e.contains("case `search` = 1"));
        assert!(e.contains("class QuickActionTypeResolutionResult: INEnumResolutionResult"));
        let i = &files[1].1;
        assert!(i.contains("public class QuickActionIntent: INIntent"));
        assert!(i.contains("@NSManaged public var actionType: QuickActionType"));
        assert!(i.contains("@NSManaged public var query: String?"));
        assert!(i.contains("case `tooMany` = 100"));
        assert!(i.contains("@objc(handleQuickAction:completion:)"));
    }

    #[test]
    fn project_visibility_is_internal() {
        let o = Options {
            visibility: "project".into(),
            ..Default::default()
        };
        let files = swift_files(&definition(), &o).unwrap();
        assert!(files[1].1.contains("\nclass QuickActionIntent: INIntent"));
    }

    #[test]
    fn parses_swift_builds_command_line() {
        let args: Vec<String> = [
            "-input",
            "a.intentdefinition",
            "-output",
            "/out",
            "-classPrefix",
            "",
            "-language",
            "Swift",
            "-swiftVersion",
            "5",
            "-visibility",
            "public",
            "-dryRun",
            "-moduleName",
            "M",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let o = Options::parse(&args).unwrap();
        assert!(o.dry_run);
        assert_eq!(o.output, PathBuf::from("/out"));
        assert_eq!(o.language, "Swift");
        assert_eq!(o.visibility, "public");
    }
}
