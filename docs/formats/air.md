# Metal: AIR and metallib

banane compiles Metal Shading Language (`.metal`) to AIR and links AIR into
`.metallib` files without Apple's tools: `banane metal` and `banane
metallib` (crate `msl`). This page records the formats as banane writes
them. Everything here comes from public documentation, open-source
projects and what Xcode's compiler writes for our own test shaders
(`crates/msl/tests/shaders`); no Apple SDK or toolchain files were used.

## Pipeline

1. `clang -E` expands the user's includes and macros, with empty stand-ins
   for `<metal_stdlib>` and `<simd/simd.h>`. `-MMD`/`-MF` and
   `-serialize-diagnostics` go to this pass, which sees the source as
   written.
2. The front end (`front.rs`) rewrites MSL into C++: it removes `[[...]]`
   attributes (reading what entry points need from them), erases address
   space keywords, turns `float4(...)` into `__metal::make<float4>(...)`,
   and generates an `extern "C"` wrapper per entry point with one parameter
   per buffer, texture, sampler, built-in and `[[stage_in]]` member, and an
   out-pointer per output. Expressions clang must evaluate (buffer slots,
   `sizeof`, member offsets) become `__air_probe_N` constants.
3. clang compiles the C++ for `spir64` at `-O2 -ffast-math` against
   banane's Metal headers (`crates/msl/include`), whose functions are
   declared with their AIR intrinsic names (`air.fast_sin.f32` and so on).
4. `ll.rs` reads clang's textual IR; `air.rs` turns each wrapper into an
   AIR entry point and lowers LLVM intrinsics and float conversions to
   AIR's; `typed.rs` gives every pointer an address space and pointee
   type; `bitcode.rs` writes typed-pointer bitcode.

Address spaces are erased in the source because clang's C++ can't copy a
struct out of an `address_space` qualified pointer. They come back from
the entry points: thread 0, device 1, constant 2, threadgroup 3.
Program-scope `constant` variables live in address space 2.

## AIR

AIR is LLVM bitcode with typed pointers (`POINTER` type records, not
`OPAQUE_POINTER`), in a bitcode wrapper (magic `0x0B17C0DE`, offset 20,
cputype `0xffffffff`). Textures and samplers are named opaque structs:
`%struct._texture_2d_t addrspace(1)*`, `%struct._sampler_t addrspace(2)*`.

banane writes AIR 2.3 for Metal 2.3, the version Xcode uses for an iOS 14
deployment target, with the deployment target in the triple:
`air64_v23-apple-ios14.0.0`, `air64_v23-apple-ios17.0.0-simulator`,
`air64_v23-apple-macosx14.0.0`. Older deployment targets are raised to
iOS 14 / macOS 11.

Entry points return their outputs: a packed struct (`<{ <4 x float>, <2 x
float>, i1 }>`), or the value itself for a single unnamed output. A `bool`
output is `i1`. Arguments are the buffers, textures, samplers, built-ins
and stage-in members in source order.

Intrinsics in AIR 2.3, as Xcode writes them:

| | |
|---|---|
| sample | `{ <4 x T>, i8 } @air.sample_texture_2d.v4T(tex, smp, <2 x float>, i1 true, <2 x i32> offset, i1 is_lod, float bias_or_lod, float min_lod_clamp, i32 0)` |
| read | `{ <4 x T>, i8 } @air.read_texture_2d.v4T(tex, <2 x i32>, i32 lod, i32 1)` |
| write | `void @air.write_texture_2d.v4T(tex, <2 x i32>, <4 x T>, i32 lod, i32 2)` |
| barrier | `void @air.wg.barrier(i32 mem_flags, i32 1)` |
| atomics | `i32 @air.atomic.global.add.u.i32(i32 addrspace(1)*, i32, i32 order, i32 scope 2, i1 true)`; `local` for threadgroup memory |
| conversions | `air.convert.f.v4f32.f.v4f16`, `air.convert.u.v2i32.f.v2f32`, ... |

The `i8` returned with a texel is residency; the colour is `extractvalue
0`. AIR 2.9 (iOS 27) adds arguments to read, atomics and the barrier.

Metadata:

- `!air.vertex`, `!air.fragment`, `!air.kernel`: `!{fn, !{outputs},
  !{arguments}}`. Each argument starts with its index and kind
  (`air.buffer`, `air.texture`, `air.sampler`, `air.vertex_id`,
  `air.vertex_input`, `air.fragment_input`, `air.position`, ...), and ends
  with `air.arg_type_name` and `air.arg_name`. Buffers carry
  `air.location_index slot 1`, `air.read` or `air.read_write`,
  `air.buffer_size` for references, `air.struct_type_info` for structs
  (offset, size, 0, type, name per member; `metal::_atomic` with member
  `__s` for atomics), and `air.arg_type_size` / `air.arg_type_align_size`.
- Varyings without `[[user(...)]]` are named `generated(<len><name><Itanium
  type>)`, e.g. `generated(17textureCoordinateDv2_f)`. Fragment inputs are
  `air.center, air.perspective`, or `air.flat` for integers and bools.
- Outputs: `air.position`, `air.vertex_output`, `air.point_size`,
  `air.render_target index 0`, `air.depth, air.depth_qualifier, air.any`.
- Module flags (`air.max_device_buffers` 31 and so on),
  `!air.compile_options` (denorms disabled, fast math, framebuffer fetch),
  `!air.version`, `!air.language_version`, `!air.source_file_name`.

## .air files

`banane metal -c` writes the module with every entry point, which LLVM's
tools read as usual. After it, in a top-level bitcode block of its own (id
186, which LLVM skips), it keeps each entry point's own module, its stage
and its vertex attributes: a metallib holds one module per function, and
`banane metallib` takes them from there instead of splitting bitcode.

## metallib

A header, a function list, per-function public and private metadata, and
one bitcode module per function, padded to 4 bytes. All integers are little
endian.

```text
header (88 bytes)  "MTLB", u16 platform, u16 major, u16 minor (file format),
                   u8 type (0), u8 OS, u16 OS major, u16 OS minor,
                   u64 file size,
                   u64 offset, u64 size of: function list, public metadata,
                   private metadata, bitcode
