//! Compiled asset catalogs (`Assets.car`).
//!
//! An `Assets.car` is a BOM file (see [`bom`]) whose named blocks and trees
//! describe a catalog: a header, a key format, a tree from asset names to
//! partial rendition keys (`FACETKEYS`), and a tree from full rendition keys
//! to renditions (`RENDITIONS`). banane writes them; pomme's UIKit reads them.
//!
//! Byte order: BOM structures are big-endian; everything inside a block
//! (headers, keys, renditions) is little-endian. The format notes are in
//! `docs/formats/assets-car.md`.

pub mod bom;

use anyhow::{bail, Context, Result};
use bom::{Bom, BomWriter, TreeKey};
use std::collections::BTreeMap;

/// Rendition key attributes, in the order banane's key format lists them.
pub const KEY_FORMAT: [u32; 9] = [
    attr::APPEARANCE,
    attr::LOCALIZATION,
    attr::SCALE,
    attr::IDIOM,
    attr::SUBTYPE,
    attr::DIMENSION2,
    attr::IDENTIFIER,
    attr::ELEMENT,
    attr::PART,
];

/// Rendition key attribute numbers.
pub mod attr {
    pub const ELEMENT: u32 = 1;
    pub const PART: u32 = 2;
    pub const SIZE: u32 = 3;
    pub const DIRECTION: u32 = 4;
    pub const VALUE: u32 = 6;
    pub const APPEARANCE: u32 = 7;
    pub const DIMENSION1: u32 = 8;
    pub const DIMENSION2: u32 = 9;
    pub const STATE: u32 = 10;
    pub const LAYER: u32 = 11;
    pub const SCALE: u32 = 12;
    pub const LOCALIZATION: u32 = 13;
    pub const IDIOM: u32 = 15;
    pub const SUBTYPE: u32 = 16;
    pub const IDENTIFIER: u32 = 17;
}

/// Device idioms as stored in rendition keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Idiom {
    Universal = 0,
    Phone = 1,
    Pad = 2,
    Tv = 3,
    Car = 4,
    Watch = 5,
    Marketing = 6,
}

impl Idiom {
    pub fn from_name(s: &str) -> Option<Idiom> {
        Some(match s {
            "universal" => Idiom::Universal,
            "iphone" => Idiom::Phone,
            "ipad" => Idiom::Pad,
            "tv" => Idiom::Tv,
            "car" => Idiom::Car,
            "watch" => Idiom::Watch,
            "ios-marketing" => Idiom::Marketing,
            _ => return None,
        })
    }
}

const ELEMENT_DEFAULT: u16 = 85;
const PART_IMAGE: u16 = 181;
const PART_COLOR: u16 = 217;
const PART_ICON_SET: u16 = 218;
const PART_ICON: u16 = 220;

const LAYOUT_ONE_PART_SCALE: u16 = 12;
const LAYOUT_COLOR: u16 = 0x3f1;
const LAYOUT_MULTISIZE_IMAGE_SET: u16 = 0x3f2;

/// An 8-bit RGBA image, not premultiplied, rows packed.
#[derive(Debug, Clone)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    fn has_alpha(&self) -> bool {
        self.rgba.iter().skip(3).step_by(4).any(|a| *a != 255)
    }

    /// Premultiplied BGRA rows padded to a multiple of 32 bytes, as CoreUI
    /// stores them; returns (bytes per row, pixels).
    fn bgra_premultiplied(&self) -> (u32, Vec<u8>) {
        let row = (self.width * 4).div_ceil(32) * 32;
        let mut out = vec![0u8; (row * self.height) as usize];
        for y in 0..self.height as usize {
            for x in 0..self.width as usize {
                let s = (y * self.width as usize + x) * 4;
                let d = y * row as usize + x * 4;
                let a = self.rgba[s + 3] as u32;
                let pm = |c: u8| ((c as u32 * a + 127) / 255) as u8;
                out[d] = pm(self.rgba[s + 2]);
                out[d + 1] = pm(self.rgba[s + 1]);
                out[d + 2] = pm(self.rgba[s]);
                out[d + 3] = a as u8;
            }
        }
        (row, out)
    }
}

