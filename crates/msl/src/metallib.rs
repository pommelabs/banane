//! `.metallib` files, and the per-function modules banane keeps in `.air`.
//!
//! A metallib is a header, a function list, per-function public and
//! private metadata, and one bitcode module per function. The layout
//! follows what Apple's `metallib` writes for an iOS 14 / AIR 2.3 library
//! (see `docs/formats/air.md`):
//!
//! ```text
//! header (88 bytes)  "MTLB", u16 platform, u16 file format version, u8
//!                    type 0, u8 os, u16 os version, u64 file size, then
//!                    (u64 offset, u64 size) of the function list, public
//!                    metadata, private metadata and bitcode
//! function list      u32 count, then per function: u32 size (counting
//!                    itself) and tags NAME, TYPE, HASH, MDSZ, OFFT, VERS,
//!                    ENDT; then an empty extended header ("ENDT")
//! public metadata    per function: u32 size, tags (VATT, VATY), ENDT
//! private metadata   per function: u32 size, ENDT
//! bitcode            each function's module, padded to 4 bytes
//! ```
//!
//! Each tag is a four-character code and a u16 payload size. Two versions
//! of the layout are written, as Xcode writes them:
//!
//! - iOS: file format 2.5, platform 1, no OS; metadata sizes count what
//!   follows them. This is what Xcode writes for an iOS 14 deployment
//!   target, which every later iOS loads.
//! - iOS Simulator: the macOS layout below, with platform 1, file format
//!   2.6, OS 0x87 and the deployment target's version, and each module
//!   padded to 16 bytes. The Simulator also loads the iOS layout, but this
//!   is what Xcode writes for it.
//! - macOS: file format 2.7, platform 0x8001, OS 0x81 and the deployment
//!   target's version; `MDSZ` follows `VERS`, metadata sizes count
//!   themselves, and the extended header has a `UUID`. macOS refuses the
//!   iOS layout ("This library format is not supported on this platform").
//!   Xcode also writes reflection data (`RLST`, per-function `RFLT`); Metal
//!   loads libraries without it.

use crate::air::{EntryInfo, Target};
use crate::front::Stage;
use anyhow::{anyhow, bail, Result};
use sha2::{Digest, Sha256};

/// Marks the per-function modules banane keeps in its `.air` files, in a
/// top-level bitcode block of its own after the module (LLVM's reader skips
/// blocks it doesn't know).
const TRAILER: &[u8; 8] = b"BNNMSL01";
/// The block's id: any id LLVM doesn't use.
const TRAILER_BLOCK: u64 = 0xba;

pub struct Function {
    pub info: EntryInfo,
    /// A bitcode module (with its wrapper header) holding only this
    /// function.
    pub module: Vec<u8>,
}

fn put_str(v: &mut Vec<u8>, s: &str) {
    v.extend_from_slice(&(s.len() as u16).to_le_bytes());
    v.extend_from_slice(s.as_bytes());
}

fn stage_code(s: Stage) -> u8 {
    match s {
        Stage::Vertex => 0,
        Stage::Fragment => 1,
        Stage::Kernel => 2,
    }
}

fn stage_from(c: u8) -> Result<Stage> {
    Ok(match c {
        0 => Stage::Vertex,
        1 => Stage::Fragment,
        2 => Stage::Kernel,
        _ => bail!("unknown function type {c}"),
    })
}

/// The `.air` file: the whole module, and a block with each function's own
/// module and the `-target` it was compiled for (after the functions, so
/// files written before it was added still read).
pub fn air_file(bitcode: &[u8], functions: &[Function], target: &Target) -> Result<Vec<u8>> {
    let mut out = TRAILER.to_vec();
    out.extend_from_slice(&[0; 4]); // length, below
    out.extend_from_slice(&(functions.len() as u32).to_le_bytes());
    for f in functions {
        put_str(&mut out, &f.info.name);
        out.push(stage_code(f.info.stage));
        out.extend_from_slice(&(f.info.vertex_attributes.len() as u16).to_le_bytes());
        for (name, loc, ty) in &f.info.vertex_attributes {
            put_str(&mut out, name);
            out.extend_from_slice(&loc.to_le_bytes());
            put_str(&mut out, ty);
        }
        out.extend_from_slice(&(f.module.len() as u32).to_le_bytes());
        out.extend_from_slice(&f.module);
    }
    put_str(&mut out, &target.target_flag());
    let len = out.len() as u32;
    out[8..12].copy_from_slice(&len.to_le_bytes());
    crate::bitcode::append_block(bitcode, TRAILER_BLOCK, &out)
}

struct Reader<'a> {
    d: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let s = self
            .d
            .get(self.at..self.at + n)
            .ok_or_else(|| anyhow!("truncated .air file"))?;
        self.at += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn str(&mut self) -> Result<String> {
        let n = self.u16()? as usize;
        Ok(String::from_utf8(self.take(n)?.to_vec())?)
    }
}

