//! Compiles the test shaders with the clang on PATH (skipped without one)
//! and checks the AIR and metallib against what Xcode writes for them. The
//! shaders were also checked on a Mac with `tests/mac/check.swift`: Metal
//! loads the libraries, and they render and compute the same bytes as
//! Xcode's.

use msl::front::Stage;
use std::path::{Path, PathBuf};
use std::process::Command;

fn clang() -> Option<PathBuf> {
    let ok = Command::new("clang")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    ok.then(|| PathBuf::from("clang"))
}

fn compile(name: &str, triple: &str) -> Option<msl::Compiled> {
    let clang = clang()?;
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/shaders");
    let opts = msl::Options {
        clang,
        cache: std::env::temp_dir().join(format!("banane-msl-test-{}", std::process::id())),
        include_dirs: vec![],
        defines: vec![],
        preprocess_args: vec![],
        target: msl::parse_target(triple).unwrap(),
        keep_temps: None,
    };
    Some(msl::compile_file(&dir.join(name), &opts).unwrap())
}

/// Disassembles with llvm-dis when it is installed, which checks the
/// bitcode is well formed. (Strings in bitcode aren't stored as bytes, so
/// the checks need it.)
fn llvm_dis(bitcode: &[u8]) -> Option<String> {
    let dir = std::env::temp_dir().join(format!("banane-msl-dis-{}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let f = dir.join(format!("{}.bc", bitcode.len()));
    std::fs::write(&f, bitcode).ok()?;
    let out = Command::new("llvm-dis")
        .arg(&f)
        .arg("-o")
        .arg("-")
        .output()
        .ok()?;
    assert!(
        out.status.success(),
        "llvm-dis: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8(out.stdout).unwrap())
}

#[test]
fn probe_matches_xcode_conventions() {
    let Some(c) = compile("probe.metal", "air64-apple-ios14.0") else {
        return;
    };
    let names: Vec<(&str, Stage)> = c
        .functions
        .iter()
        .map(|f| (f.info.name.as_str(), f.info.stage))
        .collect();
    assert_eq!(
        names,
        [
            ("probe_vs", Stage::Vertex),
            ("probe_fs", Stage::Fragment),
            ("probe_k", Stage::Kernel)
        ]
    );
    assert_eq!(
        c.functions[0].info.vertex_attributes,
        [
            ("p".to_string(), 0, "float2".to_string()),
            ("c".to_string(), 1, "float4".to_string())
        ]
    );
    let Some(ll) = llvm_dis(&c.bitcode) else {
        return;
    };
    for s in [
        "air64_v23-apple-ios14.0.0",
        "air.vertex_input",
        "generated(2uvDv2_f)",
        "user(mycol)",
        "air.point_size",
        "air.depth_qualifier",
        "air.front_facing",
        "texture2d<half, read>",
        "metal::_atomic",
        "air.sample_texture_2d.v4f32",
        "air.read_texture_2d.v4f16",
        "air.write_texture_2d.v4f32",
        "air.atomic.global.add.u.i32",
        "air.wg.barrier",
    ] {
        assert!(ll.contains(s), "{s} missing from the AIR");
    }
    {
        // AIR 2.3's sample: nine arguments, colour and residency returned.
        assert!(ll.contains("declare { <4 x float>, i8 } @air.sample_texture_2d.v4f32(ptr addrspace(1), ptr addrspace(2), <2 x float>, i1, <2 x i32>, i1, float, float, i32)"), "{ll}");
        assert!(ll.contains("declare void @air.wg.barrier(i32, i32)"));
        assert!(ll.contains("@air.atomic.global.add.u.i32(ptr addrspace(1) %"));
        assert!(ll.contains("define <{ <4 x float>, <4 x half>, float }> @probe_fs("));
        assert!(ll.contains("!{!\"air.render_target\", i32 1, i32 0, !\"air.arg_type_name\", !\"half4\", !\"air.arg_name\", !\"c1\"}"));
        for f in &c.functions {
            let one = llvm_dis(&f.module).unwrap();
            assert!(one.contains(&format!("@{}(", f.info.name)));
            assert_eq!(one.matches("\ndefine ").count(), 1, "{one}");
        }
    }
}

#[test]
fn quad_matches_xcode_conventions() {
    let Some(c) = compile("quad.metal", "air64-apple-ios14.0") else {
        return;
    };
    if let Some(ll) = llvm_dis(&c.bitcode) {
        assert!(ll.contains("!{i32 0, i32 8, i32 0, !\"float2\", !\"position\", i32 8, i32 8, i32 0, !\"float2\", !\"uv\"}"), "{ll}");
        assert!(ll.contains("generated(6opaqueb)"));
        assert!(ll.contains("define <{ <4 x float>, <2 x float>, i1 }> @quad_vertex(i32 %0, ptr addrspace(2) %1"), "{ll}");
        assert!(ll.contains("define <4 x float> @quad_fragment(<4 x float> %0, <2 x float> %1, i1 %2, ptr addrspace(1) %3, ptr addrspace(2) %4, ptr addrspace(2) %5)"));
        assert!(ll.contains(
            "!{!\"air.render_target\", i32 0, i32 0, !\"air.arg_type_name\", !\"float4\"}"
        ));
        assert!(ll.contains("!\"air.buffer\", !\"air.buffer_size\", i32 64, !\"air.location_index\", i32 2, i32 1, !\"air.read\""));
        assert!(!ll.contains("alloca"));
    }
}

#[test]
fn air_files_record_their_target() {
    let Some(c) = compile("quad.metal", "air64-apple-ios15.0-simulator") else {
        return;
    };
    let air = c.air_file().unwrap();
    assert_eq!(
        msl::metallib::air_target(&air).unwrap().as_deref(),
        Some("air64-apple-ios15.0-simulator")
    );
    assert_eq!(msl::metallib::read_air(&air).unwrap().len(), 2);
}

#[test]
fn unsuffixed_literals_are_float() {
    let Some(c) = compile("literals.metal", "air64-apple-ios14.0") else {
        return;
    };
    if let Some(ll) = llvm_dis(&c.bitcode) {
        assert!(ll.contains("@air.fast_fract.f32"), "{ll}");
        assert!(!ll.contains("double"), "{ll}");
    }
}

#[test]
fn metallib_layouts() {
    let Some(c) = compile("probe.metal", "air64-apple-ios14.0") else {
        return;
    };
    let air = c.air_file().unwrap();
    let fns = msl::metallib::read_air(&air).unwrap();
    assert_eq!(fns.len(), 3);
    // The .air file stays bitcode LLVM reads: the per-function modules are
    // in a block of their own, which it skips.
    if let Some(ll) = llvm_dis(&air) {
        assert_eq!(ll.matches("\ndefine ").count(), 3);
    }

    // iOS: the layout Xcode writes for an iOS 14 deployment target.
    let ios =
        msl::metallib::write(&fns, &msl::parse_target("air64-apple-ios14.0").unwrap()).unwrap();
    assert_eq!(
        &ios[..16],
        b"MTLB\x01\x00\x02\x00\x05\x00\x00\x00\x00\x00\x00\x00"
    );
    let u64_at = |d: &[u8], o: usize| u64::from_le_bytes(d[o..o + 8].try_into().unwrap());
    assert_eq!(u64_at(&ios, 16), ios.len() as u64);
    assert_eq!(u64_at(&ios, 24), 88);
    // Function list, then the empty extended header.
    let list_end = 88 + 4 + u64_at(&ios, 32) as usize;
    assert_eq!(&ios[list_end..list_end + 4], b"ENDT");
    assert_eq!(u64_at(&ios, 40), list_end as u64 + 4);
    // probe_vs's public metadata: its vertex attributes.
    let public = u64_at(&ios, 40) as usize;
    assert_eq!(
        &ios[public..public + 34],
        b"\x1e\x00\x00\x00VATT\x0a\x00\x02\x00p\x00\x00\x80c\x00\x01\x80VATY\x04\x00\x02\x00\x04\x06ENDT"
    );
    // Each module starts with the bitcode wrapper.
    let bitcode = u64_at(&ios, 72) as usize;
    assert_eq!(&ios[bitcode..bitcode + 4], &[0xde, 0xc0, 0x17, 0x0b]);

    // macOS: format 2.7, which macOS requires.
    let mac =
        msl::metallib::write(&fns, &msl::parse_target("air64-apple-macosx14.0").unwrap()).unwrap();
    assert_eq!(
        &mac[..16],
        b"MTLB\x01\x80\x02\x00\x07\x00\x00\x81\x0e\x00\x00\x00"
    );
    let public = u64_at(&mac, 40) as usize;
    assert_eq!(&mac[public..public + 8], b"\x22\x00\x00\x00VATT");
    let list_end = 88 + 4 + u64_at(&mac, 32) as usize;
    assert_eq!(&mac[list_end..list_end + 4], b"UUID");

    // iOS Simulator: as Xcode writes it for an iOS 15 deployment target.
    let sim = msl::metallib::write(
        &fns,
        &msl::parse_target("air64-apple-ios15.0-simulator").unwrap(),
    )
    .unwrap();
    assert_eq!(
        &sim[..16],
        b"MTLB\x01\x00\x02\x00\x06\x00\x00\x87\x0f\x00\x00\x00"
    );
    assert_eq!(u64_at(&sim, 16), sim.len() as u64);
    let list_end = 88 + 4 + u64_at(&sim, 32) as usize;
    assert_eq!(&sim[list_end..list_end + 4], b"UUID");
    // Empty private metadata counts its own size field.
    let private = u64_at(&sim, 56) as usize;
    assert_eq!(&sim[private..private + 8], b"\x08\x00\x00\x00ENDT");
    // Modules are padded to 16 bytes.
    assert_eq!(u64_at(&sim, 80) % 16, 0);
}

#[test]
fn targets() {
    let t = msl::parse_target("air64-apple-ios12.0").unwrap();
    assert_eq!(t.triple(), "air64_v23-apple-ios14.0.0");
    let t = msl::parse_target("air64-apple-ios17.2-simulator").unwrap();
    assert_eq!(t.triple(), "air64_v23-apple-ios17.2.0-simulator");
    let t = msl::parse_target("air64-apple-macosx10.15").unwrap();
    assert_eq!(t.triple(), "air64_v23-apple-macosx11.0.0");
    assert!(msl::parse_target("x86_64-apple-ios14.0").is_err());
}
