//! Asset catalog compilation (`.xcassets` to `Assets.car`), shared by the
//! `actool` tool and `xcodebuild`.

use anyhow::{anyhow, bail, Context, Result};
use assets_car::{CarBuilder, Idiom, Image, ImageVariant};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// What to compile and for which devices.
#[derive(Debug, Clone)]
pub struct Options {
    pub catalogs: Vec<PathBuf>,
    pub output_dir: PathBuf,
    pub platform: String,
    pub deployment_target: String,
    pub app_icon: Option<String>,
    pub accent_color: Option<String>,
    /// `iphone`, `ipad`.
    pub target_devices: Vec<String>,
}

/// What a compile produced.
#[derive(Debug, Default)]
pub struct Output {
    /// Files written into the output directory.
    pub files: Vec<PathBuf>,
    /// Keys to merge into the app's Info.plist.
    pub info_plist: plist::Dictionary,
    /// Problems that stop the catalog compiling as Xcode would. Each is a
    /// (subject, message) pair, reported as a gap by the caller.
    pub unsupported: Vec<(String, String)>,
}

#[derive(Debug)]
struct IconImage {
    idiom: Idiom,
    /// Size in points.
    size: f32,
    scale: u16,
    image: Image,
    file: String,
}

pub fn compile(o: &Options) -> Result<Output> {
    let mut out = Output::default();
    let mut car = CarBuilder::new(
        &o.deployment_target,
        "ios",
        &format!("banane-{}", env!("CARGO_PKG_VERSION")),
    );
    if std::env::var("BANANE_CAR_COMPRESSION").as_deref() == Ok("none") {
        car.compression = assets_car::Compression::None;
    }
    let mut icons: Vec<(String, Vec<IconImage>)> = Vec::new();
    let mut colors_found = Vec::new();
    for cat in &o.catalogs {
        walk(cat, "", &mut car, &mut icons, &mut colors_found, &mut out)
            .with_context(|| format!("compiling {}", cat.display()))?;
    }
    std::fs::create_dir_all(&o.output_dir)?;

    let phone = o.target_devices.is_empty() || o.target_devices.iter().any(|d| d == "iphone");
    let pad = o.target_devices.iter().any(|d| d == "ipad");
    if let Some(name) = &o.app_icon {
        match icons.into_iter().find(|(n, _)| n == name) {
            Some((name, images)) => {
                let variants = app_icon(&name, images, phone, pad, o, &mut out)?;
                car.add_app_icon(&name, variants);
            }
            None => out.unsupported.push((
                "missing app icon".into(),
                format!(
                    "none of the input asset catalogs contains an app icon set named \"{name}\""
                ),
            )),
        }
    }
    if let Some(name) = &o.accent_color {
        if colors_found.contains(name) {
            out.info_plist
                .insert("NSAccentColorName".into(), name.clone().into());
        }
    }
    if !car.is_empty() {
        let path = o.output_dir.join("Assets.car");
        std::fs::write(&path, car.build()?)?;
        out.files.push(path);
    }
    Ok(out)
}

fn contents(dir: &Path) -> Result<Value> {
    let p = dir.join("Contents.json");
    if !p.exists() {
        return Ok(Value::Null);
    }
    let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", p.display()))
}

fn walk(
    dir: &Path,
    namespace: &str,
    car: &mut CarBuilder,
    icons: &mut Vec<(String, Vec<IconImage>)>,
    colors: &mut Vec<String>,
    out: &mut Output,
) -> Result<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    entries.sort();
    for p in entries {
        let file = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let Some((stem, ext)) = file
            .rsplit_once('.')
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .or(Some((file.clone(), String::new())))
        else {
            continue;
        };
        let name = format!("{namespace}{stem}");
        match ext.as_str() {
            "imageset" => image_set(&p, &name, car, out)?,
            "colorset" => {
                if color_set(&p, &name, car, out)? {
                    colors.push(name);
                }
            }
            "appiconset" => icons.push((name, icon_set(&p)?)),
            "" => {
                let c = contents(&p)?;
                let ns = c["properties"]["provides-namespace"]
                    .as_bool()
                    .unwrap_or(false);
                let inner = if ns {
                    format!("{name}/")
                } else {
                    namespace.to_string()
                };
                walk(&p, &inner, car, icons, colors, out)?;
            }
            other => out.unsupported.push((
                format!("asset type .{other}"),
                format!(
                    "{} (.{other} assets are not supported by banane yet)",
                    p.display()
                ),
            )),
        }
    }
    Ok(())
}

fn load_image(path: &Path) -> Result<Image> {
    let img = image::open(path)
        .with_context(|| format!("reading image {}", path.display()))?
        .into_rgba8();
    Ok(Image {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    })
}

fn idiom_of(entry: &Value) -> Option<Idiom> {
    Idiom::from_name(entry["idiom"].as_str().unwrap_or("universal"))
}