/// One image in an image set or app icon.
#[derive(Debug, Clone)]
pub struct ImageVariant {
    /// 1, 2 or 3.
    pub scale: u16,
    pub idiom: Idiom,
    /// The source file name, recorded in the rendition.
    pub file_name: String,
    pub image: Image,
}

#[derive(Debug, Clone)]
enum Asset {
    Image(Vec<ImageVariant>),
    /// sRGB components (red, green, blue, alpha) per idiom.
    Color(Vec<(Idiom, [f64; 4])>),
    AppIcon(Vec<ImageVariant>),
}

/// How image pixels are stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Compression {
    None,
    #[default]
    Lzfse,
}

/// Builds an `Assets.car`.
#[derive(Debug, Default)]
pub struct CarBuilder {
    pub compression: Compression,
    assets: BTreeMap<String, Asset>,
    deployment_target: String,
    platform: String,
    tool: String,
}

/// A rendition key: one value per [`KEY_FORMAT`] attribute.
type Key = [u16; 9];

impl CarBuilder {
    /// `platform` is e.g. `ios`; `tool` names the program writing the file.
    pub fn new(deployment_target: &str, platform: &str, tool: &str) -> CarBuilder {
        CarBuilder {
            compression: Compression::default(),
            assets: BTreeMap::new(),
            deployment_target: deployment_target.into(),
            platform: platform.into(),
            tool: tool.into(),
        }
    }

    pub fn add_image(&mut self, name: &str, variants: Vec<ImageVariant>) {
        self.assets.insert(name.into(), Asset::Image(variants));
    }

    pub fn add_color(&mut self, name: &str, colors: Vec<(Idiom, [f64; 4])>) {
        self.assets.insert(name.into(), Asset::Color(colors));
    }

    pub fn add_app_icon(&mut self, name: &str, variants: Vec<ImageVariant>) {
        self.assets.insert(name.into(), Asset::AppIcon(variants));
    }

    pub fn is_empty(&self) -> bool {
        self.assets.is_empty()
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let mut renditions: Vec<(Key, Vec<u8>)> = Vec::new();
        let mut facets: Vec<(String, Vec<u8>)> = Vec::new();
        let mut used_ids = std::collections::BTreeSet::new();
        let mut bitmap_keys: Vec<(u32, Vec<u8>)> = Vec::new();

        for (name, asset) in &self.assets {
            let id = identifier(name, &mut used_ids);
            let part = match asset {
                Asset::Image(_) => PART_IMAGE,
                Asset::Color(_) => PART_COLOR,
                Asset::AppIcon(_) => PART_ICON,
            };
            facets.push((name.clone(), facet_token(id, part)));
            let key = |scale: u16, idiom: Idiom, dim2: u16, part: u16| -> Key {
                [
                    0,
                    0,
                    scale,
                    idiom as u16,
                    0,
                    dim2,
                    id,
                    ELEMENT_DEFAULT,
                    part,
                ]
            };
            let start = renditions.len();
            match asset {
                Asset::Image(vs) => {
                    for v in vs {
                        renditions.push((
                            key(v.scale, v.idiom, 0, PART_IMAGE),
                            image_rendition(v, self.compression)?,
                        ));
                    }
                }
                Asset::Color(cs) => {
                    for (idiom, c) in cs {
                        renditions.push((key(1, *idiom, 0, PART_COLOR), color_rendition(name, c)));
                    }
                }
                Asset::AppIcon(vs) => {
                    // Per idiom: a multisize set listing each size, then the
                    // images, numbered by DIMENSION2.
                    let mut idioms: Vec<Idiom> = vs.iter().map(|v| v.idiom).collect();
                    idioms.sort();
                    idioms.dedup();
                    for idiom in idioms {
                        let mut sizes: Vec<(u32, u32)> = Vec::new();
                        for v in vs.iter().filter(|v| v.idiom == idiom) {
                            let pts = (
                                v.image.width / v.scale as u32,
                                v.image.height / v.scale as u32,
                            );
                            if !sizes.contains(&pts) {
                                sizes.push(pts);
                            }
                        }
                        renditions.push((
                            key(1, idiom, 0, PART_ICON_SET),
                            multisize_rendition(name, &sizes),
                        ));
                        for v in vs.iter().filter(|v| v.idiom == idiom) {
                            let pts = (
                                v.image.width / v.scale as u32,
                                v.image.height / v.scale as u32,
                            );
                            let index = sizes.iter().position(|s| *s == pts).unwrap() as u16 + 1;
                            renditions.push((
                                key(v.scale, idiom, index, PART_ICON),
                                image_rendition(v, self.compression)?,
                            ));
                        }
                    }
                }
            }
            bitmap_keys.push((id as u32, bitmap_key(&renditions[start..])));
        }
        if renditions.is_empty() {
            bail!("asset catalog has no renditions");
        }

        // Readers binary-search with a byte comparison of the stored keys.
        let key_bytes = |k: &Key| -> Vec<u8> { k.iter().flat_map(|v| v.to_le_bytes()).collect() };
        renditions.sort_by_key(|(k, _)| key_bytes(k));
        facets.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        bitmap_keys.sort_by_key(|(id, _)| *id);

        let mut bom = BomWriter::new();
        bom.add_named_block("CARHEADER", self.car_header(renditions.len() as u32));
        bom.add_tree(
            "RENDITIONS",
            renditions
                .into_iter()
                .map(|(k, v)| (TreeKey::Bytes(key_bytes(&k)), v))
                .collect(),
            4096,
        );
        bom.add_tree(
            "FACETKEYS",
            facets
                .into_iter()
                .map(|(n, v)| (TreeKey::Bytes(n.into_bytes()), v))
                .collect(),
            4096,
        );
        bom.add_tree(
            "APPEARANCEKEYS",
            vec![(
                TreeKey::Bytes(b"UIAppearanceAny".to_vec()),
                0u16.to_le_bytes().to_vec(),
            )],
            4096,
        );
        let mut kfmt = Vec::new();
        kfmt.extend_from_slice(b"tmfk");
        kfmt.extend_from_slice(&0u32.to_le_bytes());
        kfmt.extend_from_slice(&(KEY_FORMAT.len() as u32).to_le_bytes());
        for a in KEY_FORMAT {
            kfmt.extend_from_slice(&a.to_le_bytes());
        }
        bom.add_named_block("KEYFORMAT", kfmt);
        bom.add_named_block("EXTENDED_METADATA", self.metadata());
        bom.add_tree(
            "BITMAPKEYS",
            bitmap_keys
                .into_iter()
                .map(|(id, v)| (TreeKey::Inline(id), v))
                .collect(),
            1024,
        );
        Ok(bom.to_bytes())
    }

