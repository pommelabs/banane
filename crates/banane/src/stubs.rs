//! Stub executables that Xcode keeps in its platforms and copies into app
//! extensions that have no code of their own. An iMessage sticker pack
//! (`com.apple.product-type.app-extension.messages-sticker-pack`) is one:
//! Swift Build copies
//! `<Platform>/Library/Application Support/MessagesApplicationExtensionStub/MessagesApplicationExtensionStub`
//! into the extension as its executable.
//!
//! banane builds its own: a `main` that hands over to Foundation's
//! `NSExtensionMain`, as an extension's executable does. It's built once per
//! platform with the toolchain's clang and linker, into the platform
//! directory banane lays out for Swift Build.

use crate::env::{Sdk, Toolchain};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

const MESSAGES_STUB: &str = "MessagesApplicationExtensionStub";

const MAIN: &str = r#"
extern int NSExtensionMain(int argc, char *argv[]);
int main(int argc, char *argv[]) { return NSExtensionMain(argc, argv); }
"#;

/// The stub's path in `platform` (a `<Name>.platform` directory), building
/// it there if it isn't yet.
pub fn messages_extension_stub(platform: &Path, sdk: &Sdk, tc: &Toolchain) -> Result<PathBuf> {
    let dir = platform
        .join("Library/Application Support")
        .join(MESSAGES_STUB);
    let out = dir.join(MESSAGES_STUB);
    if out.is_file() {
        return Ok(out);
    }
    let simulator = sdk.platform.ends_with("simulator");
    let (platform_name, triple_suffix) = if simulator {
        ("ios-simulator", "-simulator")
    } else {
        ("ios", "")
    };
    let work = dir.join(format!("work-{}", std::process::id()));
    std::fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    let src = work.join("main.c");
    std::fs::write(&src, MAIN)?;
    let obj = work.join("main.o");
    let target = format!("arm64-apple-ios15.0{triple_suffix}");
    let o = Command::new(&tc.clang)
        .args(["-target", &target, "-isysroot"])
        .arg(&sdk.path)
        .args(["-Os", "-c"])
        .arg(&src)
        .arg("-o")
        .arg(&obj)
        .output()
        .with_context(|| format!("running {}", tc.clang.display()))?;
    if !o.status.success() {
        bail!(
            "compiling {MESSAGES_STUB}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
    let exe = work.join(MESSAGES_STUB);
    let o = Command::new(&tc.ld.0)
        .args(&tc.ld.1)
        .args(["-arch", "arm64", "-platform_version", platform_name, "15.0"])
        .arg(&sdk.version)
        .arg("-syslibroot")
        .arg(&sdk.path)
        .args(["-lSystem", "-framework", "Foundation", "-o"])
        .arg(&exe)
        .arg(&obj)
        .output()
        .with_context(|| format!("running {}", tc.ld.0.display()))?;
    if !o.status.success() {
        bail!(
            "linking {MESSAGES_STUB}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
    // Rename into place so concurrent builds never see half a binary.
    std::fs::rename(&exe, &out)?;
    let _ = std::fs::remove_dir_all(&work);
    Ok(out)
}