/// The functions of a `.air` file banane's `metal` wrote.
pub fn read_air(d: &[u8]) -> Result<Vec<Function>> {
    Ok(parse_air(d)?.0)
}

/// The `-target` a `.air` file banane's `metal` wrote was compiled for
/// (`None` for files from before banane recorded it).
pub fn air_target(d: &[u8]) -> Result<Option<String>> {
    Ok(parse_air(d)?.1)
}

fn parse_air(d: &[u8]) -> Result<(Vec<Function>, Option<String>)> {
    if d.len() < 20 || d[..4] != [0xde, 0xc0, 0x17, 0x0b] {
        bail!("not an AIR file (no bitcode wrapper header)");
    }
    let Some(at) = d.windows(8).position(|w| w == TRAILER) else {
        bail!("this AIR file wasn't made by banane's metal compiler, which metallib needs (it keeps each function's module)");
    };
    let len = u32::from_le_bytes(
        d.get(at + 8..at + 12)
            .ok_or_else(|| anyhow!("truncated .air file"))?
            .try_into()?,
    ) as usize;
    let d = d
        .get(at..at + len)
        .ok_or_else(|| anyhow!("truncated .air file"))?;
    let mut r = Reader { d, at: 12 };
    let n = r.u32()?;
    let mut out = Vec::new();
    for _ in 0..n {
        let name = r.str()?;
        let stage = stage_from(r.u8()?)?;
        let na = r.u16()?;
        let mut vertex_attributes = Vec::new();
        for _ in 0..na {
            let an = r.str()?;
            let loc = r.u32()?;
            let ty = r.str()?;
            vertex_attributes.push((an, loc, ty));
        }
        let len = r.u32()? as usize;
        let module = r.take(len)?.to_vec();
        out.push(Function {
            info: EntryInfo {
                name,
                stage,
                vertex_attributes,
            },
            module,
        });
    }
    let target = if r.at < r.d.len() {
        Some(r.str()?)
    } else {
        None
    };
    Ok((out, target))
}

/// `MTLDataType` of a vertex attribute's type, as Apple documents the
/// enumeration.
fn data_type(ty: &str) -> Result<u8> {
    let (base, n) = match ty.find(|c: char| c.is_ascii_digit()) {
        Some(i) => (&ty[..i], ty[i..].parse::<u8>().unwrap_or(1)),
        None => (ty, 1),
    };
    if !(1..=4).contains(&n) {
        bail!("vertex attribute type {ty} isn't supported");
    }
    let first = match base {
        "float" => 3,
        "half" => 16,
        "int" => 29,
        "uint" => 33,
        "short" => 37,
        "ushort" => 41,
        "char" => 45,
        "uchar" => 49,
        "bool" => 53,
        _ => bail!("vertex attribute type {ty} isn't supported"),
    };
    Ok(first + n - 1)
}

fn tag(v: &mut Vec<u8>, name: &[u8; 4], payload: &[u8]) {
    v.extend_from_slice(name);
    v.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    v.extend_from_slice(payload);
}

struct Format {
    platform: u16,
    version: (u16, u16),
    os: u8,
    os_version: (u16, u16),
    /// Each function's module is padded to a multiple of this.
    align: usize,
}

impl Format {
    fn of(t: &Target) -> Format {
        match t.os.as_str() {
            "macosx" => Format {
                platform: 0x8001,
                version: (2, 7),
                os: 0x81,
                os_version: (t.version.0 as u16, t.version.1 as u16),
                align: 4,
            },
            "ios" if t.simulator => Format {
                platform: 1,
                version: (2, 6),
                os: 0x87,
                os_version: (t.version.0 as u16, t.version.1 as u16),
                align: 16,
            },
            _ => Format {
                platform: 1,
                version: (2, 5),
                os: 0,
                os_version: (0, 0),
                align: 4,
            },
        }
    }
    fn modern(&self) -> bool {
        self.version >= (2, 6)
    }
}

