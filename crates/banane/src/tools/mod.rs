//! The individual tools. Each takes its full argv (argv[0] included) and
//! returns a process exit code.

pub mod actool;
pub mod banane;
pub mod codesign;
pub mod ibtool;
pub mod plutil;
pub mod xcode_select;
pub mod xcodebuild;
pub mod xcrun;

pub type ToolMain = fn(Vec<String>) -> anyhow::Result<u8>;

/// Tools banane provides, by the name they are invoked as.
pub const TOOLS: &[(&str, ToolMain)] = &[
    ("xcodebuild", xcodebuild::main),
    ("xcrun", xcrun::main),
    ("xcode-select", xcode_select::main),
    ("plutil", plutil::main),
    ("codesign", codesign::main),
    ("actool", actool::main),
    ("ibtool", ibtool::main),
];

/// Whether the command line asks for XML plist output
/// (`--output-format xml1`), as Swift Build does for actool and ibtool.
pub(crate) fn wants_xml(args: &[String]) -> bool {
    args.windows(2)
        .any(|w| w[0] == "--output-format" && w[1] == "xml1")
}

/// Prints `--version` output for actool or ibtool: an XML plist when asked
/// for, else the OpenStep-style text Xcode's tools print by default.
pub(crate) fn print_version(tool: &str, xml: bool) -> anyhow::Result<()> {
    let v = env!("CARGO_PKG_VERSION");
    if xml {
        let mut details = plist::Dictionary::new();
        details.insert("bundle-version".into(), v.into());
        details.insert("short-bundle-version".into(), v.into());
        let mut top = plist::Dictionary::new();
        top.insert(format!("com.apple.{tool}.version"), details.into());
        plist::Value::Dictionary(top).to_writer_xml(std::io::stdout())?;
        println!();
    } else {
        println!(
            "/* com.apple.{tool}.version */\n{{\n    \"bundle-version\" = \"{v}\";\n    \"short-bundle-version\" = \"{v}\";\n}}"
        );
    }
    Ok(())
}

pub fn lookup(name: &str) -> Option<ToolMain> {
    TOOLS.iter().find(|(n, _)| *n == name).map(|(_, f)| *f)
}