fn image_set(dir: &Path, name: &str, car: &mut CarBuilder, out: &mut Output) -> Result<()> {
    let c = contents(dir)?;
    let mut variants = Vec::new();
    for e in c["images"].as_array().into_iter().flatten() {
        let Some(file) = e["filename"].as_str() else {
            continue;
        };
        if e.get("appearances").is_some() {
            // Dark mode and other appearance variants are not stored yet;
            // the default appearance is used everywhere.
            continue;
        }
        let Some(idiom) = idiom_of(e) else { continue };
        if !matches!(idiom, Idiom::Universal | Idiom::Phone | Idiom::Pad) {
            continue;
        }
        let lower = file.to_ascii_lowercase();
        if !(lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg")) {
            out.unsupported.push((
                "image format".into(),
                format!(
                    "{}: only PNG and JPEG images are supported by banane yet",
                    dir.join(file).display()
                ),
            ));
            continue;
        }
        let scale = match e["scale"].as_str() {
            Some(s) => s.trim_end_matches('x').parse::<u16>().unwrap_or(1),
            None => 1,
        };
        variants.push(ImageVariant {
            scale,
            idiom,
            file_name: file.to_string(),
            image: load_image(&dir.join(file))?,
        });
    }
    if !variants.is_empty() {
        car.add_image(name, variants);
    }
    Ok(())
}

/// A colour component as written in Contents.json: `0.5`, `128` or `0x80`.
fn component(v: &Value) -> Option<f64> {
    let s = match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u8::from_str_radix(hex, 16).ok().map(|b| b as f64 / 255.0);
    }
    if s.contains('.') {
        return s.parse().ok();
    }
    let n: f64 = s.parse().ok()?;
    Some(if n > 1.0 { n / 255.0 } else { n })
}

/// Returns whether the set defines a colour.
fn color_set(dir: &Path, name: &str, car: &mut CarBuilder, out: &mut Output) -> Result<bool> {
    let c = contents(dir)?;
    let mut colors = Vec::new();
    for e in c["colors"].as_array().into_iter().flatten() {
        if e.get("appearances").is_some() {
            continue;
        }
        let Some(color) = e.get("color") else {
            continue;
        };
        let Some(idiom) = idiom_of(e) else { continue };
        let space = color["color-space"].as_str().unwrap_or("srgb");
        if !matches!(
            space,
            "srgb" | "extended-srgb" | "display-p3" | "gray-gamma-22" | "extended-gray"
        ) {
            out.unsupported.push((
                format!("color space {space}"),
                format!(
                    "{}: color space {space} is not supported by banane yet",
                    dir.display()
                ),
            ));
            continue;
        }
        let comp = &color["components"];
        let rgba = if space.contains("gray") {
            let w = component(&comp["white"]).unwrap_or(0.0);
            [w, w, w, component(&comp["alpha"]).unwrap_or(1.0)]
        } else {
            [
                component(&comp["red"]).unwrap_or(0.0),
                component(&comp["green"]).unwrap_or(0.0),
                component(&comp["blue"]).unwrap_or(0.0),
                component(&comp["alpha"]).unwrap_or(1.0),
            ]
        };
        colors.push((idiom, rgba));
    }
    if colors.is_empty() {
        return Ok(false);
    }
    car.add_color(name, colors);
    Ok(true)
}

fn icon_set(dir: &Path) -> Result<Vec<IconImage>> {
    let c = contents(dir)?;
    let mut out = Vec::new();
    for e in c["images"].as_array().into_iter().flatten() {
        let Some(file) = e["filename"].as_str() else {
            continue;
        };
        if e.get("appearances").is_some() {
            continue;
        }
        if let Some(p) = e["platform"].as_str() {
            if p != "ios" {
                continue;
            }
        }
        let Some(idiom) = idiom_of(e) else { continue };
        let size: f32 = e["size"]
            .as_str()
            .and_then(|s| s.split('x').next())
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow!("{}: icon entry without a size", dir.display()))?;
        let scale = e["scale"]
            .as_str()
            .and_then(|s| s.trim_end_matches('x').parse().ok())
            .unwrap_or(1);
        out.push(IconImage {
            idiom,
            size,
            scale,
            image: load_image(&dir.join(file))?,
            file: file.to_string(),
        });
    }
    Ok(out)
}

fn resized(img: &Image, px: u32) -> Image {
    if img.width == px && img.height == px {
        return img.clone();
    }
    let buf =
        image::RgbaImage::from_raw(img.width, img.height, img.rgba.clone()).expect("image size");
    let r = image::imageops::resize(&buf, px, px, image::imageops::FilterType::Lanczos3);
    Image {
        width: px,
        height: px,
        rgba: r.into_raw(),
    }
}

fn size_name(size: f32) -> String {
    if size.fract() == 0.0 {
        format!("{}", size as u32)
    } else {
        format!("{size}")
    }
}

