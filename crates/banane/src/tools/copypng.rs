//! `copypng`: copies a PNG into a bundle, as Xcode's copypng does.
//!
//! Swift Build runs `copypng -compress -strip-PNG-text IN OUT` for the PNG
//! files of a resources phase when `COMPRESS_PNG_FILES` is on (the default
//! for iOS, which CocoaPods' resource bundles keep). Xcode's copypng rewrites
//! the image in Apple's CgBI variant; iOS loads ordinary PNGs as well, so
//! banane's copies the file, dropping its text chunks when
//! `-strip-PNG-text` is given. A file that isn't a PNG, which Xcode's tool
//! also copies as it is, is copied unchanged.

use anyhow::{bail, Context, Result};
use std::path::Path;

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut strip_text = false;
    let mut paths = Vec::new();
    for a in &args[1..] {
        match a.as_str() {
            "-strip-PNG-text" => strip_text = true,
            // Compression is Apple's CgBI rewrite; the others change only
            // what copypng prints.
            "-compress" | "-uncompress" | "-v" | "-q" => {}
            _ if a.starts_with('-') => bail!("copypng: unsupported option {a}"),
            _ => paths.push(a),
        }
    }
    let [input, output] = paths.as_slice() else {
        bail!("usage: copypng [-compress] [-strip-PNG-text] <input> <output>");
    };
    let data = std::fs::read(input).with_context(|| format!("copypng: reading {input}"))?;
    let out = if strip_text {
        strip_text_chunks(&data).unwrap_or(data)
    } else {
        data
    };
    if let Some(parent) = Path::new(output).parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(output, out).with_context(|| format!("copypng: writing {output}"))?;
    Ok(0)
}

/// The PNG without its `tEXt`, `zTXt` and `iTXt` chunks, or `None` when the
/// data isn't a well-formed PNG.
fn strip_text_chunks(data: &[u8]) -> Option<Vec<u8>> {
    let mut rest = data.strip_prefix(SIGNATURE)?;
    let mut out = SIGNATURE.to_vec();
    while !rest.is_empty() {
        let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let chunk = rest.get(..12usize.checked_add(len)?)?;
        let kind = &chunk[4..8];
        if !matches!(kind, b"tEXt" | b"zTXt" | b"iTXt") {
            out.extend_from_slice(chunk);
        }
        rest = &rest[chunk.len()..];
        if kind == b"IEND" {
            break;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut c = (body.len() as u32).to_be_bytes().to_vec();
        c.extend_from_slice(kind);
        c.extend_from_slice(body);
        c.extend_from_slice(&[0, 0, 0, 0]); // CRC, not checked here
        c
    }

    #[test]
    fn strips_only_text_chunks() {
        let ihdr = chunk(b"IHDR", &[0; 13]);
        let idat = chunk(b"IDAT", &[1, 2, 3]);
        let iend = chunk(b"IEND", &[]);
        let mut png = SIGNATURE.to_vec();
        for c in [
            &ihdr,
            &chunk(b"tEXt", b"Software\0x"),
            &idat,
            &chunk(b"iTXt", b"a"),
            &iend,
        ] {
            png.extend_from_slice(c);
        }
        let mut want = SIGNATURE.to_vec();
        for c in [&ihdr, &idat, &iend] {
            want.extend_from_slice(c);
        }
        assert_eq!(strip_text_chunks(&png).unwrap(), want);
    }

    #[test]
    fn leaves_other_files_alone() {
        assert_eq!(strip_text_chunks(b"\xff\xd8\xff\xe0 JPEG"), None);
        let mut truncated = SIGNATURE.to_vec();
        truncated.extend_from_slice(&[0, 0, 0, 9, b'I']);
        assert_eq!(strip_text_chunks(&truncated), None);
    }
}
