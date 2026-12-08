//! `xcodebuild -create-xcframework`: bundles static libraries, dynamic
//! libraries or frameworks built for different platforms into one
//! XCFramework, as plugin and SDK authors do before shipping a binary.
//!
//! Each input's platform and architectures come from its Mach-O load
//! commands (`LC_BUILD_VERSION`, or the older `LC_VERSION_MIN_*`), read from
//! thin and universal files and from the members of `ar` archives. The
//! output has Xcode's layout: one `<platform>-<archs>[-<variant>]` directory
//! per input and an Info.plist listing them.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
struct Input {
    /// A `.a`, `.dylib` or `.framework`.
    path: PathBuf,
    /// `-headers DIR` after a `-library`.
    headers: Option<PathBuf>,
    /// `-debug-symbols DIR` after either.
    debug_symbols: Vec<PathBuf>,
}

/// The platform a Mach-O file was built for, as XCFrameworks name it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Platform {
    name: &'static str,
    variant: Option<&'static str>,
}

pub fn main(args: &[String]) -> Result<u8> {
    let mut inputs: Vec<Input> = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let mut value = || -> Result<String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| anyhow!("option {a} requires an argument"))
        };
        match a {
            "-create-xcframework" | "-allow-internal-distribution" => {}
            "-library" | "-framework" => inputs.push(Input {
                path: value()?.into(),
                ..Default::default()
            }),
            "-headers" => {
                let dir = value()?;
                let last = inputs
                    .last_mut()
                    .ok_or_else(|| anyhow!("-headers must follow a -library"))?;
                last.headers = Some(dir.into());
            }
            "-debug-symbols" => {
                let dir = value()?;
                let last = inputs.last_mut().ok_or_else(|| {
                    anyhow!("-debug-symbols must follow a -library or -framework")
                })?;
                last.debug_symbols.push(dir.into());
            }
            "-output" => output = Some(value()?.into()),
            _ => bail!("invalid option '{a}' for -create-xcframework"),
        }
        i += 1;
    }
    let output = output.ok_or_else(|| anyhow!("-create-xcframework requires -output"))?;
    if output.extension().and_then(|e| e.to_str()) != Some("xcframework") {
        bail!(
            "the path does not point to a valid xcframework: {}",
            output.display()
        );
    }
    if inputs.is_empty() {
        bail!("-create-xcframework requires at least one -library or -framework");
    }
    if output.exists() {
        bail!("{} already exists", output.display());
    }
    create(&inputs, &output)?;
    println!(
        "xcframework successfully written out to: {}",
        output.display()
    );
    Ok(0)
}

fn create(inputs: &[Input], output: &Path) -> Result<()> {
    let mut libraries = Vec::new();
    let mut seen = BTreeSet::new();
    std::fs::create_dir_all(output).with_context(|| format!("creating {}", output.display()))?;
    for input in inputs {
        let framework = input.path.extension().and_then(|e| e.to_str()) == Some("framework");
        let binary = if framework {
            let name = input
                .path
                .file_stem()
                .ok_or_else(|| anyhow!("{}: no framework name", input.path.display()))?;
            input.path.join(name)
        } else {
            input.path.clone()
        };
        let data =
            std::fs::read(&binary).with_context(|| format!("reading {}", binary.display()))?;
        let (platform, archs) = identify(&data).with_context(|| {
            format!(
                "{}: reading its platform and architectures",
                binary.display()
            )
        })?;
        let id = library_identifier(&platform, &archs);
        if !seen.insert(id.clone()) {
            bail!("both ios and ios-simulator libraries for the same platform were given: {id} appears twice");
        }
        let dir = output.join(&id);
        let file_name = input
            .path
            .file_name()
            .ok_or_else(|| anyhow!("{}: no file name", input.path.display()))?;
        copy(&input.path, &dir.join(file_name))?;
        let mut lib = plist::Dictionary::new();
        if !framework {
            lib.insert(
                "BinaryPath".into(),
                file_name.to_string_lossy().into_owned().into(),
            );
        } else {
            let name = binary.file_name().unwrap().to_string_lossy().into_owned();
            lib.insert(
                "BinaryPath".into(),
                format!("{}/{name}", file_name.to_string_lossy()).into(),
            );
        }
        if let Some(h) = &input.headers {
            copy(h, &dir.join("Headers"))?;
            lib.insert("HeadersPath".into(), "Headers".into());
        }
        if !input.debug_symbols.is_empty() {
            for d in &input.debug_symbols {
                let name = d
                    .file_name()
                    .ok_or_else(|| anyhow!("{}: no name", d.display()))?;
                let sub = if name.to_string_lossy().ends_with(".dSYM") {
                    "dSYMs"
                } else {
                    "BCSymbolMaps"
                };
                copy(d, &dir.join(sub).join(name))?;
            }
            lib.insert("DebugSymbolsPath".into(), "dSYMs".into());
        }
        lib.insert("LibraryIdentifier".into(), id.into());
        lib.insert(
            "LibraryPath".into(),
            file_name.to_string_lossy().into_owned().into(),
        );
        lib.insert(
            "SupportedArchitectures".into(),
            plist::Value::Array(
                archs
                    .iter()
                    .map(|a| plist::Value::from(a.as_str()))
                    .collect(),
            ),
        );
        lib.insert("SupportedPlatform".into(), platform.name.into());
        if let Some(v) = platform.variant {
            lib.insert("SupportedPlatformVariant".into(), v.into());
        }
        libraries.push(plist::Value::Dictionary(lib));
    }
    let mut info = plist::Dictionary::new();
    info.insert("AvailableLibraries".into(), plist::Value::Array(libraries));
    info.insert("CFBundlePackageType".into(), "XFWK".into());
    info.insert("XCFrameworkFormatVersion".into(), "1.0".into());
    plist::Value::Dictionary(info)
        .to_file_xml(output.join("Info.plist"))
        .with_context(|| format!("writing {}/Info.plist", output.display()))
}

