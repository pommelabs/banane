//! Custom symbol sets (`.symbolset`), drawn as template images.
//!
//! A symbol set holds an SVG exported from Apple's symbol template, laid out
//! as Apple's "Creating custom symbol images for your app" describes: a
//! `Guides` group with each size's baseline and cap line, and a `Symbols`
//! group with one glyph per weight and size (`Regular-M` and so on). Styles
//! name layers with `-sfsymbols-clear-behind`, which erase what is drawn
//! before them.
//!
//! Xcode stores vector glyphs that UIKit draws at any size and weight, and
//! raster fallbacks. banane stores the raster images only: the Regular,
//! Medium glyph (or the nearest size the template has) at 17 points, 1x to
//! 3x, sized as Xcode sizes its rasters. `UIImage(named:)` finds it; the
//! weight and point size of a symbol configuration don't change it.

use anyhow::{anyhow, Context, Result};
use assets_car::Image;
use resvg::tiny_skia::{Pixmap, Transform};
use std::collections::HashSet;
use std::fmt::Write;

/// The cap height of the system font at 17 points, the size the rasters
/// are drawn for, from Xcode's compiled glyphs.
const CAP_HEIGHT: f32 = 11.978_03;

/// The glyph in `svg` at `scale` pixels per point, black on clear.
pub fn render(svg: &str, scale: f32) -> Result<Image> {
    let glyph = Glyph::parse(svg)?;
    let tree = resvg::usvg::Tree::from_str(&glyph.svg, &resvg::usvg::Options::default())
        .map_err(|e| anyhow!("drawing the glyph: {e}"))?;
    let bounds = tree
        .root()
        .abs_bounding_box()
        .ok_or_else(|| anyhow!("the glyph is empty"))?;
    let k = CAP_HEIGHT / glyph.cap_height * scale;
    // Xcode rounds the raster up to whole pixels.
    let (w, h) = (
        (bounds.width() * k - 1e-3).ceil().max(1.0) as u32,
        (bounds.height() * k - 1e-3).ceil().max(1.0) as u32,
    );
    let mut pixmap = Pixmap::new(w, h).ok_or_else(|| anyhow!("glyph size {w}x{h}"))?;
    resvg::render(
        &tree,
        Transform::from_scale(k, k).pre_translate(-bounds.x(), -bounds.y()),
        &mut pixmap.as_mut(),
    );
    Ok(Image {
        width: w,
        height: h,
        rgba: super::unpremultiply(pixmap.take()),
    })
}

struct Glyph {
    /// An SVG drawing just the glyph, in the template's coordinates.
    svg: String,
    /// Baseline to cap line, in template units, for the glyph's size.
    cap_height: f32,
}

