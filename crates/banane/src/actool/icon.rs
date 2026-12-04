//! Icon Composer icons (`.icon`, Xcode 26 and later), flattened to one
//! 1024-point image.
//!
//! An `.icon` is a folder with `icon.json` and an `Assets` folder of SVG and
//! PNG layers. The format is read from what Icon Composer writes for our own
//! icons (the conformance corpus's `Plain.icon`) and from Apple's "Creating
//! your app icon using Icon Composer". Xcode compiles it into layered
//! renditions that the system renders with Liquid Glass; banane draws the
//! default (light) appearance flat: the background fill, then each visible
//! layer with its fill and opacity, without glass, shadows or specular
//! highlights. The loose icons and Info.plist keys match Xcode's.

use anyhow::{anyhow, Context, Result};
use assets_car::Image;
use resvg::tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, PathBuilder, Pixmap, PixmapPaint, Point,
    Rect, Shader, SpreadMode, Transform,
};
use serde_json::Value;
use std::path::Path;

/// The icon's canvas, in points and pixels.
const CANVAS: u32 = 1024;

/// Renders the icon at `dir` (an `.icon` folder) as a 1024 by 1024 image.
pub fn render(dir: &Path) -> Result<Image> {
    let p = dir.join("icon.json");
    let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
    let doc: Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", p.display()))?;
    let mut canvas = Pixmap::new(CANVAS, CANVAS).expect("canvas");
    let full = Rect::from_xywh(0.0, 0.0, CANVAS as f32, CANVAS as f32).unwrap();
    match specialized(&doc, "fill").and_then(|f| fill_shader(f, full)) {
        Some(shader) => fill(&mut canvas, full, shader),
        // Icon Composer's default background is a light system gradient.
        None => fill(&mut canvas, full, Shader::SolidColor(Color::WHITE)),
    }
    // Groups and layers are listed front to back.
    for group in doc["groups"].as_array().into_iter().flatten().rev() {
        if group["hidden"].as_bool() == Some(true) {
            continue;
        }
        let g_opacity = opacity(group);
        let (g_scale, g_dx, g_dy) = position(group);
        for layer in group["layers"].as_array().into_iter().flatten().rev() {
            if layer["hidden"].as_bool() == Some(true) {
                continue;
            }
            let Some(file) = layer["image-name"].as_str() else {
                continue;
            };
            let (l_scale, l_dx, l_dy) = position(layer);
            let image = layer_image(&dir.join("Assets").join(file), l_scale * g_scale)
                .with_context(|| format!("{}: layer {file}", dir.display()))?;
            let image = match specialized(layer, "fill") {
                Some(f) => recolor(image, f),
                None => image,
            };
            let x = (CANVAS as f32 - image.width() as f32) / 2.0 + l_dx * g_scale + g_dx;
            let y = (CANVAS as f32 - image.height() as f32) / 2.0 + l_dy * g_scale + g_dy;
            let paint = PixmapPaint {
                opacity: (g_opacity * opacity(layer)).clamp(0.0, 1.0),
                ..Default::default()
            };
            canvas.draw_pixmap(
                0,
                0,
                image.as_ref(),
                &paint,
                Transform::from_translate(x, y),
                None,
            );
        }
    }
    Ok(Image {
        width: CANVAS,
        height: CANVAS,
        rgba: super::unpremultiply(canvas.take()),
    })
}

/// The default-appearance value of `key`: the entry without an
/// `appearance` in `<key>-specializations`, or `<key>` itself.
fn specialized<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(list) = v[format!("{key}-specializations")].as_array() {
        return list
            .iter()
            .find(|e| e.get("appearance").is_none())
            .map(|e| &e["value"]);
    }
    v.get(key)
}

fn opacity(v: &Value) -> f32 {
    specialized(v, "opacity")
        .and_then(Value::as_f64)
        .unwrap_or(1.0) as f32
}