    fn car_header(&self, renditions: u32) -> Vec<u8> {
        let mut h = Vec::with_capacity(436);
        h.extend_from_slice(b"RATC");
        h.extend_from_slice(&1011u32.to_le_bytes()); // CoreUI version
        h.extend_from_slice(&17u32.to_le_bytes()); // storage version
        h.extend_from_slice(&0u32.to_le_bytes()); // timestamp: 0 for reproducible output
        h.extend_from_slice(&renditions.to_le_bytes());
        h.extend_from_slice(&fixed_str(&format!("@(#)PROGRAM:{}", self.tool), 128));
        h.extend_from_slice(&fixed_str(&self.tool, 256));
        h.extend_from_slice(&[0u8; 16]); // uuid
        h.extend_from_slice(&0u32.to_le_bytes()); // associated checksum
        h.extend_from_slice(&2u32.to_le_bytes()); // schema version
        h.extend_from_slice(&1u32.to_le_bytes()); // color space
        h.extend_from_slice(&2u32.to_le_bytes()); // key semantics
        h
    }

    fn metadata(&self) -> Vec<u8> {
        let mut m = Vec::with_capacity(1028);
        m.extend_from_slice(b"META");
        m.extend_from_slice(&fixed_str("", 256)); // thinning arguments
        m.extend_from_slice(&fixed_str(&self.deployment_target, 256));
        m.extend_from_slice(&fixed_str(&self.platform, 256));
        m.extend_from_slice(&fixed_str(&self.tool, 256));
        m
    }
}

fn fixed_str(s: &str, len: usize) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.truncate(len - 1);
    v.resize(len, 0);
    v
}

/// A stable 16-bit identifier for an asset name, unique within the catalog.
fn identifier(name: &str, used: &mut std::collections::BTreeSet<u16>) -> u16 {
    // FNV-1a, folded to 16 bits; 0 is avoided.
    let mut h: u32 = 0x811c9dc5;
    for b in name.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    let mut id = ((h >> 16) ^ (h & 0xffff)) as u16;
    while id == 0 || used.contains(&id) {
        id = id.wrapping_add(1);
    }
    used.insert(id);
    id
}