impl Glyph {
    fn parse(text: &str) -> Result<Glyph> {
        let doc = roxmltree::Document::parse_with_options(
            text,
            // The SF Symbols app writes a DOCTYPE.
            roxmltree::ParsingOptions {
                allow_dtd: true,
                ..Default::default()
            },
        )
        .context("reading the symbol SVG")?;
        let by_id = |id: &str| doc.descendants().find(|n| n.attribute("id") == Some(id));
        let symbols = by_id("Symbols").ok_or_else(|| anyhow!("no Symbols group"))?;
        let glyph = ["Regular-M", "Regular-S", "Regular-L"]
            .iter()
            .find_map(|id| symbols.children().find(|n| n.attribute("id") == Some(*id)))
            .or_else(|| symbols.children().find(|n| n.is_element()))
            .ok_or_else(|| anyhow!("no glyph in the Symbols group"))?;
        let id = glyph.attribute("id").unwrap_or("");
        let size = id.rsplit_once('-').map(|(_, s)| s).unwrap_or("M");
        let guide = |name: &str| -> Result<f32> {
            by_id(&format!("{name}-{size}"))
                .and_then(|n| n.attribute("y1"))
                .and_then(|y| y.parse().ok())
                .ok_or_else(|| anyhow!("no {name}-{size} guide"))
        };
        let cap_height = guide("Baseline")? - guide("Capline")?;
        if cap_height <= 0.0 {
            return Err(anyhow!("the {size} cap line is not above the baseline"));
        }

        let style: String = doc
            .descendants()
            .filter(|n| n.has_tag_name("style"))
            .filter_map(|n| n.text())
            .collect();
        let (clear, hidden) = layer_classes(&style);
        let mut defs = String::new();
        let mut body = String::new();
        let mut masks = 0;
        for path in glyph.descendants().filter(|n| n.has_tag_name("path")) {
            let classes: Vec<&str> = path
                .attribute("class")
                .unwrap_or("")
                .split_whitespace()
                .collect();
            let shape = path_element(&path, "#000");
            if classes.iter().any(|c| clear.contains(*c)) {
                masks += 1;
                let _ = write!(
                    defs,
                    r##"<mask id="c{masks}" maskUnits="userSpaceOnUse" x="-100000" y="-100000" width="200000" height="200000"><rect x="-100000" y="-100000" width="200000" height="200000" fill="#fff"/>{}</mask>"##,
                    path_element(&path, "#000")
                );
                body = format!(r#"<g mask="url(#c{masks})">{body}</g>"#);
            } else if !classes.iter().any(|c| hidden.contains(*c)) {
                body += &shape;
            }
        }
        let transform = glyph
            .attribute("transform")
            .map(|t| format!(r#" transform="{}""#, escape(t)))
            .unwrap_or_default();
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="4000" height="4000"><defs>{defs}</defs><g{transform}>{body}</g></svg>"#
        );
        Ok(Glyph { svg, cap_height })
    }
}

/// The monochrome layer classes that erase what's behind them, and those
/// that are not drawn, from the template's style sheet.
fn layer_classes(style: &str) -> (HashSet<String>, HashSet<String>) {
    let mut clear = HashSet::new();
    let mut hidden = HashSet::new();
    for rule in style.split('}') {
        let Some((selector, body)) = rule.split_once('{') else {
            continue;
        };
        let selector = selector.trim();
        let Some(class) = selector.strip_prefix('.') else {
            continue;
        };
        if !class.starts_with("monochrome-") {
            continue;
        }
        let body: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        if body.contains("-sfsymbols-clear-behind:true") {
            clear.insert(class.to_string());
        } else if body.contains("opacity:0;") || body.ends_with("opacity:0") {
            hidden.insert(class.to_string());
        }
    }
    (clear, hidden)
}

fn path_element(path: &roxmltree::Node, fill: &str) -> String {
    let mut s = String::from("<path");
    for a in ["d", "transform", "fill-rule", "clip-rule"] {
        if let Some(v) = path.attribute(a) {
            let _ = write!(s, r#" {a}="{}""#, escape(v));
        }
    }
    let _ = write!(s, r#" fill="{fill}"/>"#);
    s
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAVE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="3300" height="2200">
 <g id="Guides">
  <line id="Baseline-M" x1="263" x2="3036" y1="1126" y2="1126"/>
  <line id="Capline-M" x1="263" x2="3036" y1="1055.541" y2="1055.541"/>
 </g>
 <g id="Symbols">
  <g id="Ultralight-M" transform="matrix(1 0 0 1 500 1126)"><path d="M0 0 L60 -70.9 L120 0 L120 4 L60 -66.9 L0 4 Z"/></g>
  <g id="Regular-M" transform="matrix(1 0 0 1 1500 1126)"><path d="M0 0 L60 -70.9 L120 0 L120 10 L60 -60.9 L0 10 Z"/></g>
 </g>
</svg>"#;

    #[test]
    fn sizes_rasters_as_xcode() {
        // Xcode 27.2's rasters of the corpus's wave symbol at 17 points.
        for (scale, size) in [(1.0, (21, 14)), (2.0, (41, 28)), (3.0, (62, 42))] {
            let img = render(WAVE, scale).unwrap();
            assert_eq!((img.width, img.height), size, "at {scale}x");
        }
    }

    #[test]
    fn clear_behind_layers_erase() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg">
 <style>.monochrome-0 {-sfsymbols-motion-group:1}
.monochrome-1 {opacity:0.0;-sfsymbols-clear-behind:true}
.monochrome-2 {-sfsymbols-motion-group:0}</style>
 <g id="Guides"><line id="Baseline-S" y1="100"/><line id="Capline-S" y1="30"/></g>
 <g id="Symbols"><g id="Regular-S">
  <path class="monochrome-0" d="M0 30 H70 V100 H0 Z"/>
  <path class="monochrome-1" d="M20 50 H50 V80 H20 Z"/>
  <path class="monochrome-2" d="M30 60 H40 V70 H30 Z"/>
 </g></g>
</svg>"#;
        let glyph = Glyph::parse(svg).unwrap();
        assert!(glyph.svg.contains("mask"));
        let img = render(svg, 3.0).unwrap();
        let alpha = |x: f32, y: f32| {
            let (x, y) = (x * img.width as f32, y * img.height as f32);
            img.rgba[(y as usize * img.width as usize + x as usize) * 4 + 3]
        };
        assert_eq!(alpha(0.1, 0.1), 255, "outer square");
        assert_eq!(alpha(0.36, 0.36), 0, "cleared ring");
        assert_eq!(alpha(0.5, 0.5), 255, "inner square, drawn after");
    }
}