/// Writes the loose icon files the system uses outside CoreUI and returns
/// the icon's renditions for the catalog.
fn app_icon(
    name: &str,
    images: Vec<IconImage>,
    phone: bool,
    pad: bool,
    o: &Options,
    out: &mut Output,
) -> Result<Vec<ImageVariant>> {
    let mut variants = Vec::new();
    // (idiom, points, scale, image) of the icons the home screen uses.
    let mut loose: Vec<(Idiom, f32, u16, Image)> = Vec::new();
    let single = images.iter().find(|i| i.idiom == Idiom::Universal);
    if let Some(src) = single {
        // A single 1024-point icon: the system scales it, and the loose
        // icons are derived from it.
        for (enabled, idiom) in [(phone, Idiom::Phone), (pad, Idiom::Pad)] {
            if enabled {
                variants.push(ImageVariant {
                    scale: 1,
                    idiom,
                    file_name: src.file.clone(),
                    image: src.image.clone(),
                });
            }
        }
        if phone || pad {
            loose.push((Idiom::Phone, 60.0, 2, resized(&src.image, 120)));
        }
        if pad {
            loose.push((Idiom::Pad, 76.0, 2, resized(&src.image, 152)));
        }
    } else {
        for i in images {
            let wanted = match i.idiom {
                Idiom::Phone => phone,
                Idiom::Pad => pad,
                Idiom::Marketing => phone || pad,
                _ => false,
            };
            if !wanted {
                continue;
            }
            if i.idiom != Idiom::Marketing && i.size >= 60.0 {
                loose.push((i.idiom, i.size, i.scale, i.image.clone()));
            }
            variants.push(ImageVariant {
                scale: i.scale,
                idiom: i.idiom,
                file_name: i.file,
                image: i.image,
            });
        }
    }

    let mut phone_files: Vec<String> = Vec::new();
    let mut pad_files: Vec<String> = Vec::new();
    for (idiom, size, scale, img) in loose {
        let base = format!("{name}{}x{}", size_name(size), size_name(size));
        let suffix = if idiom == Idiom::Pad { "~ipad" } else { "" };
        let file = o.output_dir.join(format!("{base}@{scale}x{suffix}.png"));
        image::RgbaImage::from_raw(img.width, img.height, img.rgba)
            .expect("image size")
            .save_with_format(&file, image::ImageFormat::Png)
            .with_context(|| format!("writing {}", file.display()))?;
        out.files.push(file);
        if idiom == Idiom::Phone && !phone_files.contains(&base) {
            phone_files.push(base.clone());
        }
        if (idiom == Idiom::Pad || pad) && !pad_files.contains(&base) {
            pad_files.push(base);
        }
    }
    let icons = |files: Vec<String>| -> plist::Value {
        let mut primary = plist::Dictionary::new();
        primary.insert(
            "CFBundleIconFiles".into(),
            plist::Value::Array(files.into_iter().map(plist::Value::from).collect()),
        );
        primary.insert("CFBundleIconName".into(), name.into());
        let mut d = plist::Dictionary::new();
        d.insert(
            "CFBundlePrimaryIcon".into(),
            plist::Value::Dictionary(primary),
        );
        plist::Value::Dictionary(d)
    };
    if phone {
        out.info_plist
            .insert("CFBundleIcons".into(), icons(phone_files));
    }
    if pad {
        out.info_plist
            .insert("CFBundleIcons~ipad".into(), icons(pad_files));
    }
    if variants.is_empty() {
        bail!("app icon set \"{name}\" has no images for the targeted devices");
    }
    Ok(variants)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_components() {
        assert_eq!(component(&Value::String("0.500".into())), Some(0.5));
        assert_eq!(component(&Value::String("0xFF".into())), Some(1.0));
        assert_eq!(component(&Value::String("51".into())), Some(0.2));
        assert_eq!(component(&Value::String("1".into())), Some(1.0));
    }

    #[test]
    fn compiles_a_catalog() {
        let dir = std::env::temp_dir().join(format!("banane-actool-{}", std::process::id()));
        let cat = dir.join("Assets.xcassets");
        let set = cat.join("Dot.imageset");
        std::fs::create_dir_all(&set).unwrap();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
            .save(set.join("dot.png"))
            .unwrap();
        std::fs::write(
            set.join("Contents.json"),
            r#"{"images":[{"filename":"dot.png","idiom":"universal","scale":"2x"},{"idiom":"universal","scale":"3x"}]}"#,
        )
        .unwrap();
        let color = cat.join("Accent.colorset");
        std::fs::create_dir_all(&color).unwrap();
        std::fs::write(
            color.join("Contents.json"),
            r#"{"colors":[{"idiom":"universal","color":{"color-space":"srgb","components":{"red":"0xFF","green":"0.5","blue":"0","alpha":"1"}}}]}"#,
        )
        .unwrap();
        let out = compile(&Options {
            catalogs: vec![cat],
            output_dir: dir.join("out"),
            platform: "iphoneos".into(),
            deployment_target: "15.0".into(),
            app_icon: None,
            accent_color: Some("Accent".into()),
            target_devices: vec!["iphone".into()],
        })
        .unwrap();
        assert!(out.unsupported.is_empty());
        assert_eq!(
            out.info_plist["NSAccentColorName"].as_string(),
            Some("Accent")
        );
        let car =
            assets_car::Car::parse(&std::fs::read(dir.join("out/Assets.car")).unwrap()).unwrap();
        let names: Vec<&str> = car.facets.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(names, vec!["Accent", "Dot"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
