//! banane: one program that acts as each of Xcode's command-line tools.
//!
//! The tool to run is chosen from the name the program was started under
//! (`xcodebuild`, `xcrun`, `plutil`, ...). Started as `banane`, the first
//! argument may name a tool (`banane xcodebuild -list`) or a banane command
//! (`banane install-tools`).

mod actool;
mod arch;
mod archive;
mod diag;
mod engine;
mod env;
mod ibtool;
mod legacy_xib;
mod momc;
mod provisioning;
mod rt;
mod sign;
mod spm;
mod stubs;
mod tools;

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().collect();
    let argv0 = args.first().cloned().unwrap_or_default();
    let mut name = tool_name(&argv0);
    if name == "banane" {
        args.remove(0);
        match args.first().map(String::as_str) {
            None | Some("-h") | Some("--help") | Some("help") => {
                print!("{}", tools::banane::HELP);
                return ExitCode::SUCCESS;
            }
            Some(first) => name = first.to_string(),
        }
        if tools::lookup(&name).is_none() {
            return run(tools::banane::main, args);
        }
    }
    match tools::lookup(&name) {
        Some(tool) => run(tool, args),
        None => {
            eprintln!("banane: unknown tool '{name}'. Run `banane help` for the list of tools.");
            ExitCode::from(64)
        }
    }
}

fn run(tool: tools::ToolMain, args: Vec<String>) -> ExitCode {
    let name = args.first().map(|a| tool_name(a)).unwrap_or_default();
    match tool(args) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("{name}: error: {e:#}");
            ExitCode::from(1)
        }
    }
}

/// The tool name from argv[0]: file name without directory or `.exe`
/// (in any case: Windows can start a program as `rsync.EXE`).
fn tool_name(argv0: &str) -> String {
    let file = Path::new(argv0)
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or(argv0);
    match file.len().checked_sub(4) {
        Some(i) if file.is_char_boundary(i) && file[i..].eq_ignore_ascii_case(".exe") => {
            file[..i].to_string()
        }
        _ => file.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tool_name_strips_dirs_and_exe() {
        assert_eq!(super::tool_name("/opt/banane/bin/xcodebuild"), "xcodebuild");
        assert_eq!(super::tool_name("xcrun.exe"), "xcrun");
        assert_eq!(super::tool_name("rsync.EXE"), "rsync");
    }
}
