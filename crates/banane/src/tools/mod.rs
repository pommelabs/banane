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

pub fn lookup(name: &str) -> Option<ToolMain> {
    TOOLS.iter().find(|(n, _)| *n == name).map(|(_, f)| *f)
}