/// Writes a metallib holding `functions` for `target`. The functions'
/// modules are AIR `target.air` for Metal `target.language`.
pub fn write(functions: &[Function], target: &Target) -> Result<Vec<u8>> {
    let fmt = Format::of(target);
    let air = (target.air.0 as u16, target.air.1 as u16);
    let lang = (target.language.0 as u16, target.language.1 as u16);
    let meta_size = |len: usize| -> u32 {
        if fmt.modern() {
            len as u32 + 4
        } else {
            len as u32
        }
    };
    let mut list = Vec::new();
    let mut public = Vec::new();
    let mut private = Vec::new();
    let mut bitcode = Vec::new();
    let mut names = std::collections::HashSet::new();
    for f in functions {
        if !names.insert(f.info.name.clone()) {
            bail!("two functions are named {}", f.info.name);
        }
        let mut module = f.module.clone();
        let hash = Sha256::digest(&module);
        while !module.len().is_multiple_of(fmt.align) {
            module.push(0);
        }

        let mut e = Vec::new();
        let mut name = f.info.name.as_bytes().to_vec();
        name.push(0);
        tag(&mut e, b"NAME", &name);
        tag(&mut e, b"TYPE", &[stage_code(f.info.stage)]);
        tag(&mut e, b"HASH", &hash);
        let mdsz = (module.len() as u64).to_le_bytes();
        if !fmt.modern() {
            tag(&mut e, b"MDSZ", &mdsz);
        }
        let mut offt = Vec::new();
        offt.extend_from_slice(&(public.len() as u64).to_le_bytes());
        offt.extend_from_slice(&(private.len() as u64).to_le_bytes());
        offt.extend_from_slice(&(bitcode.len() as u64).to_le_bytes());
        tag(&mut e, b"OFFT", &offt);
        let mut vers = Vec::new();
        for x in [air.0, air.1, lang.0, lang.1] {
            vers.extend_from_slice(&x.to_le_bytes());
        }
        tag(&mut e, b"VERS", &vers);
        if fmt.modern() {
            tag(&mut e, b"MDSZ", &mdsz);
        }
        e.extend_from_slice(b"ENDT");
        list.extend_from_slice(&(e.len() as u32 + 4).to_le_bytes());
        list.extend_from_slice(&e);

        let mut p = Vec::new();
        let attrs = &f.info.vertex_attributes;
        if !attrs.is_empty() {
            let mut vatt = (attrs.len() as u16).to_le_bytes().to_vec();
            let mut vaty = (attrs.len() as u16).to_le_bytes().to_vec();
            for (n, loc, ty) in attrs {
                vatt.extend_from_slice(n.as_bytes());
                vatt.push(0);
                // Attribute index in the low byte; bit 15 marks it active.
                let bits: u16 = (*loc as u16 & 0xff) | 0x8000;
                vatt.extend_from_slice(&bits.to_le_bytes());
                vaty.push(data_type(ty)?);
            }
            tag(&mut p, b"VATT", &vatt);
            tag(&mut p, b"VATY", &vaty);
        }
        p.extend_from_slice(b"ENDT");
        public.extend_from_slice(&meta_size(p.len()).to_le_bytes());
        public.extend_from_slice(&p);
        private.extend_from_slice(&meta_size(4).to_le_bytes());
        private.extend_from_slice(b"ENDT");
        bitcode.extend_from_slice(&module);
    }

    // The extended header after the function list.
    let mut ext = Vec::new();
    if fmt.modern() {
        // A UUID derived from the contents, so builds are reproducible.
        let mut h = Sha256::new();
        h.update(&list);
        h.update(&bitcode);
        let mut uuid: [u8; 16] = h.finalize()[..16].try_into().unwrap();
        uuid[6] = (uuid[6] & 0x0f) | 0x50;
        uuid[8] = (uuid[8] & 0x3f) | 0x80;
        tag(&mut ext, b"UUID", &uuid);
    }
    ext.extend_from_slice(b"ENDT");

    const HEADER: u64 = 88;
    let list_off = HEADER;
    let list_size = list.len() as u64;
    let public_off = list_off + 4 + list_size + ext.len() as u64;
    let private_off = public_off + public.len() as u64;
    let bitcode_off = private_off + private.len() as u64;
    let file_size = bitcode_off + bitcode.len() as u64;

    let mut out = Vec::with_capacity(file_size as usize);
    out.extend_from_slice(b"MTLB");
    out.extend_from_slice(&fmt.platform.to_le_bytes());
    out.extend_from_slice(&fmt.version.0.to_le_bytes());
    out.extend_from_slice(&fmt.version.1.to_le_bytes());
    out.push(0); // executable
    out.push(fmt.os);
    out.extend_from_slice(&fmt.os_version.0.to_le_bytes());
    out.extend_from_slice(&fmt.os_version.1.to_le_bytes());
    for x in [
        file_size,
        list_off,
        list_size,
        public_off,
        public.len() as u64,
        private_off,
        private.len() as u64,
        bitcode_off,
        bitcode.len() as u64,
    ] {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out.extend_from_slice(&(functions.len() as u32).to_le_bytes());
    out.extend_from_slice(&list);
    out.extend_from_slice(&ext);
    out.extend_from_slice(&public);
    out.extend_from_slice(&private);
    out.extend_from_slice(&bitcode);
    debug_assert_eq!(out.len() as u64, file_size);
    Ok(out)
}