/// Scale and translation (in points) of a group or layer.
fn position(v: &Value) -> (f32, f32, f32) {
    let p = &v["position"];
    let scale = p["scale"].as_f64().unwrap_or(1.0) as f32;
    let t = &p["translation-in-points"];
    (
        scale,
        t[0].as_f64().unwrap_or(0.0) as f32,
        t[1].as_f64().unwrap_or(0.0) as f32,
    )
}

/// A layer's SVG or PNG at `scale` times its own size.
fn layer_image(path: &Path, scale: f32) -> Result<Pixmap> {
    let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let is_svg = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    if is_svg {
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default())
            .map_err(|e| anyhow!("not a readable SVG: {e}"))?;
        let size = tree.size();
        let (w, h) = (
            (size.width() * scale).ceil().max(1.0) as u32,
            (size.height() * scale).ceil().max(1.0) as u32,
        );
        let mut pixmap = Pixmap::new(w, h).ok_or_else(|| anyhow!("SVG size {w}x{h}"))?;
        resvg::render(
            &tree,
            Transform::from_scale(scale, scale),
            &mut pixmap.as_mut(),
        );
        return Ok(pixmap);
    }
    let img = image::load_from_memory(&data)
        .with_context(|| format!("reading {}", path.display()))?
        .into_rgba8();
    let (w, h) = (
        ((img.width() as f32 * scale).round().max(1.0)) as u32,
        ((img.height() as f32 * scale).round().max(1.0)) as u32,
    );
    let img = image::imageops::resize(&img, w, h, image::imageops::FilterType::Lanczos3);
    let mut pixmap = Pixmap::new(w, h).ok_or_else(|| anyhow!("image size {w}x{h}"))?;
    for (dst, src) in pixmap
        .pixels_mut()
        .iter_mut()
        .zip(img.into_raw().as_chunks::<4>().0)
    {
        *dst = resvg::tiny_skia::ColorU8::from_rgba(src[0], src[1], src[2], src[3]).premultiply();
    }
    Ok(pixmap)
}

/// The layer's shape (its alpha) painted with fill `f`. `"none"` keeps the
/// layer's own colours.
fn recolor(image: Pixmap, f: &Value) -> Pixmap {
    let rect = Rect::from_xywh(0.0, 0.0, image.width() as f32, image.height() as f32).unwrap();
    let Some(shader) = fill_shader(f, rect) else {
        return image;
    };
    let mut out = Pixmap::new(image.width(), image.height()).unwrap();
    fill(&mut out, rect, shader);
    // Keep the fill where the layer is opaque.
    out.draw_pixmap(
        0,
        0,
        image.as_ref(),
        &PixmapPaint {
            blend_mode: resvg::tiny_skia::BlendMode::DestinationIn,
            ..Default::default()
        },
        Transform::identity(),
        None,
    );
    out
}

fn fill(p: &mut Pixmap, rect: Rect, shader: Shader) {
    let path = PathBuilder::from_rect(rect);
    let paint = Paint {
        shader,
        anti_alias: false,
        ..Default::default()
    };
    p.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

/// A `solid` or `linear-gradient` fill over `rect`. Gradient end points are
/// fractions of the rectangle, from its top left.
fn fill_shader(f: &Value, rect: Rect) -> Option<Shader<'static>> {
    if let Some(c) = f["solid"].as_str() {
        return Some(Shader::SolidColor(color(c)?));
    }
    let stops = f["linear-gradient"].as_array()?;
    let colors: Vec<Color> = stops.iter().filter_map(|c| color(c.as_str()?)).collect();
    if colors.len() < 2 {
        return colors.first().map(|&c| Shader::SolidColor(c));
    }
    let o = &f["orientation"];
    let at = |k: &str, default: (f64, f64)| {
        let x = o[k]["x"].as_f64().unwrap_or(default.0) as f32;
        let y = o[k]["y"].as_f64().unwrap_or(default.1) as f32;
        Point::from_xy(rect.x() + x * rect.width(), rect.y() + y * rect.height())
    };
    let n = colors.len() as f32 - 1.0;
    LinearGradient::new(
        at("start", (0.5, 0.0)),
        at("stop", (0.5, 1.0)),
        colors
            .into_iter()
            .enumerate()
            .map(|(i, c)| GradientStop::new(i as f32 / n, c))
            .collect(),
        SpreadMode::Pad,
        Transform::identity(),
    )
}

