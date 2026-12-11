//! `mslc in.metal out.air [-I dir]... [--target ios14.0|macosx11.0] [--keep]`
use anyhow::Result;
use std::path::PathBuf;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mut input = None;
    let mut output = None;
    let mut incs = Vec::new();
    let mut target = "ios14.0".to_string();
    let mut keep = false;
    while let Some(a) = args.next() {
        match a.as_str() {
            "-I" => incs.push(PathBuf::from(args.next().unwrap())),
            "--target" => target = args.next().unwrap(),
            "--keep" => keep = true,
            _ if input.is_none() => input = Some(PathBuf::from(a)),
            _ => output = Some(PathBuf::from(a)),
        }
    }
    let output = output.unwrap();
    let opts = msl::Options {
        clang: "clang".into(),
        cache: std::env::temp_dir().join("banane-msl"),
        include_dirs: incs,
        defines: vec![],
        preprocess_args: vec![],
        target: msl::parse_target(&format!("air64-apple-{target}"))?,
        keep_temps: keep.then(|| output.clone()),
    };
    let c = msl::compile_file(input.as_ref().unwrap(), &opts)?;
    std::fs::write(&output, c.air_file()?)?;
    for f in &c.functions {
        eprintln!("{:?} {}", f.info.stage, f.info.name);
    }
    let fns = msl::metallib::read_air(&std::fs::read(&output)?)?;
    let lib = msl::metallib::write(&fns, &opts.target)?;
    std::fs::write(output.with_extension("metallib"), lib)?;
    Ok(())
}