/// Xcode's directory name for a library: platform, architectures joined by
/// `_` in sorted order, then the variant (`ios-arm64_x86_64-simulator`).
fn library_identifier(p: &Platform, archs: &BTreeSet<String>) -> String {
    let archs: Vec<&str> = archs.iter().map(String::as_str).collect();
    let mut id = format!("{}-{}", p.name, archs.join("_"));
    if let Some(v) = p.variant {
        id.push('-');
        id.push_str(v);
    }
    id
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let meta =
        std::fs::symlink_metadata(from).with_context(|| format!("reading {}", from.display()))?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(from)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, to)?;
        #[cfg(not(unix))]
        {
            let resolved = from.parent().unwrap_or(Path::new(".")).join(target);
            return copy(&resolved, to);
        }
        #[cfg(unix)]
        return Ok(());
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            copy(&e.path(), &to.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to)
            .map(|_| ())
            .with_context(|| format!("copying {} to {}", from.display(), to.display()))
    }
}

/// The platform and architectures of a Mach-O file, a universal binary or
/// an `ar` archive of Mach-O objects. Every slice must agree on the
/// platform.
fn identify(data: &[u8]) -> Result<(Platform, BTreeSet<String>)> {
    let mut found: Vec<(Platform, String)> = Vec::new();
    collect(data, &mut found)?;
    let mut platforms: BTreeSet<Platform> = found.iter().map(|(p, _)| p.clone()).collect();
    let platform = match platforms.len() {
        0 => bail!("no Mach-O file with a platform load command"),
        1 => platforms.pop_first().unwrap(),
        _ => bail!(
            "slices for more than one platform: {}",
            platforms
                .iter()
                .map(|p| format!(
                    "{}{}",
                    p.name,
                    p.variant.map(|v| format!("-{v}")).unwrap_or_default()
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    Ok((platform, found.into_iter().map(|(_, a)| a).collect()))
}

fn collect(data: &[u8], out: &mut Vec<(Platform, String)>) -> Result<()> {
    if data.starts_with(b"!<arch>\n") {
        return archive_members(data, |m| collect(m, out));
    }
    if data.len() < 8 {
        bail!("too short for a Mach-O file");
    }
    let be32 = |o: usize| u32::from_be_bytes(data[o..o + 4].try_into().unwrap());
    match be32(0) {
        // Universal: big-endian headers, 32- or 64-bit offsets.
        0xcafe_babe | 0xcafe_babf => {
            let wide = be32(0) == 0xcafe_babf;
            let n = be32(4) as usize;
            let size = if wide { 32 } else { 20 };
            for k in 0..n {
                let h = 8 + k * size;
                let (off, len) = if wide {
                    let be64 = |o: usize| u64::from_be_bytes(data[o..o + 8].try_into().unwrap());
                    (be64(h + 8) as usize, be64(h + 16) as usize)
                } else {
                    (be32(h + 8) as usize, be32(h + 12) as usize)
                };
                let slice = data
                    .get(off..off + len)
                    .ok_or_else(|| anyhow!("universal slice out of bounds"))?;
                collect(slice, out)?;
            }
            Ok(())
        }
        _ => {
            if let Some(found) = thin(data)? {
                out.push(found);
            }
            Ok(())
        }
    }
}

/// Calls `f` with each member of a BSD or GNU `ar` archive, skipping symbol
/// tables and string tables.
fn archive_members(data: &[u8], mut f: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    let mut off = 8;
    while off + 60 <= data.len() {
        let header = &data[off..off + 60];
        let name = std::str::from_utf8(&header[0..16]).unwrap_or("").trim_end();
        let size: usize = std::str::from_utf8(&header[48..58])
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .ok_or_else(|| anyhow!("bad ar member header"))?;
        let mut body = data
            .get(off + 60..off + 60 + size)
            .ok_or_else(|| anyhow!("ar member out of bounds"))?;
        // BSD long names: "#1/<len>", the name preceding the contents.
        if let Some(n) = name.strip_prefix("#1/") {
            let n: usize = n.parse().unwrap_or(0);
            body = body.get(n..).unwrap_or(&[]);
        }
        let skip = name.starts_with("__.SYMDEF")
            || name == "/"
            || name == "//"
            || name.starts_with("/SYM64/");
        let symdef = body.len() >= 9 && body.starts_with(b"__.SYMDEF");
        if !skip && !symdef && body.len() >= 4 {
            f(body)?;
        }
        off += 60 + size + (size & 1);
    }
    Ok(())
}

/// A thin Mach-O file's platform and architecture, or `None` for a file that
/// isn't Mach-O or has no platform load command.
fn thin(data: &[u8]) -> Result<Option<(Platform, String)>> {
    let le32 = |o: usize| -> Option<u32> {
        data.get(o..o + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let (header_size, magic) = match le32(0) {
        Some(0xfeed_facf) => (32, 64),
        Some(0xfeed_face) => (28, 32),
        _ => return Ok(None),
    };
    let _ = magic;
    let cputype = le32(4).unwrap_or(0);
    let subtype = le32(8).unwrap_or(0) & 0x00ff_ffff;
    let arch = match (cputype, subtype) {
        (0x0100_000c, 2) => "arm64e",
        (0x0100_000c, _) => "arm64",
        (0x0200_000c, _) => "arm64_32",
        (0x0100_0007, _) => "x86_64",
        (0x0000_000c, 6) => "armv6",
        (0x0000_000c, 9) => "armv7",
        (0x0000_000c, 11) => "armv7s",
        (0x0000_000c, 12) => "armv7k",
        (0x0000_0007, _) => "i386",
        _ => bail!("unknown CPU type {cputype:#x}"),
    };
    let ncmds = le32(16).unwrap_or(0);
    let mut off = header_size;
    let mut platform = None;
    for _ in 0..ncmds {
        let (Some(cmd), Some(size)) = (le32(off), le32(off + 4)) else {
            bail!("load commands out of bounds");
        };
        let p = match cmd {
            // LC_BUILD_VERSION: the platform is the next word.
            0x32 => le32(off + 8).and_then(build_platform),
            0x25 => Some(Platform {
                name: "ios",
                variant: None,
            }),
            0x24 => Some(Platform {
                name: "macos",
                variant: None,
            }),
            0x2f => Some(Platform {
                name: "tvos",
                variant: None,
            }),
            0x30 => Some(Platform {
                name: "watchos",
                variant: None,
            }),
            _ => None,
        };
        if p.is_some() {
            platform = p;
            break;
        }
        if size == 0 {
            break;
        }
        off += size as usize;
    }
    Ok(platform.map(|p| (p, arch.to_string())))
}

fn build_platform(p: u32) -> Option<Platform> {
    let (name, variant) = match p {
        1 => ("macos", None),
        2 => ("ios", None),
        3 => ("tvos", None),
        4 => ("watchos", None),
        6 => ("ios", Some("maccatalyst")),
        7 => ("ios", Some("simulator")),
        8 => ("tvos", Some("simulator")),
        9 => ("watchos", Some("simulator")),
        11 => ("xros", None),
        12 => ("xros", Some("simulator")),
        _ => return None,
    };
    Some(Platform { name, variant })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal 64-bit Mach-O object: a header and one LC_BUILD_VERSION.
    fn object(cputype: u32, platform: u32) -> Vec<u8> {
        let mut d = Vec::new();
        for w in [0xfeed_facf, cputype, 0, 1, 1, 24, 0, 0] {
            d.extend_from_slice(&u32::to_le_bytes(w));
        }
        for w in [0x32, 24, platform, 0x001b_0000, 0x001b_0000, 0] {
            d.extend_from_slice(&u32::to_le_bytes(w));
        }
        d
    }

    fn archive(members: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut a = b"!<arch>\n".to_vec();
        for (name, body) in members {
            let full: Vec<u8> = [format!("{name:\0<4}").as_bytes(), body].concat();
            a.extend_from_slice(format!("#1/{:<13}", 4.max(name.len())).as_bytes());
            a.extend_from_slice(
                format!("{:<12}{:<6}{:<6}{:<8}{:<10}`\n", 0, 0, 0, 644, full.len()).as_bytes(),
            );
            a.extend_from_slice(&full);
            if full.len() % 2 == 1 {
                a.push(b'\n');
            }
        }
        a
    }

    #[test]
    fn identifies_archives_and_universal_files() {
        let a = archive(&[
            ("a.o", object(0x0100_000c, 2)),
            ("b.o", object(0x0100_000c, 2)),
        ]);
        let (p, archs) = identify(&a).unwrap();
        assert_eq!(library_identifier(&p, &archs), "ios-arm64");

        let sim_arm = object(0x0100_000c, 7);
        let sim_x86 = object(0x0100_0007, 7);
        let mut fat = Vec::new();
        for w in [0xcafe_babe_u32, 2] {
            fat.extend_from_slice(&w.to_be_bytes());
        }
        let first = 8 + 2 * 20;
        let second = first + sim_arm.len();
        for (cpu, off, len) in [
            (0x0100_000c, first, sim_arm.len()),
            (0x0100_0007, second, sim_x86.len()),
        ] {
            for w in [cpu as u32, 0, off as u32, len as u32, 0] {
                fat.extend_from_slice(&w.to_be_bytes());
            }
        }
        fat.extend_from_slice(&sim_arm);
        fat.extend_from_slice(&sim_x86);
        let (p, archs) = identify(&fat).unwrap();
        assert_eq!(library_identifier(&p, &archs), "ios-arm64_x86_64-simulator");
    }

    #[test]
    fn rejects_mixed_platforms() {
        let a = archive(&[
            ("a.o", object(0x0100_000c, 2)),
            ("b.o", object(0x0100_000c, 7)),
        ]);
        assert!(identify(&a).is_err());
    }

    #[test]
    fn writes_xcode_layout() {
        let tmp = std::env::temp_dir().join(format!("banane-create-xcfw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("headers")).unwrap();
        std::fs::write(tmp.join("headers/plugin.h"), "void plugin(void);\n").unwrap();
        std::fs::write(
            tmp.join("libplugin.a"),
            archive(&[("p.o", object(0x0100_000c, 2))]),
        )
        .unwrap();
        let out = tmp.join("plugin.xcframework");
        create(
            &[Input {
                path: tmp.join("libplugin.a"),
                headers: Some(tmp.join("headers")),
                debug_symbols: vec![],
            }],
            &out,
        )
        .unwrap();
        assert!(out.join("ios-arm64/libplugin.a").is_file());
        assert!(out.join("ios-arm64/Headers/plugin.h").is_file());
        let info = plist::Value::from_file(out.join("Info.plist")).unwrap();
        let lib = &info.as_dictionary().unwrap()["AvailableLibraries"]
            .as_array()
            .unwrap()[0];
        let lib = lib.as_dictionary().unwrap();
        assert_eq!(lib["LibraryIdentifier"].as_string(), Some("ios-arm64"));
        assert_eq!(lib["SupportedPlatform"].as_string(), Some("ios"));
        assert!(!lib.contains_key("SupportedPlatformVariant"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
