//! `xcode-select`: report the developer directory.

use crate::env;
use anyhow::Result;

pub fn main(args: Vec<String>) -> Result<u8> {
    match args.get(1).map(String::as_str) {
        Some("-p") | Some("--print-path") => {
            println!("{}", env::developer_dir().display());
            Ok(0)
        }
        Some("-v") | Some("--version") => {
            println!(
                "xcode-select version 2409 (banane {}).",
                env!("CARGO_PKG_VERSION")
            );
            Ok(0)
        }
        Some("-s") | Some("--switch") | Some("-r") | Some("--reset") | Some("--install") => {
            eprintln!("xcode-select: banane does not switch developer directories. Set DEVELOPER_DIR, or use `banane sdk` and `banane toolchain`.");
            Ok(1)
        }
        _ => {
            println!("Usage: xcode-select [options]\n\n  -p, --print-path    print the path of the active developer directory\n  -v, --version       print the xcode-select version");
            Ok(0)
        }
    }
}