fn facet_token(id: u16, part: u16) -> Vec<u8> {
    let mut v = Vec::new();
    for x in [
        0u16,
        0,
        3,
        attr::ELEMENT as u16,
        ELEMENT_DEFAULT,
        attr::PART as u16,
        part,
        attr::IDENTIFIER as u16,
        id,
    ] {
        v.extend_from_slice(&x.to_le_bytes());
    }
    v
}

/// For each key attribute, a bitmask of the values the asset's renditions
/// use (all ones for name-like attributes).
fn bitmap_key(renditions: &[(Key, Vec<u8>)]) -> Vec<u8> {
    let mut v = Vec::new();
    for x in [
        1u32,
        0,
        4 + 4 * KEY_FORMAT.len() as u32,
        KEY_FORMAT.len() as u32,
    ] {
        v.extend_from_slice(&x.to_le_bytes());
    }
    for (i, a) in KEY_FORMAT.iter().enumerate() {
        let mask = match *a {
            attr::APPEARANCE | attr::IDENTIFIER | attr::ELEMENT | attr::PART => u32::MAX,
            _ => renditions.iter().fold(0u32, |m, (k, _)| {
                m | 1u32.checked_shl(k[i] as u32).unwrap_or(0)
            }),
        };
        v.extend_from_slice(&mask.to_le_bytes());
    }
    v
}

struct Csi<'a> {
    flags: u32,
    width: u32,
    height: u32,
    scale: u32,
    pixel_format: &'a [u8; 4],
    color_space: u32,
    layout: u16,
    name: &'a str,
    tlvs: Vec<(u32, Vec<u8>)>,
    data: Vec<u8>,
}

impl Csi<'_> {
    fn encode(self) -> Vec<u8> {
        let mut tlv = Vec::new();
        for (tag, v) in &self.tlvs {
            tlv.extend_from_slice(&tag.to_le_bytes());
            tlv.extend_from_slice(&(v.len() as u32).to_le_bytes());
            tlv.extend_from_slice(v);
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"ISTC");
        out.extend_from_slice(&1u32.to_le_bytes()); // version
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&self.scale.to_le_bytes());
        // Four-character codes are stored as little-endian integers.
        let mut pf = *self.pixel_format;
        pf.reverse();
        out.extend_from_slice(&pf);
        out.extend_from_slice(&self.color_space.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // modification time
        out.extend_from_slice(&self.layout.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&fixed_str(self.name, 128));
        out.extend_from_slice(&(tlv.len() as u32).to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(self.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&tlv);
        out.extend_from_slice(&self.data);
        out
    }
}

fn u32s(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn common_tlvs(opacity: f32) -> Vec<(u32, Vec<u8>)> {
    let mut blend = 0u32.to_le_bytes().to_vec();
    blend.extend_from_slice(&opacity.to_le_bytes());
    vec![(0x3ec, blend), (0x3ee, u32s(&[1]))]
}

fn image_rendition(v: &ImageVariant, compression: Compression) -> Result<Vec<u8>> {
    let img = &v.image;
    if img.rgba.len() != (img.width * img.height * 4) as usize {
        bail!("{}: pixel data does not match its size", v.file_name);
    }
    let (row, pixels) = img.bgra_premultiplied();
    let (kind, payload) = match compression {
        Compression::None => (0u32, pixels),
        Compression::Lzfse => {
            let mut z = Vec::new();
            lzfse_rust::encode_bytes(&pixels, &mut z).context("compressing image")?;
            (4u32, z)
        }
    };
    let mut data = Vec::with_capacity(payload.len() + 16);
    data.extend_from_slice(b"MLEC");
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&kind.to_le_bytes());
    data.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    data.extend_from_slice(&payload);
    let (w, h) = (img.width, img.height);
    let mut tlvs = vec![
        (0x3e9, u32s(&[1, 0, 0, w, h])),       // slices
        (0x3eb, u32s(&[1, 0, 0, 0, 0, w, h])), // metrics
    ];
    tlvs.extend(common_tlvs(1.0));
    tlvs.push((0x3ef, u32s(&[row]))); // bytes per row
    Ok(Csi {
        flags: if img.has_alpha() { 0x10 } else { 0 },
        width: w,
        height: h,
        scale: v.scale as u32 * 100,
        pixel_format: b"ARGB",
        color_space: 1,
        layout: LAYOUT_ONE_PART_SCALE,
        name: &v.file_name,
        tlvs,
        data,
    }
    .encode())
}

