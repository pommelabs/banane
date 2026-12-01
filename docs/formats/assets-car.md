# Assets.car

Notes on the compiled asset catalog format, for `crates/assets-car`. They come
from public reverse-engineering write-ups (Timac's "Reverse engineering the
.car file format", 2018, and the `osxbom` reimplementation of `lsbom`) and from
observing Xcode's output for our own inputs (conformance
`apps/hello-assets/reference/`). No Apple code or SDK files were used.

## Container: BOM

Big-endian throughout.

- Header (512 bytes, mostly zero): `"BOMStore"`, version `1`, number of
  non-null blocks, index offset, index length, vars offset, vars length.
- Blocks follow the header, each aligned to 16 bytes. Block 0 is null.
- Vars: count, then for each `{u32 block, u8 name length, name}`.
- Index: capacity (a multiple of 256), then `{u32 address, u32 length}` per
  block number, then an empty free list (20 zero bytes).
- A tree var points at a `"tree"` block: version `1`, child block, node size,
  entry count, and a flag byte that is `1` when keys are stored inline (as
  numbers) instead of as block references. The child is a node: `u16 isLeaf`,
  `u16 count`, `u32 forward`, `u32 backward`, then `count` pairs of
  `{u32 value block, u32 key block}`. banane writes a single leaf, growing the
  node size to fit.

## Catalog

Everything inside a block is little-endian. Four-character codes are stored
as little-endian integers, so `'CTAR'` appears as the bytes `RATC`.

| Var | Contents |
| --- | --- |
| `CARHEADER` | 436 bytes: `RATC`, CoreUI version (1011), storage version (17), timestamp, rendition count, two version strings (128 and 256 bytes), UUID, checksum, schema version 2, colour space 1, key semantics 2 |
| `EXTENDED_METADATA` | `META` plus four 256-byte strings: thinning arguments, deployment target, platform (`ios`), authoring tool |
| `KEYFORMAT` | `tmfk`, version 0, count, then attribute numbers. Xcode 27 uses appearance (7), localization (13), scale (12), idiom (15), subtype (16), dimension2 (9), identifier (17), element (1), part (2) |
| `APPEARANCEKEYS` | tree: `UIAppearanceAny` → `u16 0` |
| `FACETKEYS` | tree: asset name → `{u16 0, u16 0, u16 count, (u16 attribute, u16 value)…}` with element 85, the part, and a 16-bit identifier |
| `RENDITIONS` | tree: rendition key (one `u16` per key format attribute) → rendition. Sorted by the raw key bytes |
| `BITMAPKEYS` | inline-key tree: identifier → `{1, 0, 40, 9, mask per attribute}`; each mask has bit *n* set when some rendition uses value *n* (all ones for appearance, identifier, element and part) |

Parts: 181 image, 217 colour, 218 app icon multisize set, 220 app icon image.
Idioms: 0 universal, 1 phone, 2 pad.

### Renditions

A 184-byte `ISTC` header: version 1, flags (`0x10` for images with alpha),
width, height, scale × 100, pixel format (`ARGB`, stored as `BGRA`), colour
space, then metadata (modification time, `u16` layout, name in 128 bytes),
then TLV length, `1`, `0`, payload length. TLVs follow (`u32 tag`, `u32 length`,
value), then the payload.

- Images (layout 12): TLVs slices `0x3e9`, metrics `0x3eb`, blend mode and
  opacity `0x3ec`, EXIF orientation `0x3ee`, bytes per row `0x3ef` (width × 4
  rounded up to 32). Payload `MLEC`: version, compression (0 none, 4 LZFSE),
  length, then premultiplied BGRA rows. Xcode itself uses `deepmap2` (11) and
  chunked LZFSE (`KCBC`, version 3); CoreUI also reads the simple forms banane
  writes.
- Colours (layout `0x3f1`): payload `RLOC`: version 1, colour space 1 (sRGB),
  component count, components as doubles holding float values.
- App icon sets (layout `0x3f2`): payload `SISM`: version 1, count, then
  `{width, height, u16 index, u16 0}`. Each image is a separate rendition with
  dimension2 = index.

App icons also produce loose `AppIcon60x60@2x.png` and
`AppIcon76x76@2x~ipad.png` files and `CFBundleIcons`/`CFBundleIcons~ipad`
Info.plist entries.

## Reading

`Car::parse` lists facets and renditions; `Rendition::color` and
`Rendition::image` decode colour and image payloads for pomme. Images in
banane's forms (`MLEC` with compression 0 or 4) decode; Xcode's `deepmap2` and
`KCBC` forms do not yet.

Known differences from Xcode: banane's app icon renditions read back as not
opaque in `assetutil`, and compression differs. Neither changes what the app
shows.