function list      u32 count; per function a u32 size (counting itself)
                   and tags; then the extended header's tags
```

A tag is a four-character code and a u16 payload size. Function tags:
`NAME` (NUL-terminated), `TYPE` (0 vertex, 1 fragment, 2 kernel), `HASH`
(SHA-256 of the module), `MDSZ` (u64 module size, padded), `OFFT` (u64
offsets into public metadata, private metadata and bitcode), `VERS` (u16
AIR major, minor, language major, minor), `ENDT`. Public metadata of a
vertex function with stage-in attributes has `VATT` (u16 count, then per
attribute a NUL-terminated name and u16 index with bit 15 set) and `VATY`
(u16 count, then one `MTLDataType` byte each).

Three layouts, as Xcode writes them:

| | iOS | iOS Simulator | macOS |
|---|---|---|---|
| platform | 0x0001 | 0x0001 | 0x8001 |
| file format | 2.5 | 2.6 | 2.7 |
| OS, version | 0, 0.0 | 0x87, deployment target | 0x81, deployment target |
| `MDSZ` | before `OFFT` | after `VERS` | after `VERS` |
| metadata sizes | count what follows | count themselves | count themselves |
| extended header | `ENDT` | `UUID`, `ENDT` | `UUID`, `ENDT` |
| module padding | 4 bytes | 16 bytes | 4 bytes |

macOS refuses the iOS layout. The iOS Simulator loads both its own layout
and the iOS one: hello-metal (conformance) renders and computes
identically in it with either banane's or Xcode's library. Xcode's macOS libraries also carry
reflection data (`RLST`, `RFLT`); Metal loads libraries without it.

## Checking

`crates/msl/tests/compile.rs` checks the AIR and metallib layout (with
`llvm-dis` when installed). `crates/msl/tests/mac/check.swift` loads
libraries with Metal on a Mac, builds every pipeline, renders and computes
with the test shaders, and compares the bytes with a library Xcode built.
On an M-series Mac banane's libraries for CocoaSpice's shaders and the
probe render and compute byte-identically to Xcode's.

## Gaps

Only `texture2d` among texture types; no function constants, argument
buffers, indirect command buffers, SIMD-group functions, tessellation,
mesh shaders, ray tracing or raster order groups; no function calls that
survive inlining. Unsupported constructs fail with an error rather than
miscompile. Devices before iOS 14 are not targeted.