fn color_rendition(name: &str, c: &[f64; 4]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(b"RLOC");
    data.extend_from_slice(&u32s(&[1, 1, 4])); // version, sRGB, component count
    for x in c {
        // Xcode stores the components at float precision.
        data.extend_from_slice(&((*x as f32) as f64).to_le_bytes());
    }
    Csi {
        flags: 0,
        width: 0,
        height: 0,
        scale: 0,
        pixel_format: &[0; 4],
        color_space: 0,
        layout: LAYOUT_COLOR,
        name,
        tlvs: common_tlvs(0.0),
        data,
    }
    .encode()
}

fn multisize_rendition(name: &str, sizes: &[(u32, u32)]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(b"SISM");
    data.extend_from_slice(&u32s(&[1, sizes.len() as u32]));
    for (i, (w, h)) in sizes.iter().enumerate() {
        data.extend_from_slice(&u32s(&[*w, *h]));
        data.extend_from_slice(&(i as u16 + 1).to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
    }
    Csi {
        flags: 0,
        width: 0,
        height: 0,
        scale: 0,
        pixel_format: &[0; 4],
        color_space: 0,
        layout: LAYOUT_MULTISIZE_IMAGE_SET,
        name,
        tlvs: common_tlvs(0.0),
        data,
    }
    .encode()
}

/// A rendition read back from a catalog.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendition {
    /// Attribute number to value, for each [`KEY_FORMAT`]-style attribute.
    pub key: Vec<(u32, u16)>,
    pub name: String,
    pub layout: u16,
    pub width: u32,
    pub height: u32,
    pub scale: u32,
    /// The pixel format code, e.g. `ARGB` (stored byte-reversed, as `BGRA`).
    pub pixel_format: String,
    /// The rendition payload's four-character tag, e.g. `MLEC`, `RLOC`, `SISM`.
    pub data_tag: String,
    /// The `0x3ef` TLV, when present.
    pub bytes_per_row: Option<u32>,
    /// The payload, starting with its tag.
    pub payload: Vec<u8>,
}

impl Rendition {
    /// The rendition's identifier attribute, which matches its facet's.
    pub fn identifier(&self) -> Option<u16> {
        self.attribute(attr::IDENTIFIER)
    }

    pub fn attribute(&self, a: u32) -> Option<u16> {
        self.key.iter().find(|(k, _)| *k == a).map(|(_, v)| *v)
    }

    /// The components of a colour rendition (`RLOC`), red, green, blue and
    /// alpha, with the colour space number.
    pub fn color(&self) -> Result<(u32, [f64; 4])> {
        let d = &self.payload;
        if d.get(..4) != Some(b"RLOC".as_slice()) {
            bail!("{} is not a colour", self.name);
        }
        let space = le32(d, 8)?;
        let n = le32(d, 12)? as usize;
        let mut c = [0.0, 0.0, 0.0, 1.0];
        let read = |i: usize| -> Result<f64> {
            let b = d
                .get(16 + 8 * i..24 + 8 * i)
                .context("Assets.car truncated")?;
            Ok(f64::from_le_bytes(b.try_into().unwrap()))
        };
        match n {
            // Grey and alpha.
            2 => {
                let g = read(0)?;
                c = [g, g, g, read(1)?];
            }
            4 => {
                for (i, x) in c.iter_mut().enumerate() {
                    *x = read(i)?;
                }
            }
            _ => bail!("{}: colour with {n} components", self.name),
        }
        Ok((space, c))
    }

