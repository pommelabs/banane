//! `derq`: converts entitlements between XML plists and the DER form code
//! signatures carry since iOS 15, as Swift Build's ProcessProductPackagingDER
//! step runs it (`derq query -f xml -i X.xcent -o X.xcent.der --raw`), with
//! apple-codesign's encoder.

use anyhow::{anyhow, bail, Context, Result};

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut input = None;
    let mut output = None;
    let mut from = "xml".to_string();
    let mut to_xml = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "query" | "--raw" => {}
            "-i" => {
                i += 1;
                input = args.get(i).cloned();
            }
            "-o" => {
                i += 1;
                output = args.get(i).cloned();
            }
            "-f" => {
                i += 1;
                from = args.get(i).cloned().unwrap_or_default();
            }
            "--xml" => to_xml = true,
            a => bail!("derq: unsupported argument {a}"),
        }
        i += 1;
    }
    let input = input.ok_or_else(|| anyhow!("derq: -i FILE is required"))?;
    let data = std::fs::read(&input).with_context(|| format!("reading {input}"))?;
    let out = if from == "der" || (to_xml && from != "xml") {
        let v = apple_codesign::plist_der::der_decode_plist(&data).map_err(|e| anyhow!("{e}"))?;
        let mut buf = Vec::new();
        v.to_writer_xml(&mut buf)?;
        buf
    } else {
        let v = plist::Value::from_reader(std::io::Cursor::new(&data))
            .with_context(|| format!("reading {input}"))?;
        apple_codesign::plist_der::der_encode_plist(&v).map_err(|e| anyhow!("{e}"))?
    };
    match output.as_deref() {
        Some("-") | None => {
            use std::io::Write;
            std::io::stdout().write_all(&out)?;
        }
        Some(o) => std::fs::write(o, out)?,
    }
    Ok(0)
}
