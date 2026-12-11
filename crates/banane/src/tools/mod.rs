//! The individual tools. Each takes its full argv (argv[0] included) and
//! returns a process exit code.

pub mod actool;
pub mod app_intents_macros;
pub mod banane;
pub mod cctools;
pub mod cmd;
pub mod codesign;
pub mod command;
pub mod copypng;
pub mod derq;
pub mod ditto;
pub mod embedded_binary;
pub mod genstrings;
pub mod ibtool;
pub mod intentbuilderc;
pub mod ld;
pub mod libtool;
pub mod metal;
pub mod momc;
pub mod plistbuddy;
pub mod plutil;
pub mod posix;
pub mod predicate_macros;
pub mod preview_macros;
pub mod provisioning_inputs;
pub mod security;
pub mod sh;
pub mod tapi;
pub mod tar;
pub mod xcframework;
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
    ("PlistBuddy", plistbuddy::main),
    ("codesign", codesign::main),
    ("security", security::main),
    ("actool", actool::main),
    ("ibtool", ibtool::main),
    ("otool", cctools::main),
    ("nm", cctools::main),
    ("strip", cctools::main),
    ("size", cctools::main),
    ("install_name_tool", cctools::main),
    ("lipo", cctools::main),
    ("command", command::main),
    ("ditto", ditto::main),
    ("genstrings", genstrings::main),
    ("copypng", copypng::main),
    ("momc", momc::main),
    ("metal", metal::main),
    ("metallib", metal::metallib_main),
    ("embeddedBinaryValidationUtility", embedded_binary::main),
    ("tapi", tapi::main),
    ("intentbuilderc", intentbuilderc::main),
];

/// Tools installed on PATH only on Windows, where the system's own don't
/// do what macOS's do.
pub const WINDOWS_TOOLS: &[(&str, ToolMain)] = &[("tar", tar::main)];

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
        // Swift Build looks for the key under the name it ran the tool by,
        // which on Windows ends in .exe.
        if cfg!(windows) {
            top.insert(
                format!("com.apple.{tool}.exe.version"),
                details.clone().into(),
            );
        }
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

/// Tools only Swift Build runs, from banane's developer directory. They
/// are not installed on PATH, where they would shadow the real ones.
pub const INTERNAL_TOOLS: &[(&str, ToolMain)] = &[
    ("libtool", libtool::main),
    ("ld64.lld", ld::main),
    ("cmd", cmd::main),
    // Swift Build runs script phases as `/bin/sh -c`; see tools/sh.rs.
    ("sh", sh::main),
    // React Native's tooling runs /bin/cp and /usr/bin/rsync; see posix.rs.
    ("cp", posix::cp),
    ("rsync", posix::rsync),
    ("banane-preview-macros", preview_macros::main),
    // Swift Build asks it for signing identities and profiles.
    ("banane-provisioning-inputs", provisioning_inputs::main),
    // Swift Build makes DER entitlements with it.
    ("derq", derq::main),
    // What `xcrun --find clang` reports; see xcrun::clang_main.
    ("clang", xcrun::clang_main),
    ("clang++", xcrun::clang_main),
];

pub fn lookup(name: &str) -> Option<ToolMain> {
    TOOLS
        .iter()
        .chain(INTERNAL_TOOLS)
        .chain(WINDOWS_TOOLS)
        .find(|(n, _)| *n == name)
        .map(|(_, f)| *f)
}

/// A dependency-info file, in ld64's binary format: records of one opcode
/// byte and a NUL-terminated string. 0x00 is the tool version, 0x10 an input
/// and 0x40 an output. Xcode and Swift Build read it for incremental builds,
/// and reject an empty file.
pub(crate) fn dependency_info(
    version: &str,
    inputs: &[std::path::PathBuf],
    outputs: &[std::path::PathBuf],
) -> Vec<u8> {
    let mut d = Vec::new();
    let mut record = |op: u8, s: &str| {
        d.push(op);
        d.extend_from_slice(s.as_bytes());
        d.push(0);
    };
    record(0x00, version);
    for i in inputs {
        record(0x10, &i.to_string_lossy());
    }
    for o in outputs {
        record(0x40, &o.to_string_lossy());
    }
    d
}

/// A child's exit status as ours. A Windows crash (an NTSTATUS such as
/// 0xC000001D) or a Unix signal is a failure, not the low byte of the code.
pub fn exit_code(status: std::process::ExitStatus) -> u8 {
    match status.code() {
        Some(c) if (0..=255).contains(&c) => c as u8,
        _ => 1,
    }
}