    /// The pixels of an image rendition (`MLEC`, uncompressed or LZFSE), as
    /// straight RGBA.
    pub fn image(&self) -> Result<Image> {
        let d = &self.payload;
        if d.get(..4) != Some(b"MLEC".as_slice()) {
            bail!("{}: {} images are not supported", self.name, self.data_tag);
        }
        if self.pixel_format != "ARGB" {
            bail!(
                "{}: pixel format {} is not supported",
                self.name,
                self.pixel_format
            );
        }
        let compression = le32(d, 8)?;
        let len = le32(d, 12)? as usize;
        let body = d.get(16..16 + len).context("Assets.car truncated")?;
        let (w, h) = (self.width as usize, self.height as usize);
        let row = self.bytes_per_row.map(|r| r as usize).unwrap_or(w * 4);
        let pixels = match compression {
            0 => body.to_vec(),
            4 => {
                let mut out = Vec::with_capacity(row * h);
                lzfse_rust::decode_bytes(body, &mut out).context("decompressing image")?;
                out
            }
            n => bail!("{}: image compression {n} is not supported", self.name),
        };
        if row < w * 4 || pixels.len() < row * h {
            bail!("{}: image data is shorter than its size", self.name);
        }
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let p = &pixels[y * row + x * 4..y * row + x * 4 + 4];
                let a = p[3];
                let un = |c: u8| -> u8 {
                    if a == 0 {
                        0
                    } else {
                        ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8
                    }
                };
                rgba.extend_from_slice(&[un(p[2]), un(p[1]), un(p[0]), a]);
            }
        }
        Ok(Image {
            width: self.width,
            height: self.height,
            rgba,
        })
    }
}

/// A parsed `Assets.car`: facet names and their renditions.
#[derive(Debug, Clone)]
pub struct Car {
    pub facets: Vec<(String, Vec<(u32, u16)>)>,
    pub renditions: Vec<Rendition>,
}

fn le16(d: &[u8], at: usize) -> Result<u16> {
    let b = d.get(at..at + 2).context("Assets.car truncated")?;
    Ok(u16::from_le_bytes(b.try_into().unwrap()))
}

fn le32(d: &[u8], at: usize) -> Result<u32> {
    let b = d.get(at..at + 4).context("Assets.car truncated")?;
    Ok(u32::from_le_bytes(b.try_into().unwrap()))
}