/// A colour as Icon Composer writes it: `srgb:r,g,b,a`,
/// `display-p3:r,g,b,a`, `extended-srgb:…`, `gray:w,a` or
/// `extended-gray:w,a`. Display P3 is converted to sRGB.
fn color(s: &str) -> Option<Color> {
    let (space, rest) = s.split_once(':')?;
    let c: Vec<f32> = rest
        .split(',')
        .map(|v| v.trim().parse().ok())
        .collect::<Option<_>>()?;
    let (r, g, b, a) = match (space, c.as_slice()) {
        ("gray" | "extended-gray", [w, a]) => (*w, *w, *w, *a),
        ("srgb" | "extended-srgb", [r, g, b, a]) => (*r, *g, *b, *a),
        ("display-p3", [r, g, b, a]) => {
            let [r, g, b] = p3_to_srgb([*r, *g, *b]);
            (r, g, b, *a)
        }
        _ => return None,
    };
    Color::from_rgba(
        r.clamp(0.0, 1.0),
        g.clamp(0.0, 1.0),
        b.clamp(0.0, 1.0),
        a.clamp(0.0, 1.0),
    )
}

/// Display P3 to sRGB. Both use the sRGB transfer curve; the primaries
/// differ (matrix from the published primaries, D65 white).
fn p3_to_srgb(c: [f32; 3]) -> [f32; 3] {
    let lin = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let enc = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    let [r, g, b] = c.map(lin);
    [
        enc(1.2249401 * r - 0.2249404 * g),
        enc(-0.0420569 * r + 1.0420571 * g),
        enc(-0.0196376 * r - 0.0786361 * g + 1.0982735 * b),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_colours() {
        let c = color("srgb:1.00000,0.00000,0.00000,1.00000").unwrap();
        assert_eq!((c.red(), c.green(), c.alpha()), (1.0, 0.0, 1.0));
        let g = color("gray:0.50000,0.25000").unwrap();
        assert_eq!((g.red(), g.blue(), g.alpha()), (0.5, 0.5, 0.25));
        // Display P3 red is outside sRGB.
        let p = color("display-p3:1.00000,0.00000,0.00000,1.00000").unwrap();
        assert!(p.red() > 0.999 && p.green() < 0.001);
        let w = color("display-p3:1.00000,1.00000,1.00000,1.00000").unwrap();
        assert!((w.green() - 1.0).abs() < 1e-3);
    }

    #[test]
    fn renders_an_icon() {
        let dir = std::env::temp_dir().join(format!("banane-icon-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Assets")).unwrap();
        std::fs::write(
            dir.join("Assets/dot.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024"><circle cx="512" cy="512" r="256" fill="#ffffff"/></svg>"##,
        )
        .unwrap();
        std::fs::write(
            dir.join("icon.json"),
            r#"{"fill-specializations":[{"value":{"linear-gradient":["srgb:0.1,0.4,0.8,1","srgb:0.05,0.2,0.6,1"],"orientation":{"start":{"x":0.5,"y":0},"stop":{"x":0.5,"y":0.7}}}},{"appearance":"dark","value":{"solid":"gray:0,1"}}],
                "groups":[{"layers":[{"image-name":"dot.svg","name":"dot"}]}]}"#,
        )
        .unwrap();
        let img = render(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let near = |x: usize, y: usize, want: [u8; 4]| {
            let px = &img.rgba[(y * 1024 + x) * 4..][..4];
            assert!(
                px.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 1),
                "{px:?} at {x},{y}, want {want:?}"
            );
        };
        // Top of the gradient, the dot, and the gradient's end colour.
        near(0, 0, [26, 102, 204, 255]);
        near(512, 512, [255, 255, 255, 255]);
        near(0, 1000, [13, 51, 153, 255]);
    }
}