impl Car {
    /// The identifier of the facet (asset) called `name`.
    pub fn identifier(&self, name: &str) -> Option<u16> {
        self.facets
            .iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, pairs)| pairs.iter().find(|(a, _)| *a == attr::IDENTIFIER))
            .map(|(_, v)| *v)
    }

    /// The renditions of the asset called `name`.
    pub fn renditions_of<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a Rendition> + 'a {
        let id = self.identifier(name);
        self.renditions
            .iter()
            .filter(move |r| id.is_some() && r.identifier() == id)
    }

    pub fn parse(data: &[u8]) -> Result<Car> {
        let bom = Bom::parse(data)?;
        let header = bom.named_block("CARHEADER")?.context("no CARHEADER")?;
        if header.get(..4) != Some(b"RATC".as_slice()) {
            bail!("bad CARHEADER");
        }
        let kfmt = bom.named_block("KEYFORMAT")?.context("no KEYFORMAT")?;
        let n = le32(kfmt, 8)? as usize;
        let attrs: Vec<u32> = (0..n)
            .map(|i| le32(kfmt, 12 + 4 * i))
            .collect::<Result<_>>()?;

        let mut facets = Vec::new();
        for (k, v) in bom.tree("FACETKEYS")? {
            let TreeKey::Bytes(name) = k else {
                bail!("bad FACETKEYS key")
            };
            let count = le16(v, 4)? as usize;
            let pairs = (0..count)
                .map(|i| Ok((le16(v, 6 + 4 * i)? as u32, le16(v, 8 + 4 * i)?)))
                .collect::<Result<_>>()?;
            facets.push((String::from_utf8_lossy(&name).into_owned(), pairs));
        }
        let mut renditions = Vec::new();
        for (k, v) in bom.tree("RENDITIONS")? {
            let TreeKey::Bytes(key) = k else {
                bail!("bad RENDITIONS key")
            };
            let key = attrs
                .iter()
                .enumerate()
                .map(|(i, a)| Ok((*a, le16(&key, 2 * i)?)))
                .collect::<Result<_>>()?;
            if v.get(..4) != Some(b"ISTC".as_slice()) {
                bail!("bad rendition header");
            }
            let name = v.get(40..168).context("Assets.car truncated")?;
            let name =
                String::from_utf8_lossy(name.split(|b| *b == 0).next().unwrap()).into_owned();
            let tlv_len = le32(v, 168)? as usize;
            let tlvs = v.get(184..184 + tlv_len).context("Assets.car truncated")?;
            let mut bytes_per_row = None;
            let mut at = 0;
            while at + 8 <= tlvs.len() {
                let (tag, len) = (le32(tlvs, at)?, le32(tlvs, at + 4)? as usize);
                if tag == 0x3ef {
                    bytes_per_row = Some(le32(tlvs, at + 8)?);
                }
                at += 8 + len;
            }
            let payload = v.get(184 + tlv_len..).unwrap_or_default().to_vec();
            let tag = v.get(184 + tlv_len..188 + tlv_len).unwrap_or_default();
            let mut tag = tag.to_vec();
            tag.reverse();
            let mut pf = v.get(24..28).context("Assets.car truncated")?.to_vec();
            pf.reverse();
            renditions.push(Rendition {
                key,
                pixel_format: String::from_utf8_lossy(&pf)
                    .trim_end_matches('\0')
                    .to_string(),
                name,
                layout: le16(v, 36)?,
                width: le32(v, 12)?,
                height: le32(v, 16)?,
                scale: le32(v, 20)?,
                data_tag: String::from_utf8_lossy(&tag).into_owned(),
                bytes_per_row,
                payload,
            });
        }
        Ok(Car { facets, renditions })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, rgba: [u8; 4]) -> Image {
        Image {
            width: w,
            height: h,
            rgba: rgba.repeat((w * h) as usize),
        }
    }

    #[test]
    fn writes_and_reads_a_catalog() {
        let mut b = CarBuilder::new("15.0", "ios", "banane");
        b.add_color(
            "BrandColor",
            vec![(Idiom::Universal, [1.0, 0.5, 0.25, 1.0])],
        );
        b.add_image(
            "Logo",
            (1..=3)
                .map(|s| ImageVariant {
                    scale: s,
                    idiom: Idiom::Universal,
                    file_name: format!("logo@{s}x.png"),
                    image: solid(10 * s as u32, 10 * s as u32, [255, 0, 0, 128]),
                })
                .collect(),
        );
        b.add_app_icon(
            "AppIcon",
            [Idiom::Phone, Idiom::Pad]
                .into_iter()
                .map(|idiom| ImageVariant {
                    scale: 1,
                    idiom,
                    file_name: "icon.png".into(),
                    image: solid(64, 64, [0, 0, 255, 255]),
                })
                .collect(),
        );
        let car = Car::parse(&b.build().unwrap()).unwrap();
        let names: Vec<&str> = car.facets.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(names, vec!["AppIcon", "BrandColor", "Logo"]);
        assert_eq!(car.renditions.len(), 1 + 3 + 4);
        let logo2 = car
            .renditions
            .iter()
            .find(|r| r.name == "logo@2x.png")
            .unwrap();
        assert_eq!(
            (logo2.width, logo2.scale, logo2.data_tag.as_str()),
            (20, 200, "CELM")
        );
        assert_eq!(logo2.pixel_format, "ARGB");
        let color = car
            .renditions
            .iter()
            .find(|r| r.name == "BrandColor")
            .unwrap();
        assert_eq!(
            (color.layout, color.data_tag.as_str()),
            (LAYOUT_COLOR, "COLR")
        );
        assert_eq!(color.color().unwrap(), (1, [1.0, 0.5, 0.25, 1.0]));
        let img = logo2.image().unwrap();
        assert_eq!((img.width, img.height), (20, 20));
        // Premultiplied storage loses a little precision at alpha 128.
        assert_eq!(&img.rgba[..4], &[255, 0, 0, 128]);
        assert_eq!(car.renditions_of("Logo").count(), 3);
        assert_eq!(car.renditions_of("Nope").count(), 0);
        assert_eq!(
            car.renditions
                .iter()
                .filter(|r| r.data_tag == "MSIS")
                .count(),
            2
        );
    }

    #[test]
    fn premultiplies_and_pads_rows() {
        let (row, px) = solid(3, 1, [200, 100, 50, 128]).bgra_premultiplied();
        assert_eq!(row, 32);
        assert_eq!(&px[..4], &[25, 50, 100, 128]);
    }
}
