//! Storyboard compilation (`.storyboard` to `.storyboardc`), shared by the
//! `ibtool` tool and `xcodebuild`.
//!
//! Supported so far: view controllers whose views are built from `view`,
//! `imageView` and `label` elements, with frames, autoresizing masks,
//! colours (sRGB, grey, system and named), system fonts, Auto Layout
//! constraints (including the safe area) and outlets from the view controller.
//! Anything else is reported as unsupported, so it becomes a gap rather than a
//! silently wrong nib.

use anyhow::{anyhow, Context, Result};
use nib_archive::{geometry, Archive, ObjId, Value};
use roxmltree::{Document, Node};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// The compiled storyboard: nib files by name, plus the bundle's Info.plist.
pub struct Compiled {
    pub nibs: Vec<(String, Vec<u8>)>,
    pub info: plist::Dictionary,
}

/// An element banane can't compile yet: (subject, message).
#[derive(Debug)]
pub struct Unsupported(pub String, pub String);

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.1)
    }
}

impl std::error::Error for Unsupported {}

pub(crate) fn unsupported_error(
    subject: impl Into<String>,
    message: impl Into<String>,
) -> anyhow::Error {
    unsupported(subject, message)
}

fn unsupported(subject: impl Into<String>, message: impl Into<String>) -> anyhow::Error {
    anyhow!(Unsupported(subject.into(), message.into()))
}

/// Writes `<output>` (a `.storyboardc` directory).
pub fn compile_storyboard(input: &Path, output: &Path, module: &str) -> Result<()> {
    let text =
        std::fs::read_to_string(input).with_context(|| format!("reading {}", input.display()))?;
    let c = compile(&text, module).with_context(|| format!("compiling {}", input.display()))?;
    if output.exists() {
        std::fs::remove_dir_all(output)?;
    }
    std::fs::create_dir_all(output)?;
    for (name, bytes) in &c.nibs {
        std::fs::write(output.join(format!("{name}.nib")), bytes)?;
    }
    plist::Value::Dictionary(c.info).to_file_binary(output.join("Info.plist"))?;
    Ok(())
}

pub fn compile(xml: &str, module: &str) -> Result<Compiled> {
    let doc = Document::parse(xml).context("parsing storyboard XML")?;
    let root = doc.root_element();
    if root.attribute("type") != Some("com.apple.InterfaceBuilder3.CocoaTouch.Storyboard.XIB") {
        return Err(unsupported(
            "interface builder document type",
            format!(
                "not an iOS storyboard (type {:?})",
                root.attribute("type").unwrap_or("")
            ),
        ));
    }
    let resources = Resources::read(root);
    let mut nibs = Vec::new();
    let mut ids_to_nibs = plist::Dictionary::new();
    let mut entry = None;
    let initial = root.attribute("initialViewController");
    for scene in root.descendants().filter(|n| n.has_tag_name("scene")) {
        let Some(objects) = child(scene, "objects") else {
            continue;
        };
        for obj in objects.children().filter(Node::is_element) {
            match obj.tag_name().name() {
                "viewController" => {
                    let vc = ViewController::compile(obj, module, &resources)?;
                    ids_to_nibs.insert(vc.nib_name.clone(), vc.nib_name.clone().into());
                    if initial == obj.attribute("id") {
                        entry = Some(vc.nib_name.clone());
                    }
                    nibs.push((vc.nib_name, vc.vc_nib));
                    nibs.push((vc.view_nib_name, vc.view_nib));
                }
                "navigationController" => {
                    let id = obj.attribute("id").unwrap_or("");
                    let root_id = child(obj, "connections")
                        .into_iter()
                        .flat_map(|c| c.children())
                        .find(|c| {
                            c.has_tag_name("segue")
                                && c.attribute("kind") == Some("relationship")
                                && c.attribute("relationship") == Some("rootViewController")
                        })
                        .and_then(|c| c.attribute("destination"))
                        .ok_or_else(|| {
                            unsupported(
                                "navigation controller without a root",
                                "a navigation controller without a root view controller",
                            )
                        })?;
                    if let Some(c) = child(obj, "connections") {
                        if c.children().filter(Node::is_element).count() != 1 {
                            return Err(unsupported(
                                "navigation controller connections",
                                "navigation controller connections other than its root view controller are not supported by banane yet",
                            ));
                        }
                    }
                    let root_vc = root
                        .descendants()
                        .find(|n| n.has_tag_name("viewController") && n.attribute("id") == Some(root_id))
                        .ok_or_else(|| {
                            unsupported(
                                "navigation controller root",
                                format!("the root view controller {root_id} must be a plain view controller"),
                            )
                        })?;
                    let name = match obj.attribute("storyboardIdentifier") {
                        Some(s) => s.to_string(),
                        None => format!("UINavigationController-{id}"),
                    };
                    let nib = navigation_controller(obj, root_vc, module, &resources)?;
                    ids_to_nibs.insert(name.clone(), name.clone().into());
                    if initial == obj.attribute("id") {
                        entry = Some(name.clone());
                    }
                    nibs.push((name, nib));
                }
                "placeholder" | "customObject" | "exit" => {}
                other => {
                    return Err(unsupported(
                        format!("storyboard scene object {other}"),
                        format!("scene object <{other}> is not supported by banane yet"),
                    ))
                }
            }
        }
    }
    let mut info = plist::Dictionary::new();
    info.insert(
        "UIViewControllerIdentifiersToNibNames".into(),
        plist::Value::Dictionary(ids_to_nibs),
    );
    if let Some(e) = entry {
        info.insert(
            "UIStoryboardDesignatedEntryPointIdentifier".into(),
            e.into(),
        );
    }
    info.insert("UIStoryboardVersion".into(), 1.into());
    Ok(Compiled { nibs, info })
}

fn child<'a, 'i>(n: Node<'a, 'i>, tag: &str) -> Option<Node<'a, 'i>> {
    n.children().find(|c| c.has_tag_name(tag))
}

fn keyed<'a, 'i>(n: Node<'a, 'i>, tag: &str, key: &str) -> Option<Node<'a, 'i>> {
    n.children()
        .find(|c| c.has_tag_name(tag) && c.attribute("key") == Some(key))
}

fn num(n: Node, attr: &str) -> Option<f64> {
    n.attribute(attr).and_then(|v| v.parse().ok())
}

fn yes(n: Node, attr: &str) -> Option<bool> {
    n.attribute(attr).map(|v| v == "YES")
}

/// Colours defined in the document's `<resources>`: system colours and
/// named (asset catalog) colours, with the fallback value IB recorded.
struct Resources<'a, 'i> {
    system: HashMap<String, Node<'a, 'i>>,
    named: HashMap<String, Node<'a, 'i>>,
}

impl<'a, 'i> Resources<'a, 'i> {
    fn read(root: Node<'a, 'i>) -> Self {
        let mut system = HashMap::new();
        let mut named = HashMap::new();
        if let Some(r) = child(root, "resources") {
            for n in r.children().filter(Node::is_element) {
                let (Some(name), Some(color)) = (n.attribute("name"), child(n, "color")) else {
                    continue;
                };
                match n.tag_name().name() {
                    "systemColor" => {
                        system.insert(name.to_string(), color);
                    }
                    "namedColor" => {
                        named.insert(name.to_string(), color);
                    }
                    _ => {}
                }
            }
        }
        Resources { system, named }
    }
}

/// Rounds the way IB writes doubles into nibs.
/// The grey level and alpha of the UIColor class colours a storyboard names
/// with `cocoaTouchSystemColor`, as UIColor documents them.
fn legacy_white(name: &str) -> Option<(f64, f64)> {
    Some(match name {
        "whiteColor" => (1.0, 1.0),
        "blackColor" => (0.0, 1.0),
        "clearColor" => (0.0, 0.0),
        "darkGrayColor" => (1.0 / 3.0, 1.0),
        "lightGrayColor" => (2.0 / 3.0, 1.0),
        "grayColor" => (0.5, 1.0),
        // The text colours of UIColor's "System colors for text" section:
        // black, and white at 60% opacity.
        "darkTextColor" => (0.0, 1.0),
        "lightTextColor" => (1.0, 0.6),
        _ => return None,
    })
}

/// System colours whose value in Xcode 27.2's output differs from the
/// document's resources; the light-appearance sRGB values it writes.
fn current_system_color(name: &str) -> Option<(f64, f64, f64, f64)> {
    Some(match name {
        "systemBlueColor" => (0.0, 136.0 / 255.0, 1.0, 1.0),
        "secondarySystemFillColor" => (120.0 / 255.0, 120.0 / 255.0, 128.0 / 255.0, 0.16),
        "systemOrangeColor" => (1.0, 141.0 / 255.0, 40.0 / 255.0, 1.0),
        _ => return None,
    })
}

fn round10(v: f64) -> f64 {
    (v * 1e10).round() / 1e10
}

/// Three significant digits, like printf's `%.3g`: `0.2352941` ->
/// `0.235`, `1.0` -> `1`, `0.000123871` -> `0.000124`.
fn short(v: f64) -> String {
    if v == 0.0 || !v.is_finite() {
        return "0".into();
    }
    let mag = v.abs().log10().floor() as i32;
    let decimals = (2 - mag).max(0) as usize;
    let s = format!("{:.*}", decimals, v);
    let s = if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        &s
    };
    if s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

/// The sRGB transfer function, extended to negative values and values
/// above 1 by symmetry.
fn srgb_encode(c: f64) -> f64 {
    let a = c.abs();
    let e = if a <= 0.0031308 {
        a * 12.92
    } else {
        1.055 * a.powf(1.0 / 2.4) - 0.055
    };
    e.copysign(c)
}

fn srgb_decode(c: f64) -> f64 {
    let a = c.abs();
    let l = if a <= 0.04045 {
        a / 12.92
    } else {
        ((a + 0.055) / 1.055).powf(2.4)
    };
    l.copysign(c)
}

/// RGB to XYZ for the given primaries and white point (CIE xy).
fn rgb_to_xyz(p: [(f64, f64); 3], w: (f64, f64)) -> [[f64; 3]; 3] {
    let col = |(x, y): (f64, f64)| [x / y, 1.0, (1.0 - x - y) / y];
    let m = [col(p[0]), col(p[1]), col(p[2])];
    let wv = col(w);
    // Solve m^T s = w for the channel scales (Cramer's rule).
    let det3 = |a: [[f64; 3]; 3]| {
        a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
            - a[1][0] * (a[0][1] * a[2][2] - a[0][2] * a[2][1])
            + a[2][0] * (a[0][1] * a[1][2] - a[0][2] * a[1][1])
    };
    let d = det3(m);
    let mut s = [0.0; 3];
    for (i, si) in s.iter_mut().enumerate() {
        let mut mi = m;
        mi[i] = wv;
        *si = det3(mi) / d;
    }
    let mut out = [[0.0; 3]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = m[c][r] * s[c];
        }
    }
    out
}

fn invert3(a: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let det = a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0]);
    let mut o = [[0.0; 3]; 3];
    for (r, row) in o.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            let (r1, r2) = ((c + 1) % 3, (c + 2) % 3);
            let (c1, c2) = ((r + 1) % 3, (r + 2) % 3);
            *v = (a[r1][c1] * a[r2][c2] - a[r1][c2] * a[r2][c1]) / det;
        }
    }
    o
}

/// Display P3 to extended sRGB, from the published primaries (DCI-P3 with
/// a D65 white point and the sRGB transfer function). Within 2e-4 of
/// Xcode's own conversion.
fn p3_to_srgb(c: [f64; 3]) -> [f64; 3] {
    let d65 = (0.3127, 0.3290);
    let p3 = rgb_to_xyz([(0.680, 0.320), (0.265, 0.690), (0.150, 0.060)], d65);
    let srgb = invert3(rgb_to_xyz([(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)], d65));
    let lin = c.map(srgb_decode);
    let xyz: Vec<f64> = (0..3)
        .map(|r| (0..3).map(|k| p3[r][k] * lin[k]).sum())
        .collect();
    let mut out = [0.0; 3];
    for (r, o) in out.iter_mut().enumerate() {
        *o = srgb_encode((0..3).map(|k| srgb[r][k] * xyz[k]).sum());
    }
    out
}

/// Writes a component as a float, plus a `-Double` twin when a float loses precision.
fn component(a: &mut Archive, id: ObjId, key: &str, v: f64, alpha: bool) {
    a.set(id, key, Value::Float(v as f32));
    if (v as f32) as f64 != v && !(alpha && v == 1.0) {
        a.set(id, &format!("{key}-Double"), Value::Double(round10(v)));
    }
}

struct Builder<'r, 'a, 'i> {
    a: Archive,
    res: &'r Resources<'a, 'i>,
    /// IB object id to nib object.
    ids: HashMap<String, ObjId>,
    /// The module that `customModuleProvider="target"` classes live in.
    module: String,
    /// IB ids of the views some constraint refers to. IB only keeps
    /// `translatesAutoresizingMaskIntoConstraints = NO` on these; other
    /// views are laid out from their frames.
    constrained: HashSet<String>,
    /// `UINibKeyValuePair`s UIKit applies after instantiating the objects.
    kv: Vec<ObjId>,
}

impl Builder<'_, '_, '_> {
    fn new_archive() -> Archive {
        let mut a = Archive::new();
        a.add("NSObject");
        a.fallbacks.insert("UIColor".into(), vec!["NSColor".into()]);
        a
    }

    fn proxy(&mut self, name: &str) -> ObjId {
        let p = self.a.add("UIProxyObject");
        let s = self.a.string(name);
        self.a.set(p, "UIProxiedObjectIdentifier", Value::Object(s));
        p
    }

    /// A system colour IB adds itself, not one the document names.
    fn system_color(&mut self, name: &str) -> Result<ObjId> {
        let doc = format!("<color systemColor=\"{name}\"/>");
        let doc = Document::parse(&doc)?;
        self.color(doc.root_element())
    }

    fn color(&mut self, c: Node) -> Result<ObjId> {
        let id = self.a.add("UIColor");
        let mut value = c;
        let mut fixed: Option<(f64, f64)> = None;
        if let Some(sys) = c.attribute("systemColor") {
            let s = self.a.string(sys);
            self.a.set(id, "UISystemColorName", Value::Object(s));
            // IB writes its own current value for some system colours,
            // whatever the document's resources say.
            if let Some((r, g, b, a)) = current_system_color(sys) {
                self.a.set(id, "UIColorComponentCount", Value::Int(4));
                component(&mut self.a, id, "UIRed", r, false);
                component(&mut self.a, id, "UIGreen", g, false);
                component(&mut self.a, id, "UIBlue", b, false);
                component(&mut self.a, id, "UIAlpha", a, true);
                let mut s = format!("{} {} {}", short(r), short(g), short(b));
                if a != 1.0 {
                    s += &format!(" {}", short(a));
                }
                self.a.set(id, "NSRGB", Value::Data(s.into_bytes()));
                self.a.set(id, "NSColorSpace", Value::Int(2));
                return Ok(id);
            }
            match self.res.system.get(sys) {
                Some(v) => value = *v,
                // Older storyboards (React Native's launch screen) carry no
                // resources entry, only the pre-iOS 13 colour beside it.
                None => match c.attribute("cocoaTouchSystemColor").and_then(legacy_white) {
                    Some((w, a)) => fixed = Some((w, a)),
                    None => {
                        return Err(unsupported(
                            format!("system color {sys}"),
                            format!(
                                "system colour {sys} has no value in the storyboard's resources"
                            ),
                        ))
                    }
                },
            }
        } else if let Some(name) = c.attribute("name") {
            let s = self.a.string(name);
            self.a.set(id, "UIDynamicCatalogName", Value::Object(s));
            self.a
                .set(id, "UIDynamicCatalogUseNibBundle", Value::Bool(true));
            value = *self.res.named.get(name).ok_or_else(|| {
                unsupported(
                    "named color without value",
                    format!("named colour {name} has no value in the storyboard's resources"),
                )
            })?;
        }
        // Storyboards from before iOS 13 (React Native 0.63's launch screen)
        // name a UIColor class colour with no value beside it.
        if c.attribute("systemColor").is_none() && c.attribute("name").is_none() {
            if let Some((n, f)) = c
                .attribute("cocoaTouchSystemColor")
                .and_then(|n| legacy_white(n).map(|f| (n, f)))
            {
                let s = self.a.string(n);
                self.a.set(id, "UISystemColorName", Value::Object(s));
                fixed = Some(f);
            }
        }
        // IB names a grey that is exactly one of UIColor's class colours.
        if c.attribute("systemColor").is_none()
            && c.attribute("name").is_none()
            && (c.attribute("customColorSpace") == Some("genericGamma22GrayColorSpace")
                || c.attribute("colorSpace") == Some("calibratedWhite"))
        {
            let (w, a) = (num(c, "white"), num(c, "alpha").unwrap_or(1.0));
            // Seen for white, clear and black (Pages.xib); a 0.5 grey stays
            // unnamed.
            let named = ["whiteColor", "clearColor", "blackColor"]
                .into_iter()
                .find(|n| w.is_some() && legacy_white(n) == Some((w.unwrap(), a)));
            if let Some(n) = named {
                let s = self.a.string(n);
                self.a.set(id, "UISystemColorName", Value::Object(s));
            }
        }
        let alpha = fixed.map(|f| f.1).or(num(value, "alpha")).unwrap_or(1.0);
        let space = match value.attribute("colorSpace") {
            Some("custom") | None => value.attribute("customColorSpace").unwrap_or("sRGB"),
            Some(other) => other,
        };
        if let Some(w) = fixed.map(|f| f.0).or(num(value, "white")) {
            self.a.set(id, "UIColorComponentCount", Value::Int(2));
            let w = match space {
                // IB converts calibrated (gamma 1.8) grey to its own grey.
                "calibratedWhite" => {
                    let w = srgb_encode(w.powf(1.8)) as f32;
                    self.a.set(id, "UIWhite", Value::Float(w));
                    w as f64
                }
                "genericGamma22GrayColorSpace" | "deviceWhite" | "sRGB" => {
                    component(&mut self.a, id, "UIWhite", w, false);
                    w
                }
                other => {
                    return Err(unsupported(
                        format!("color space {other}"),
                        format!("colour space {other} is not supported by banane yet"),
                    ))
                }
            };
            component(&mut self.a, id, "UIAlpha", alpha, true);
            let mut s = short(w);
            if alpha != 1.0 {
                s += &format!(" {}", short(alpha));
            }
            self.a.set(id, "NSWhite", Value::Data(s.into_bytes()));
            self.a.set(id, "NSColorSpace", Value::Int(4));
        } else if let (Some(r), Some(g), Some(b)) =
            (num(value, "red"), num(value, "green"), num(value, "blue"))
        {
            // IB converts other colour spaces to extended sRGB, written
            // as floats only.
            let converted = match space {
                "sRGB" | "deviceRGB" => None,
                "displayP3" => Some(p3_to_srgb([r, g, b])),
                // Calibrated RGB: gamma 1.8 with sRGB primaries. Xcode
                // also changes primaries; this approximates it.
                "calibratedRGB" => Some([r, g, b].map(|c| srgb_encode(c.powf(1.8)))),
                other => {
                    return Err(unsupported(
                        format!("color space {other}"),
                        format!("colour space {other} is not supported by banane yet"),
                    ))
                }
            };
            self.a.set(id, "UIColorComponentCount", Value::Int(4));
            let (r, g, b) = match converted {
                Some([r, g, b]) => {
                    let f = [r as f32, g as f32, b as f32];
                    self.a.set(id, "UIRed", Value::Float(f[0]));
                    self.a.set(id, "UIGreen", Value::Float(f[1]));
                    self.a.set(id, "UIBlue", Value::Float(f[2]));
                    (f[0] as f64, f[1] as f64, f[2] as f64)
                }
                None => {
                    component(&mut self.a, id, "UIRed", r, false);
                    component(&mut self.a, id, "UIGreen", g, false);
                    component(&mut self.a, id, "UIBlue", b, false);
                    (r, g, b)
                }
            };
            component(&mut self.a, id, "UIAlpha", alpha, true);
            let mut s = format!("{} {} {}", short(r), short(g), short(b));
            if alpha != 1.0 {
                s += &format!(" {}", short(alpha));
            }
            self.a.set(id, "NSRGB", Value::Data(s.into_bytes()));
            self.a.set(id, "NSColorSpace", Value::Int(2));
        } else if value.attribute("cocoaTouchSystemColor").is_some()
            || value.attribute("catalog").is_some()
        {
            return Err(unsupported(
                "legacy system color",
                "this colour form is not supported by banane yet",
            ));
        } else {
            return Err(unsupported(
                "color without components",
                "a colour without components",
            ));
        }
        Ok(id)
    }

    fn font(&mut self, f: Node) -> Result<ObjId> {
        if let Some(style) = f.attribute("style") {
            return self.text_style_font(style);
        }
        let size = num(f, "pointSize").unwrap_or(17.0);
        if let Some(name) = f.attribute("name") {
            // A named font: looked up by PostScript name.
            return Ok(self.named_font(name, size));
        }
        let ty = f.attribute("type").unwrap_or("custom");
        let weight = f.attribute("weight");
        // (name, usage, traits)
        let (name, usage, traits) = match (ty, weight) {
            ("system", None | Some("regular")) => (".SFUI-Regular", "CTFontRegularUsage", 0),
            ("boldSystem", None) => return Ok(self.system_font(size, true)),
            ("italicSystem", None) => (".SFUI-RegularItalic", "CTFontObliqueUsage", 1),
            ("system", Some("ultraLight")) => (".SFUI-Ultralight", "CTFontUltraLightUsage", 16),
            ("system", Some("thin")) => (".SFUI-Thin", "CTFontThinUsage", 4),
            ("system", Some("light")) => (".SFUI-Light", "CTFontLightUsage", 8),
            ("system", Some("medium")) => (".SFUI-Medium", "CTFontMediumUsage", 0),
            ("system", Some("semibold")) => (".SFUI-Semibold", "CTFontDemiUsage", 2),
            ("system", Some("heavy")) => (".SFUI-Heavy", "CTFontHeavyUsage", 2),
            ("system", Some("black")) => (".SFUI-Black", "CTFontBlackUsage", 2),
            _ => {
                let what = match weight {
                    Some(w) => format!("{ty} {w}"),
                    None => ty.to_string(),
                };
                return Err(unsupported(
                    format!("font {what}"),
                    format!("font {what} is not supported by banane yet"),
                ));
            }
        };
        let usage_key = self.a.string("NSCTFontUIUsageAttribute");
        let usage = self.a.string(usage);
        let mut entries = Vec::new();
        if traits == 1 {
            // Italic carries its symbolic trait as well.
            let tk = self.a.string("NSCTFontTraitsAttribute");
            let sk = self.a.string("NSCTFontSymbolicTrait");
            let sv = self.a.add("NSNumber");
            self.a.set(sv, "NS.intval", Value::Int(1));
            let td = self.a.array("NSDictionary", &[sk, sv]);
            entries.extend([tk, td]);
        }
        entries.extend([usage_key, usage]);
        Ok(self.ui_font(
            name,
            "NSDictionary",
            entries,
            size,
            traits,
            true,
            2147517444,
        ))
    }

    /// A font named by its PostScript name.
    fn named_font(&mut self, name: &str, size: f64) -> ObjId {
        let k = self.a.string("NSFontNameAttribute");
        let v = self.a.string(name);
        self.ui_font(name, "NSDictionary", vec![k, v], size, 0, false, 2147483648)
    }

    /// A Dynamic Type font. UIKit looks the font up by `UIIBTextStyle`
    /// when the nib loads; the name, traits and size beside it are what IB
    /// writes for the style.
    fn text_style_font(&mut self, style: &str) -> Result<ObjId> {
        let (name, traits, ns_size) = match style {
            "UICTFontTextStyleBody" => (".SFUI-Regular", 0, 14.0),
            "UICTFontTextStyleCallout" => (".SFUI-Regular", 0, 13.0),
            "UICTFontTextStyleCaption1" => (".SFUI-Regular", 0, 11.0),
            "UICTFontTextStyleCaption2" => (".SFUI-Regular", 0, 11.0),
            "UICTFontTextStyleFootnote" => (".SFUI-Regular", 0, 12.0),
            "UICTFontTextStyleHeadline" => (".SFUI-Semibold", 2, 14.0),
            "UICTFontTextStyleSubhead" => (".SFUI-Regular", 0, 12.0),
            "UICTFontTextStyleTitle1" => (".SFUI-Regular", 0, 25.0),
            "UICTFontTextStyleTitle2" => (".SFUI-Regular", 0, 19.0),
            "UICTFontTextStyleTitle3" => (".SFUI-Regular", 0, 17.0),
            "UICTFontTextStyleLargeTitle" => {
                // Xcode 27.2 writes an empty font for the large title
                // style; banane does the same.
                let id = self.a.add("UIFont");
                self.a.set(id, "UIFontName", Value::Nil);
                let desc = self.a.add("UIFontDescriptor");
                self.a.set(desc, "UIFontDescriptorAttributes", Value::Nil);
                self.a.set(desc, "UIFontDescriptorOptions", Value::Int(0));
                self.a.set(id, "UIFontDescriptor", Value::Object(desc));
                self.a.set(id, "UIFontPointSize", Value::Double(0.0));
                self.a.set(id, "UIFontTextStyleForScaling", Value::Nil);
                self.a
                    .set(id, "UIFontPointSizeForScaling", Value::Double(0.0));
                self.a
                    .set(id, "UIFontMaximumPointSizeAfterScaling", Value::Double(0.0));
                self.a.set(id, "UIFontTraits", Value::Int(0));
                self.a.set(id, "UISystemFont", Value::Bool(false));
                self.a.set(id, "NSName", Value::Nil);
                self.a.set(id, "NSSize", Value::Double(0.0));
                return Ok(id);
            }
            other => {
                return Err(unsupported(
                    format!("text style {other}"),
                    format!("text style {other} is not supported by banane yet"),
                ))
            }
        };
        let id = self.a.add("UIFont");
        let n = self.a.string(name);
        self.a.set(id, "UIFontName", Value::Object(n));
        let s = self.a.string(style);
        self.a.set(id, "UIIBTextStyle", Value::Object(s));
        self.a.set(id, "UIFontPointSize", Value::Double(0.0));
        self.a.set(id, "UIFontTextStyleForScaling", Value::Nil);
        self.a
            .set(id, "UIFontPointSizeForScaling", Value::Double(0.0));
        self.a
            .set(id, "UIFontMaximumPointSizeAfterScaling", Value::Double(0.0));
        self.a.set(id, "UIFontTraits", Value::Int(traits));
        self.a.set(id, "UISystemFont", Value::Bool(true));
        self.a.set(id, "NSName", Value::Object(n));
        self.a.set(id, "NSSize", Value::Double(ns_size));
        Ok(id)
    }

    /// The system font, regular or bold.
    fn system_font(&mut self, size: f64, bold: bool) -> ObjId {
        let usage_key = self.a.string("NSCTFontUIUsageAttribute");
        if bold {
            let usage = self.a.string("CTFontEmphasizedUsage");
            let override_key = self.a.string("NSCTFontUIUsageOverrideAttribute");
            let override_val = self.a.string("CTFontBoldUsage");
            self.ui_font(
                ".SFUI-Bold",
                "NSMutableDictionary",
                vec![usage_key, usage, override_key, override_val],
                size,
                2,
                true,
                2147517444,
            )
        } else {
            let usage = self.a.string("CTFontRegularUsage");
            self.ui_font(
                ".SFUI-Regular",
                "NSDictionary",
                vec![usage_key, usage],
                size,
                0,
                true,
                2147517444,
            )
        }
    }

    /// A UIFont with a descriptor: `entries` are the descriptor's
    /// attributes before the size, as alternating keys and values.
    #[allow(clippy::too_many_arguments)]
    fn ui_font(
        &mut self,
        name: &str,
        dict_class: &str,
        mut entries: Vec<ObjId>,
        size: f64,
        traits: i64,
        system: bool,
        options: i64,
    ) -> ObjId {
        let id = self.a.add("UIFont");
        let name = self.a.string(name);
        let desc = self.a.add("UIFontDescriptor");
        let size_key = self.a.string("NSFontSizeAttribute");
        let size_val = self.a.add("NSNumber");
        self.a.set(size_val, "NS.dblval", Value::Double(size));
        entries.extend([size_key, size_val]);
        let attrs = self.a.array(dict_class, &entries);
        self.a
            .set(desc, "UIFontDescriptorAttributes", Value::Object(attrs));
        self.a
            .set(desc, "UIFontDescriptorOptions", Value::Int(options));
        self.a.set(id, "UIFontName", Value::Object(name));
        self.a.set(id, "UIFontDescriptor", Value::Object(desc));
        self.a.set(id, "UIFontPointSize", Value::Double(size));
        self.a.set(id, "UIFontTextStyleForScaling", Value::Nil);
        self.a
            .set(id, "UIFontPointSizeForScaling", Value::Double(0.0));
        self.a
            .set(id, "UIFontMaximumPointSizeAfterScaling", Value::Double(0.0));
        self.a.set(id, "UIFontTraits", Value::Int(traits));
        self.a.set(id, "UISystemFont", Value::Bool(system));
        self.a.set(id, "NSName", Value::Object(name));
        self.a.set(id, "NSSize", Value::Double(size));
        id
    }
}

fn content_mode(s: &str) -> Result<i64> {
    Ok(match s {
        "scaleToFill" => 0,
        "scaleAspectFit" => 1,
        "scaleAspectFill" => 2,
        "redraw" => 3,
        "center" => 4,
        "top" => 5,
        "bottom" => 6,
        "left" => 7,
        "right" => 8,
        "topLeft" => 9,
        "topRight" => 10,
        "bottomLeft" => 11,
        "bottomRight" => 12,
        other => {
            return Err(unsupported(
                format!("content mode {other}"),
                format!("content mode {other}"),
            ))
        }
    })
}

fn autoresizing(n: Node) -> i64 {
    let Some(m) = keyed(n, "autoresizingMask", "autoresizingMask") else {
        return 36;
    };
    let mut v = 0;
    for (attr, bit) in [
        ("flexibleMinX", 1),
        ("widthSizable", 2),
        ("flexibleMaxX", 4),
        ("flexibleMinY", 8),
        ("heightSizable", 16),
        ("flexibleMaxY", 32),
    ] {
        if yes(m, attr) == Some(true) {
            v |= bit;
        }
    }
    v
}

fn layout_attribute(s: &str) -> Result<i64> {
    Ok(match s {
        "left" => 1,
        "right" => 2,
        "top" => 3,
        "bottom" => 4,
        "leading" => 5,
        "trailing" => 6,
        "width" => 7,
        "height" => 8,
        "centerX" => 9,
        "centerY" => 10,
        "baseline" | "lastBaseline" => 11,
        "firstBaseline" => 12,
        "leftMargin" => 13,
        "rightMargin" => 14,
        "topMargin" => 15,
        "bottomMargin" => 16,
        "leadingMargin" => 17,
        "trailingMargin" => 18,
        "centerXWithinMargins" => 19,
        "centerYWithinMargins" => 20,
        other => {
            return Err(unsupported(
                format!("layout attribute {other}"),
                format!("layout attribute {other}"),
            ))
        }
    })
}

/// A view in the hierarchy, compiled.
struct ViewOut {
    id: ObjId,
    /// The objects IB lists under this view: layout guide placeholders,
    /// constraints and subviews, each subview with its own items.
    items: Vec<Item>,
}

enum Item {
    Leaf(ObjId),
    View(ViewOut),
}

impl Item {
    fn id(&self) -> ObjId {
        match self {
            Item::Leaf(i) => *i,
            Item::View(v) => v.id,
        }
    }
}

/// UINibObjectsKey order below the given views: IB lists the document
/// tree breadth first.
fn breadth_first(roots: &[&ViewOut]) -> Vec<ObjId> {
    let mut out = Vec::new();
    let mut level: Vec<&ViewOut> = roots.to_vec();
    while !level.is_empty() {
        let mut next = Vec::new();
        for v in level {
            for item in &v.items {
                out.push(item.id());
                if let Item::View(sub) = item {
                    next.push(sub);
                }
            }
        }
        level = next;
    }
    out
}

struct ViewController {
    nib_name: String,
    vc_nib: Vec<u8>,
    view_nib_name: String,
    view_nib: Vec<u8>,
}

impl ViewController {
    fn compile(vc: Node, module: &str, res: &Resources) -> Result<ViewController> {
        let vc_id = vc
            .attribute("id")
            .context("view controller without an id")?;
        let nib_name = match vc.attribute("storyboardIdentifier") {
            Some(s) => s.to_string(),
            None => format!("UIViewController-{vc_id}"),
        };
        let view = keyed(vc, "view", "view").ok_or_else(|| {
            unsupported(
                "view controller without a view",
                "a view controller without a view",
            )
        })?;
        let view_id = view.attribute("id").context("view without an id")?;
        let view_nib_name = format!("{vc_id}-view-{view_id}");
        for c in vc.children().filter(Node::is_element) {
            match c.tag_name().name() {
                "view"
                | "connections"
                | "layoutGuides"
                | "extendedEdge"
                | "simulatedMetricsContainer"
                | "navigationItem"
                | "size"
                | "modalFormSheetSimulatedSizeMetrics"
                | "freeformSimulatedSizeMetrics" => {}
                other => {
                    return Err(unsupported(
                        format!("view controller element {other}"),
                        format!("view controller element <{other}>"),
                    ))
                }
            }
        }

        // The view nib.
        let mut b = Builder {
            a: Builder::new_archive(),
            res,
            ids: HashMap::new(),
            module: module.to_string(),
            constrained: constrained_ids(view),
            kv: Vec::new(),
        };
        let owner = b.proxy("IBFilesOwner");
        let responder = b.proxy("IBFirstResponder");
        // Outlets from the view controller to objects in its view hierarchy.
        let outlets: Vec<(String, String)> = child(vc, "connections")
            .map(|c| {
                c.children()
                    .filter(|n| n.is_element())
                    .map(|n| {
                        if n.tag_name().name() != "outlet" {
                            return Err(unsupported(
                                format!("connection {}", n.tag_name().name()),
                                format!(
                                    "<{}> connections are not supported by banane yet",
                                    n.tag_name().name()
                                ),
                            ));
                        }
                        Ok((
                            n.attribute("property").unwrap_or("").to_string(),
                            n.attribute("destination").unwrap_or("").to_string(),
                        ))
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?
            .unwrap_or_default();
        let upstream = if outlets.is_empty() {
            None
        } else {
            Some(b.proxy("UpstreamPlaceholder-1"))
        };
        let root = b.view(view, None)?;
        let mut top = vec![owner, responder];
        top.extend(upstream);
        top.push(root.id);
        let mut objects = top.clone();
        objects.extend(breadth_first(&[&root]));
        let mut connections = Vec::new();
        for (prop, dest) in &outlets {
            let d = *b.ids.get(dest).ok_or_else(|| {
                unsupported(
                    "outlet to object outside the view",
                    format!("outlet {prop} points outside the view controller's view"),
                )
            })?;
            connections.push(outlet(&mut b.a, prop, upstream.unwrap(), d));
        }
        connections.push(outlet(&mut b.a, "view", owner, root.id));
        let kv = std::mem::take(&mut b.kv);
        finish(&mut b.a, &top, &objects, &connections, &kv);
        let view_nib = b.a.to_bytes();

        // The view controller nib.
        let mut b = Builder {
            a: Builder::new_archive(),
            res,
            ids: HashMap::new(),
            module: module.to_string(),
            constrained: HashSet::new(),
            kv: Vec::new(),
        };
        let owner = b.proxy("IBFilesOwner");
        let responder = b.proxy("IBFirstResponder");
        let placeholder = b.proxy("UIStoryboardPlaceholder");
        let s = b.scene_controller(vc, module, None)?;
        let top = vec![owner, responder, placeholder, s.id];
        let mut objects = top.clone();
        objects.extend(&s.objects);
        let mut connections = vec![
            outlet(&mut b.a, "storyboard", s.id, placeholder),
            outlet(&mut b.a, "sceneViewController", owner, s.id),
        ];
        connections.extend(b.bar_item_actions(vc, s.id)?);
        finish(&mut b.a, &top, &objects, &connections, &[]);
        Ok(ViewController {
            nib_name,
            vc_nib: b.a.to_bytes(),
            view_nib_name,
            view_nib,
        })
    }
}

/// A view controller as a storyboard writes it into a nib: its class
/// swapper and the objects listed after it.
struct SceneController {
    id: ObjId,
    /// The navigation item and its bar button items.
    objects: Vec<ObjId>,
    navigation_item: Option<ObjId>,
}

/// The `UIBarButtonSystemItem` values, from Apple's UIBarButtonItem
/// documentation.
const SYSTEM_ITEMS: &[(&str, i64)] = &[
    ("done", 0),
    ("cancel", 1),
    ("edit", 2),
    ("save", 3),
    ("add", 4),
    ("flexibleSpace", 5),
    ("fixedSpace", 6),
    ("compose", 7),
    ("reply", 8),
    ("action", 9),
    ("organize", 10),
    ("bookmarks", 11),
    ("search", 12),
    ("refresh", 13),
    ("stop", 14),
    ("camera", 15),
    ("trash", 16),
    ("play", 17),
    ("pause", 18),
    ("rewind", 19),
    ("fastForward", 20),
    ("undo", 21),
    ("redo", 22),
    ("close", 24),
];

/// `UIModalPresentationStyle` values, from Apple's documentation.
const PRESENTATION_STYLES: &[(&str, i64)] = &[
    ("fullScreen", 0),
    ("pageSheet", 1),
    ("formSheet", 2),
    ("currentContext", 3),
    ("custom", 4),
    ("overFullScreen", 5),
    ("overCurrentContext", 6),
    ("popover", 7),
    ("none", -1),
    ("automatic", -2),
];

impl Builder<'_, '_, '_> {
    /// The class swapper for a view controller in a storyboard, with its
    /// navigation item. `parent` is the navigation controller holding it.
    fn scene_controller(
        &mut self,
        vc: Node,
        module: &str,
        parent: Option<ObjId>,
    ) -> Result<SceneController> {
        let vc_id = vc
            .attribute("id")
            .context("view controller without an id")?;
        let view = keyed(vc, "view", "view").ok_or_else(|| {
            unsupported(
                "view controller without a view",
                "a view controller without a view",
            )
        })?;
        let view_id = view.attribute("id").context("view without an id")?;
        let class = match vc.attribute("customClass") {
            Some(c) => match (
                vc.attribute("customModule"),
                vc.attribute("customModuleProvider"),
            ) {
                // "Inherit Module From Target": the module the nib is built
                // for, whatever module IB recorded when the class was set.
                (_, Some("target")) if !module.is_empty() => format!("{module}.{c}"),
                (Some(m), _) => format!("{m}.{c}"),
                _ => c.to_string(),
            },
            None => "UIViewController".to_string(),
        };
        let has_outlets = child(vc, "connections")
            .is_some_and(|c| c.children().any(|n| n.has_tag_name("outlet")));
        let swapper = self.a.add("UIClassSwapper");
        let mut objects = Vec::new();
        let mut navigation_item = None;
        if let Some(item) = keyed(vc, "navigationItem", "navigationItem") {
            let ni = self.navigation_item(item, &mut objects)?;
            self.a.set(swapper, "UINavigationItem", Value::Object(ni));
            navigation_item = Some(ni);
        }
        let table = if has_outlets {
            let k = self.a.string("UpstreamPlaceholder-1");
            self.a.array("NSDictionary", &[k, swapper])
        } else {
            self.a.array("NSDictionary", &[])
        };
        self.a.set(
            swapper,
            "UIExternalObjectsTableForViewLoading",
            Value::Object(table),
        );
        let vn = self.a.string(&format!("{vc_id}-view-{view_id}"));
        self.a.set(swapper, "UINibName", Value::Object(vn));
        if let Some(sid) = vc.attribute("storyboardIdentifier") {
            let s = self.a.string(sid);
            self.a
                .set(swapper, "UIStoryboardIdentifier", Value::Object(s));
        }
        if let Some(p) = parent {
            self.a
                .set(swapper, "UIParentViewController", Value::Object(p));
        }
        let cn = self.a.string(&class);
        self.a.set(swapper, "UIClassName", Value::Object(cn));
        let on = if class == "UIViewController" {
            cn
        } else {
            self.a.string("UIViewController")
        };
        self.a
            .set(swapper, "UIOriginalClassName", Value::Object(on));
        Ok(SceneController {
            id: swapper,
            objects,
            navigation_item,
        })
    }

    /// A navigation item; its object and its bar button items are added to
    /// `objects` in that order.
    fn navigation_item(&mut self, n: Node, objects: &mut Vec<ObjId>) -> Result<ObjId> {
        let ni = self.a.add("UINavigationItem");
        objects.push(ni);
        if let Some(id) = n.attribute("id") {
            self.ids.insert(id.to_string(), ni);
        }
        if let Some(t) = n.attribute("title") {
            let s = self.a.string(t);
            self.a.set(ni, "UITitle", Value::Object(s));
            let at = self.a.add("NSAttributedString");
            let s = self.a.string(t);
            self.a.set(at, "NSString", Value::Object(s));
            let d = self.a.array("NSDictionary", &[]);
            self.a.set(at, "NSAttributes", Value::Object(d));
            self.a.set(ni, "UIAttributedTitle", Value::Object(at));
        }
        for c in n.children().filter(Node::is_element) {
            let key = c.attribute("key").unwrap_or("");
            if !(c.has_tag_name("barButtonItem")
                && matches!(key, "leftBarButtonItem" | "rightBarButtonItem"))
            {
                return Err(unsupported(
                    format!("navigation item {}", c.tag_name().name()),
                    format!(
                        "navigation item <{} key=\"{key}\"> is not supported by banane yet",
                        c.tag_name().name()
                    ),
                ));
            }
        }
        if let Some(p) = n.attribute("prompt") {
            let p = self.a.string(p);
            self.a.set(ni, "UIPrompt", Value::Object(p));
        }
        // IB writes the single items, then the left items, the centre
        // groups and the right items (Navigation.storyboard, Pages.xib).
        let mut lists = Vec::new();
        for (key, one, many) in [
            (
                "leftBarButtonItem",
                "UILeftBarButtonItem",
                "UILeftBarButtonItems",
            ),
            (
                "rightBarButtonItem",
                "UIRightBarButtonItem",
                "UIRightBarButtonItems",
            ),
        ] {
            if let Some(c) = keyed(n, "barButtonItem", key) {
                let item = self.bar_button_item(c)?;
                objects.push(item);
                self.a.set(ni, one, Value::Object(item));
                lists.push((many, item));
            }
        }
        for (many, item) in &lists {
            if *many == "UIRightBarButtonItems" {
                continue;
            }
            let arr = self.a.array("NSArray", &[*item]);
            self.a.set(ni, many, Value::Object(arr));
        }
        let groups = self.a.array("NSArray", &[]);
        self.a.set(ni, "UICenterItemGroups", Value::Object(groups));
        for (many, item) in &lists {
            if *many == "UIRightBarButtonItems" {
                let arr = self.a.array("NSArray", &[*item]);
                self.a.set(ni, many, Value::Object(arr));
            }
        }
        self.a.set(ni, "UILargeTitleDisplayMode", Value::Int(0));
        Ok(ni)
    }

    /// A bar button item: a system item, or one with a title (Bars.xib).
    fn bar_button_item(&mut self, n: Node) -> Result<ObjId> {
        for c in n.children().filter(Node::is_element) {
            if !c.has_tag_name("connections") {
                return Err(unsupported(
                    format!("bar button item {}", c.tag_name().name()),
                    format!(
                        "bar button item <{}> is not supported by banane yet",
                        c.tag_name().name()
                    ),
                ));
            }
        }
        for attr in ["landscapeImage", "largeContentSizeImage"] {
            if n.attribute(attr).is_some() {
                return Err(unsupported(
                    format!("bar button item {attr}"),
                    format!("bar button items with {attr} are not supported by banane yet"),
                ));
            }
        }
        let system = match n.attribute("systemItem") {
            Some(s) => Some(lookup(SYSTEM_ITEMS, "system item", s)?),
            None if n.attribute("title").is_some() || n.attribute("image").is_some() => None,
            None => return Err(unsupported(
                "bar button item without a system item, title or image",
                "bar button items without a system item, title or image are not supported by banane yet",
            )),
        };
        // Without a style attribute an item is bordered (UIStyle 1); plain
        // (0) is not written.
        let style = lookup(
            &[("plain", 0), ("bordered", 1), ("done", 2)],
            "bar button item style",
            n.attribute("style").unwrap_or("bordered"),
        )?;
        let item = self.a.add("UIBarButtonItem");
        if let Some(id) = n.attribute("id") {
            self.ids.insert(id.to_string(), item);
        }
        if yes(n, "enabled") != Some(false) {
            self.a.set(item, "UIEnabled", Value::Bool(true));
        }
        if let Some(system) = system {
            self.a.set(item, "UIIsSystemItem", Value::Bool(true));
            self.a.set(item, "UISystemItem", Value::Int(system));
        }
        if style != 0 {
            self.a.set(item, "UIStyle", Value::Int(style));
        }
        // Flexible and fixed spaces.
        if matches!(system, Some(5 | 6)) {
            self.a.set(item, "UIHidesSharedBG", Value::Bool(true));
        }
        if let Some(w) = num(n, "width").filter(|&w| w != 0.0) {
            self.a.set(item, "UIWidth", Value::Float(w as f32));
        }
        if let Some(t) = n
            .attribute("tag")
            .and_then(|t| t.parse::<i64>().ok())
            .filter(|&t| t != 0)
        {
            self.a.set(item, "UITag", Value::Int(t));
        }
        if let Some(t) = n.attribute("title").filter(|_| system.is_none()) {
            let t = self.a.string(t);
            self.a.set(item, "UITitle", Value::Object(t));
        }
        if let Some(name) = n.attribute("image").filter(|_| system.is_none()) {
            let p = self.image(name, n.attribute("catalog"));
            self.a.set(item, "UIImage", Value::Object(p));
        }
        Ok(item)
    }

    /// The actions of a view controller's bar button items, sent to the
    /// view controller (`target`).
    fn bar_item_actions(&mut self, vc: Node, target: ObjId) -> Result<Vec<ObjId>> {
        let vc_id = vc.attribute("id");
        let mut out = Vec::new();
        let Some(item) = keyed(vc, "navigationItem", "navigationItem") else {
            return Ok(out);
        };
        for b in item.children().filter(|c| c.has_tag_name("barButtonItem")) {
            let Some(cs) = child(b, "connections") else {
                continue;
            };
            let source = b.attribute("id").and_then(|i| self.ids.get(i).copied());
            for a in cs.children().filter(Node::is_element) {
                if !a.has_tag_name("action") || a.attribute("destination") != vc_id {
                    return Err(unsupported(
                        "bar button item connection",
                        "bar button item connections other than actions sent to their view controller are not supported by banane yet",
                    ));
                }
                let k = self.a.add("UIRuntimeEventConnection");
                let l = self.a.string(a.attribute("selector").unwrap_or(""));
                self.a.set(k, "UILabel", Value::Object(l));
                self.a.set(
                    k,
                    "UISource",
                    Value::Object(source.context("bar button item id")?),
                );
                self.a.set(k, "UIDestination", Value::Object(target));
                out.push(k);
            }
        }
        Ok(out)
    }
}

/// Compiles a navigation controller scene into its nib, which holds the
/// root view controller (`root`) and the navigation bar.
fn navigation_controller(nc: Node, root: Node, module: &str, res: &Resources) -> Result<Vec<u8>> {
    for c in nc.children().filter(Node::is_element) {
        match c.tag_name().name() {
            "navigationBar" | "connections" | "modalFormSheetSimulatedSizeMetrics" => {}
            other => {
                return Err(unsupported(
                    format!("navigation controller element {other}"),
                    format!(
                        "navigation controller element <{other}> is not supported by banane yet"
                    ),
                ))
            }
        }
    }
    let bar = keyed(nc, "navigationBar", "navigationBar").ok_or_else(|| {
        unsupported(
            "navigation controller without a bar",
            "a navigation controller without a navigation bar",
        )
    })?;
    if child(bar, "subviews").is_some() || bar.attribute("barStyle").is_some() {
        return Err(unsupported(
            "navigation bar detail",
            "navigation bars with styles or subviews are not supported by banane yet",
        ));
    }
    let mut b = Builder {
        a: Builder::new_archive(),
        res,
        ids: HashMap::new(),
        module: module.to_string(),
        constrained: HashSet::new(),
        kv: Vec::new(),
    };
    // Observed order: the root view controller's storyboard placeholder
    // comes first, then the scene's own proxies.
    let root_placeholder = b.proxy("UIStoryboardPlaceholder");
    let owner = b.proxy("IBFilesOwner");
    let responder = b.proxy("IBFirstResponder");
    let placeholder = b.proxy("UIStoryboardPlaceholder");
    let nav = b.a.add("UIClassSwapper");
    let child_vc = b.scene_controller(root, module, Some(nav))?;

    // The navigation bar. Xcode writes it with its own geometry, not the
    // document's frame: 0 wide and 54 high for a form sheet
    // (conformance's Navigation.storyboard).
    let nb = b.a.add("UINavigationBar");
    b.a.set(nb, "UIBounds", geometry(&[0.0, 0.0, 0.0, 54.0]));
    b.a.set(nb, "UICenter", geometry(&[0.0, 27.0]));
    b.a.set(nb, "UIDeepDrawRect", Value::Bool(true));
    b.a.set(nb, "UIAutoresizeSubviews", Value::Bool(true));
    b.a.set(nb, "UIAutoresizingMask", Value::Int(2));
    let hug = b.a.string("{250, 250}");
    b.a.set(nb, "UIViewContentHuggingPriority", Value::Object(hug));
    b.a.set(nb, "UIViewLayoutMargins", geometry(&[0.0, 0.0, 0.0, 0.0]));
    b.a.set(nb, "UIViewLayoutMarginsAreDirectional", Value::Bool(true));
    b.a.set(nb, "UIViewSemanticContentAttribute", Value::Int(0));
    b.a.set(nb, "UIViewLargeContentStoredProperties", Value::Nil);
    b.a.set(nb, "UIIsLocked", Value::Bool(true));
    let items: Vec<ObjId> = child_vc.navigation_item.into_iter().collect();
    let arr = b.a.array("NSMutableArray", &items);
    b.a.set(nb, "UIItems", Value::Object(arr));
    b.a.set(nb, "UIDelegate", Value::Object(nav));
    b.a.set(nb, "UIBarPosition", Value::Int(2));
    b.a.set(nb, "UIBarTranslucence", Value::Int(1));
    if let Some(ni) = child_vc.navigation_item {
        b.a.set(ni, "UINavigationBar", Value::Object(nb));
    }

    if let Some(sid) = nc.attribute("storyboardIdentifier") {
        let s = b.a.string(sid);
        b.a.set(nav, "UIStoryboardIdentifier", Value::Object(s));
    }
    let children = b.a.array("NSMutableArray", &[child_vc.id]);
    b.a.set(nav, "UIChildViewControllers", Value::Object(children));
    if yes(nc, "definesPresentationContext") == Some(true) {
        b.a.set(nav, "UIDefinesPresentationContext", Value::Bool(true));
    }
    if let Some(style) = nc.attribute("modalPresentationStyle") {
        let v = lookup(PRESENTATION_STYLES, "modal presentation style", style)?;
        b.a.set(nav, "UIModalPresentationStyle", Value::Int(v));
    }
    let vcs = b.a.array("NSMutableArray", &[child_vc.id]);
    b.a.set(nav, "UIViewControllers", Value::Object(vcs));
    b.a.set(nav, "UINavigationBar", Value::Object(nb));
    let class = match nc.attribute("customClass") {
        Some(c) => runtime_class_name(c, nc, module),
        None => "UINavigationController".to_string(),
    };
    let cn = b.a.string(&class);
    b.a.set(nav, "UIClassName", Value::Object(cn));
    let on = b.a.string("UINavigationController");
    b.a.set(nav, "UIOriginalClassName", Value::Object(on));

    let top = vec![root_placeholder, owner, responder, placeholder, nav];
    let mut objects = top.clone();
    objects.push(nb);
    objects.push(child_vc.id);
    objects.extend(&child_vc.objects);
    let mut connections = vec![
        outlet(&mut b.a, "storyboard", nav, placeholder),
        outlet(&mut b.a, "storyboard", child_vc.id, root_placeholder),
        outlet(&mut b.a, "sceneViewController", owner, nav),
    ];
    connections.extend(b.bar_item_actions(root, child_vc.id)?);
    finish(&mut b.a, &top, &objects, &connections, &[]);
    Ok(b.a.to_bytes())
}

fn outlet(a: &mut Archive, label: &str, source: ObjId, dest: ObjId) -> ObjId {
    let c = a.add("UIRuntimeOutletConnection");
    let l = a.string(label);
    a.set(c, "UILabel", Value::Object(l));
    a.set(c, "UISource", Value::Object(source));
    a.set(c, "UIDestination", Value::Object(dest));
    c
}

fn finish(a: &mut Archive, top: &[ObjId], objects: &[ObjId], connections: &[ObjId], kv: &[ObjId]) {
    let t = a.array("NSArray", top);
    let o = a.array("NSArray", objects);
    let c = a.array("NSArray", connections);
    let empty = a.array("NSArray", &[]);
    let root = ObjId(0);
    a.set(root, "UINibTopLevelObjectsKey", Value::Object(t));
    a.set(root, "UINibObjectsKey", Value::Object(o));
    a.set(root, "UINibConnectionsKey", Value::Object(c));
    for k in [
        "UINibVisibleWindowsKey",
        "UINibAccessibilityConfigurationsKey",
        "UINibTraitStorageListsKey",
    ] {
        a.set(root, k, Value::Object(empty));
    }
    let kv = a.array("NSArray", kv);
    a.set(root, "UINibKeyValuePairsKey", Value::Object(kv));
    a.set(root, "IBUINibLNEVersionKey", Value::Int(1));
}

impl Builder<'_, '_, '_> {
    /// Compiles a view element and its subviews. Constraints are compiled
    /// after the whole hierarchy so they can refer to any view.
    fn view(&mut self, n: Node, _parent: Option<ObjId>) -> Result<ViewOut> {
        let tag = n.tag_name().name();
        let effect_content = tag == "view"
            && n.attribute("key") == Some("contentView")
            && n.parent_element()
                .is_some_and(|p| p.has_tag_name("visualEffectView"));
        // IB writes a collection view cell's content view as a plain view,
        // without the attributes the document gives it.
        let cell_content = tag == "view"
            && n.attribute("key") == Some("contentView")
            && n.parent_element()
                .is_some_and(|p| p.has_tag_name("collectionViewCell"));
        // The cell whose constraints this view holds in its place.
        let moved_from = n
            .parent_element()
            .filter(|p| cell_content && moves_constraints_to_content(*p));
        let class = match tag {
            "view" if effect_content => "_UIVisualEffectContentView",
            "view" => "UIView",
            "imageView" => "UIImageView",
            "button" => "UIButton",
            "textField" => "UITextField",
            "segmentedControl" => "UISegmentedControl",
            "progressView" => "UIProgressView",
            "activityIndicatorView" => "UIActivityIndicatorView",
            "switch" => "UISwitch",
            "slider" => "UISlider",
            "toolbar" => "UIToolbar",
            "navigationBar" => "UINavigationBar",
            "pageControl" => "UIPageControl",
            "mapView" => "MKMapView",
            "textView" => "UITextView",
            "label" => "UILabel",
            "stackView" => "UIStackView",
            "scrollView" => "UIScrollView",
            "visualEffectView" => "UIVisualEffectView",
            "tableViewCell" => "UITableViewCell",
            "tableViewCellContentView" => "UITableViewCellContentView",
            "collectionViewCell" => "UICollectionViewCell",
            "tableView" => "UITableView",
            "collectionView" => "UICollectionView",
            "webView" => "UIWebView",
            "window" => "UIWindow",
            other => {
                return Err(unsupported(
                    format!("view {other}"),
                    format!("<{other}> views are not supported by banane yet"),
                ))
            }
        };
        // A custom class makes the view a UIClassSwapper: the view's own
        // keys, then the class to instantiate and the class IB placed.
        let custom = n
            .attribute("customClass")
            .map(|c| runtime_class_name(c, n, &self.module));
        let id = self.a.add(if custom.is_some() {
            "UIClassSwapper"
        } else {
            class
        });
        if let Some(i) = n.attribute("id") {
            self.ids.insert(i.to_string(), id);
        }
        let mut items = Vec::new();
        // Objects IB lists after the subviews (a collection view's layout).
        let mut extra = Vec::new();
        let (x, y, w, h) = match keyed(n, "rect", "frame") {
            Some(r) => (
                num(r, "x").unwrap_or(0.0),
                num(r, "y").unwrap_or(0.0),
                num(r, "width").unwrap_or(0.0),
                num(r, "height").unwrap_or(0.0),
            ),
            None => (0.0, 0.0, 0.0, 0.0),
        };
        self.a.set(id, "UIBounds", geometry(&[0.0, 0.0, w, h]));
        self.a
            .set(id, "UICenter", geometry(&[x + w / 2.0, y + h / 2.0]));

        // Subviews first, so their objects follow this view's constraints.
        let mut sub_out = Vec::new();
        let cell = matches!(tag, "tableViewCell" | "collectionViewCell");
        if cell {
            let content = child(n, "tableViewCellContentView")
                .or_else(|| keyed(n, "view", "contentView"))
                .filter(|c| c.attribute("key") == Some("contentView"))
                .ok_or_else(|| {
                    unsupported("cell without content view", "a cell without a content view")
                })?;
            let v = self.view(content, Some(id))?;
            let mut ids = vec![v.id];
            if tag == "tableViewCell" {
                ids.push(self.separator(w, h));
            }
            let arr = self.a.array("NSMutableArray", &ids);
            self.a.set(id, "UISubviews", Value::Object(arr));
            sub_out.push(v);
        }
        if let Some(subs) = child(n, "subviews") {
            let mut ids = Vec::new();
            for s in subs.children().filter(Node::is_element) {
                let v = self.view(s, Some(id))?;
                ids.push(v.id);
                sub_out.push(v);
            }
            let arr = self.a.array("NSMutableArray", &ids);
            self.a.set(id, "UISubviews", Value::Object(arr));
        }
        if let Some(c) = keyed(n, "color", "backgroundColor") {
            let c = self.color(c)?;
            self.a.set(id, "UIBackgroundColor", Value::Object(c));
        }
        self.a.set(id, "UIDeepDrawRect", Value::Bool(true));
        // A navigation bar without an opaque attribute is opaque only when
        // it isn't translucent (Pages.xib).
        let opaque = match (tag, yes(n, "opaque")) {
            ("navigationBar", None) => yes(n, "translucent") == Some(false),
            (_, o) => o != Some(false),
        };
        if opaque || cell_content {
            self.a.set(id, "UIOpaque", Value::Bool(true));
        }
        // A stopped activity indicator that hides when stopped starts
        // hidden (conformance's Navigation.storyboard; ibtool warns).
        let hidden_spinner = tag == "activityIndicatorView"
            && yes(n, "hidesWhenStopped") == Some(true)
            && yes(n, "animating") != Some(true);
        if yes(n, "hidden") == Some(true) || hidden_spinner {
            self.a.set(id, "UIHidden", Value::Bool(true));
        }
        if let Some(tag) = n.attribute("tag").and_then(|t| t.parse::<i64>().ok()) {
            if tag != 0 {
                self.a.set(id, "UITag", Value::Int(tag));
            }
        }
        if yes(n, "multipleTouchEnabled") == Some(true) && !cell_content {
            self.a.set(id, "UIMultipleTouchEnabled", Value::Bool(true));
        }
        if yes(n, "userInteractionEnabled") == Some(false) {
            self.a
                .set(id, "UIUserInteractionDisabled", Value::Bool(true));
        }
        if let Some(alpha) = num(n, "alpha") {
            self.a.set(id, "UIAlpha", Value::Double(alpha));
        }
        if yes(n, "autoresizesSubviews") != Some(false) {
            self.a.set(id, "UIAutoresizeSubviews", Value::Bool(true));
        }
        let mask = autoresizing(n);
        if mask != 0 && !cell_content {
            self.a.set(id, "UIAutoresizingMask", Value::Int(mask));
        }
        if tag == "visualEffectView" || effect_content || tag == "window" {
            self.a
                .set(id, "UIShouldNotAdaptToMaterials", Value::Bool(true));
        }
        if let Some(m) = n.attribute("contentMode").filter(|_| !cell_content) {
            let m = content_mode(m)?;
            if m != 0 {
                self.a.set(id, "UIContentMode", Value::Int(m));
            }
        }
        if yes(n, "clearsContextBeforeDrawing") == Some(false) {
            self.a
                .set(id, "UIClearsContextBeforeDrawing", Value::Bool(false));
        }
        if yes(n, "clipsSubviews") == Some(true) && !cell_content {
            self.a.set(id, "UIClipsToBounds", Value::Bool(true));
        }
        if moved_from.is_some()
            || yes(n, "translatesAutoresizingMaskIntoConstraints") == Some(false)
                && n.attribute("id")
                    .is_some_and(|i| self.constrained.contains(i))
        {
            self.a.set(
                id,
                "UIViewDoesNotTranslateAutoresizingMaskIntoConstraints",
                Value::Bool(true),
            );
        }
        let hh = n.attribute("horizontalHuggingPriority").unwrap_or("250");
        let vh = n.attribute("verticalHuggingPriority").unwrap_or("250");
        // IB writes the priorities when they differ from what the class
        // sets for itself at runtime (observed from Xcode's output).
        let class_hugging = match class {
            "UIProgressView" => Some(("250", "750")),
            "UIActivityIndicatorView" | "UISwitch" => Some(("750", "750")),
            // Not 250/250, value not yet observed: always written.
            "UISegmentedControl" | "UISlider" | "UIToolbar" | "UINavigationBar"
            | "UIPageControl" => None,
            // The system's info, disclosure and add buttons: always written.
            "UIButton"
                if matches!(
                    n.attribute("buttonType"),
                    Some("detailDisclosure" | "infoLight" | "infoDark" | "contactAdd")
                ) =>
            {
                None
            }
            _ => Some(("250", "250")),
        };
        if class_hugging != Some((hh, vh)) {
            let s = self.a.string(&format!("{{{hh}, {vh}}}"));
            self.a
                .set(id, "UIViewContentHuggingPriority", Value::Object(s));
        }
        let hc = n
            .attribute("horizontalCompressionResistancePriority")
            .unwrap_or("750");
        let vc = n
            .attribute("verticalCompressionResistancePriority")
            .unwrap_or("750");
        if hc != "750" || vc != "750" {
            let s = self.a.string(&format!("{{{hc}, {vc}}}"));
            self.a.set(
                id,
                "UIViewContentCompressionResistancePriority",
                Value::Object(s),
            );
        }

        // Constraints, resolved against the ids seen so far (this view and
        // its subtree). The safe area guide is attached on first use.
        let mut constraint_ids = Vec::new();
        let holder = moved_from.unwrap_or(n);
        let alias = moved_from.and_then(|c| c.attribute("id"));
        let safe_area =
            keyed(holder, "viewLayoutGuide", "safeArea").and_then(|g| g.attribute("id"));
        let mut guide: Option<ObjId> = None;
        let content_guide =
            keyed(n, "viewLayoutGuide", "contentLayoutGuide").and_then(|g| g.attribute("id"));
        let frame_guide =
            keyed(n, "viewLayoutGuide", "frameLayoutGuide").and_then(|g| g.attribute("id"));
        let mut scroll_guides: [Option<ObjId>; 2] = [None, None];
        let own = if moves_constraints_to_content(n) {
            None
        } else {
            child(holder, "constraints")
        };
        if let Some(cs) = own {
            for c in cs
                .children()
                .filter(|c| c.has_tag_name("constraint") && !dropped_cell_constraint(*c))
            {
                let mut item = |name: Option<&str>, b: &mut Builder| -> Result<ObjId> {
                    let name = match name {
                        None => return Ok(id),
                        Some(x) => x,
                    };
                    if Some(name) == alias {
                        return Ok(id);
                    }
                    if Some(name) == safe_area {
                        if guide.is_none() {
                            guide = Some(b.safe_area_guide(id));
                        }
                        return Ok(guide.unwrap());
                    }
                    for (i, g) in [content_guide, frame_guide].into_iter().enumerate() {
                        if Some(name) == g {
                            if scroll_guides[i].is_none() {
                                scroll_guides[i] = Some(b.scroll_guide(id, i == 0));
                            }
                            return Ok(scroll_guides[i].unwrap());
                        }
                    }
                    b.ids.get(name).copied().ok_or_else(|| {
                        unsupported(
                            "constraint to unknown item",
                            format!("constraint item {name} is not a supported view"),
                        )
                    })
                };
                let first = item(c.attribute("firstItem"), self)?;
                let second = match c.attribute("secondItem") {
                    Some(s) => Some(item(Some(s), self)?),
                    None => None,
                };
                let k = self.a.add("NSLayoutConstraint");
                // Outlets can point at constraints.
                if let Some(i) = c.attribute("id") {
                    self.ids.insert(i.to_string(), k);
                }
                let fa = layout_attribute(c.attribute("firstAttribute").unwrap_or(""))?;
                self.a.set(k, "NSFirstItem", Value::Object(first));
                self.a.set(k, "NSFirstAttributeV2", Value::Int(fa));
                self.a.set(k, "NSFirstAttribute", Value::Int(fa));
                match c.attribute("relation") {
                    Some("lessThanOrEqual") => self.a.set(k, "NSRelation", Value::Int(-1)),
                    Some("greaterThanOrEqual") => self.a.set(k, "NSRelation", Value::Int(1)),
                    _ => {}
                }
                if let Some(m) = c.attribute("multiplier") {
                    let m: f64 = if let Some((a, b)) = m.split_once(':') {
                        a.parse::<f64>().unwrap_or(1.0) / b.parse::<f64>().unwrap_or(1.0)
                    } else {
                        m.parse().unwrap_or(1.0)
                    };
                    if m != 1.0 {
                        self.a
                            .set(k, "NSMultiplier", Value::Double(m as f32 as f64));
                    }
                }
                if let Some(s) = second {
                    let sa = layout_attribute(c.attribute("secondAttribute").unwrap_or(""))?;
                    self.a.set(k, "NSSecondItem", Value::Object(s));
                    self.a.set(k, "NSSecondAttributeV2", Value::Int(sa));
                    self.a.set(k, "NSSecondAttribute", Value::Int(sa));
                }
                let constant = num(c, "constant").unwrap_or(0.0);
                if constant != 0.0 {
                    self.a.set(k, "NSConstantV2", Value::Double(constant));
                }
                self.a.set(k, "NSShouldBeArchived", Value::Bool(true));
                if constant != 0.0 {
                    self.a.set(k, "NSConstant", Value::Double(constant));
                }
                if let Some(p) = num(c, "priority") {
                    if p != 1000.0 {
                        self.a.set(k, "NSPriority", Value::Int(p as i64));
                    }
                }
                constraint_ids.push(k);
            }
        }
        // Generated constraints aren't in the nib's objects list.
        let mut listed = Vec::new();
        if moves_constraints_to_content(n) {
            let content = sub_out[0].id;
            for attr in [5, 6, 3, 4] {
                let k = self.a.add("NSLayoutConstraint");
                self.a.set(k, "NSFirstItem", Value::Object(id));
                self.a.set(k, "NSFirstAttributeV2", Value::Int(attr));
                self.a.set(k, "NSFirstAttribute", Value::Int(attr));
                self.a.set(k, "NSSecondItem", Value::Object(content));
                self.a.set(k, "NSSecondAttributeV2", Value::Int(attr));
                self.a.set(k, "NSSecondAttribute", Value::Int(attr));
                self.a.set(k, "NSShouldBeArchived", Value::Bool(true));
                let s = self.a.string("UIIBSystemGenerated");
                self.a.set(k, "NSLayoutIdentifier", Value::Object(s));
                listed.push(k);
            }
        }
        if !constraint_ids.is_empty() || !listed.is_empty() {
            let all: Vec<ObjId> = constraint_ids.iter().chain(&listed).copied().collect();
            let arr = self.a.array("NSMutableArray", &all);
            self.a
                .set(id, "UIViewAutolayoutConstraints", Value::Object(arr));
        }
        if let Some(g) = guide {
            let arr = self.a.array("NSMutableArray", &[g]);
            self.a.set(id, "UIViewLayoutGuides", Value::Object(arr));
        }
        if let Some(c) = keyed(n, "color", "tintColor") {
            let c = self.color(c)?;
            self.a.set(id, "UITintColor", Value::Object(c));
        }
        if tag == "stackView" || tag == "mapView" {
            // IB zeroes a stack view's and a map view's layout margins.
            self.a
                .set(id, "UIViewLayoutMargins", geometry(&[0.0, 0.0, 0.0, 0.0]));
        }
        if yes(n, "insetsLayoutMarginsFromSafeArea") == Some(false) && !cell_content {
            self.a
                .set(id, "UIViewInsetsLayoutMarginsFromSafeArea", Value::Int(0));
        }
        self.a
            .set(id, "UIViewSemanticContentAttribute", Value::Int(0));
        self.a
            .set(id, "UIViewLargeContentStoredProperties", Value::Nil);

        match tag {
            "button" => self.button(n, id)?,
            "textField" => self.text_field(n, id)?,
            "segmentedControl" => self.segmented_control(n, id)?,
            "progressView" => self.progress_view(n, id)?,
            "activityIndicatorView" => self.activity_indicator(n, id)?,
            "switch" => self.switch(n, id, (x, y, w, h))?,
            "slider" => self.slider(n, id)?,
            "toolbar" => {
                for item in self.toolbar(n, id)? {
                    extra.push(Item::Leaf(item));
                }
            }
            "navigationBar" => {
                for item in self.navigation_bar(n, id)? {
                    extra.push(item);
                }
            }
            "pageControl" => self.page_control(n, id)?,
            "mapView" => self.map_view(n, id)?,
            "window" => {
                // Xcode 3's "Visible at Launch" lists the window in the
                // nib's visible windows, not yet observed.
                if yes(n, "visibleAtLaunch") == Some(true) {
                    return Err(unsupported(
                        "window visible at launch",
                        "windows visible at launch are not supported by banane yet",
                    ));
                }
                if yes(n, "resizesToFullScreen") != Some(false) {
                    self.a.set(id, "UIResizesToFullScreen", Value::Bool(true));
                }
            }
            "textView" => self.text_view(n, id)?,
            "stackView" => self.stack_view(n, id, &sub_out)?,
            "scrollView" => self.scroll_view(n, id)?,
            "tableView" => self.table_view(n, id)?,
            "webView" => {
                // Xcode 27.2 still compiles UIWebView, with a deprecation
                // warning (conformance's Web.xib).
                if child(n, "dataDetectorType").is_some()
                    || n.attribute("scalesPageToFit").is_some()
                {
                    return Err(unsupported(
                        "web view options",
                        "web view data detectors and page scaling are not supported by banane yet",
                    ));
                }
                self.a.set(id, "UIDelegate", Value::Nil);
                self.a.set(id, "UIDataDetectorTypes", Value::Int(1));
            }
            "collectionView" => {
                let layout = self.collection_view(n, id)?;
                extra.push(Item::Leaf(layout));
            }
            "tableViewCell" | "collectionViewCell" => {
                let s = self.a.string(n.attribute("reuseIdentifier").unwrap_or(""));
                if n.attribute("reuseIdentifier").is_some() {
                    self.a.set(id, "UIReuseIdentifier", Value::Object(s));
                }
                if tag == "tableViewCell" {
                    let selection = lookup(
                        &[("none", 0), ("blue", 1), ("gray", 2), ("default", 3)],
                        "selection style",
                        n.attribute("selectionStyle").unwrap_or("default"),
                    )?;
                    if selection != 3 {
                        self.a.set(id, "UISelectionStyle", Value::Int(selection));
                    }
                    let indent = num(n, "indentationWidth").unwrap_or(10.0);
                    self.a
                        .set(id, "UIIndentationWidth", Value::Float(indent as f32));
                    if keyed(n, "color", "backgroundColor").is_some() {
                        self.a
                            .set(id, "UITableCellBackgroundColorSet", Value::Bool(true));
                    }
                }
                self.a.set(id, "UISystemBackgroundView", Value::Nil);
                self.a.set(id, "UIContentConfigurationView", Value::Nil);
                self.a
                    .set(id, "UIContentView", Value::Object(sub_out[0].id));
                if tag == "tableViewCell" {
                    for k in ["UITextLabel", "UIDetailTextLabel", "UIImageView"] {
                        self.a.set(id, k, Value::Nil);
                    }
                }
            }
            "visualEffectView" => {
                let content = keyed(n, "view", "contentView").ok_or_else(|| {
                    unsupported(
                        "visual effect view without content",
                        "a visual effect view without a content view",
                    )
                })?;
                let effect = self.visual_effect(n)?;
                self.a
                    .set(id, "UIVisualEffectViewEffect", Value::Object(effect));
                self.a.set(id, "UIVisualEffectViewGroupName", Value::Nil);
                let v = self.view(content, Some(id))?;
                self.a
                    .set(id, "UIVisualEffectViewContentView", Value::Object(v.id));
                sub_out.push(v);
            }
            "imageView" => {
                if let Some(name) = n.attribute("image") {
                    let p = self.a.add("UIImageNibPlaceholder");
                    self.a.set(p, "UIImageWidth", Value::Float(1.0));
                    self.a.set(p, "UIImageHeight", Value::Float(1.0));
                    let s = self.a.string(name);
                    self.a.set(p, "UIResourceName", Value::Object(s));
                    self.a.set(p, "UISystemSymbolResourceName", Value::Nil);
                    self.a.set(p, "UISymbolImageConfiguration", Value::Nil);
                    self.a.set(p, "UIResourceCatalogName", Value::Nil);
                    self.a.set(id, "UIImage", Value::Object(p));
                }
                if n.attribute("highlightedImage").is_some() || child(n, "imageReference").is_some()
                {
                    return Err(unsupported("image view image reference", "image views with highlighted or symbol images are not supported by banane yet"));
                }
            }
            "label" => {
                if child(n, "attributedString").is_some() {
                    return Err(unsupported(
                        "attributed label text",
                        "labels with attributed text are not supported by banane yet",
                    ));
                }
                if let Some(t) = n.attribute("text") {
                    let s = self.a.string(t);
                    self.a.set(id, "UIText", Value::Object(s));
                }
                if yes(n, "adjustsFontForContentSizeCategory") == Some(true) {
                    self.a
                        .set(id, "UIAdjustsFontForContentSizeCategory", Value::Bool(true));
                }
                if let Some(f) = keyed(n, "fontDescription", "fontDescription") {
                    let f = self.font(f)?;
                    self.a.set(id, "UIFont", Value::Object(f));
                }
                // `<nil key="textColor"/>` is the default: the dynamic
                // label colour, which keeps following the trait collection.
                let default_color = n
                    .children()
                    .any(|c| c.has_tag_name("nil") && c.attribute("key") == Some("textColor"));
                if let Some(c) = keyed(n, "color", "textColor") {
                    let c = self.color(c)?;
                    self.a.set(id, "UITextColor", Value::Object(c));
                } else {
                    // No colour at all is written as the label colour too,
                    // but fixed (Tabs.xib).
                    let c = self.label_color();
                    self.a.set(id, "UITextColor", Value::Object(c));
                }
                if let Some(c) = keyed(n, "color", "shadowColor") {
                    let c = self.color(c)?;
                    self.a.set(id, "UIShadowColor", Value::Object(c));
                }
                let offset = keyed(n, "size", "shadowOffset")
                    .map(|o| {
                        [
                            num(o, "width").unwrap_or(0.0),
                            num(o, "height").unwrap_or(0.0),
                        ]
                    })
                    .unwrap_or([0.0, -1.0]);
                self.a.set(id, "UIShadowOffset", geometry(&offset));
                if let Some(lines) = n
                    .attribute("numberOfLines")
                    .and_then(|v| v.parse::<i64>().ok())
                {
                    if lines != 1 {
                        self.a.set(id, "UINumberOfLines", Value::Int(lines));
                    }
                }
                let align = match n.attribute("textAlignment") {
                    None | Some("left") => 0,
                    Some("center") => 1,
                    Some("right") => 2,
                    Some("justified") => 3,
                    Some("natural") => 4,
                    Some(o) => {
                        return Err(unsupported(
                            format!("text alignment {o}"),
                            format!("text alignment {o}"),
                        ))
                    }
                };
                let baseline = lookup(
                    &[("alignBaselines", 0), ("alignCenters", 1), ("none", 2)],
                    "baseline adjustment",
                    n.attribute("baselineAdjustment")
                        .unwrap_or("alignBaselines"),
                )?;
                if baseline != 0 {
                    self.a.set(id, "UIBaselineAdjustment", Value::Int(baseline));
                }
                let line_break = lookup(
                    &[
                        ("wordWrap", 0),
                        ("characterWrap", 1),
                        ("clip", 2),
                        ("headTruncation", 3),
                        ("tailTruncation", 4),
                        ("middleTruncation", 5),
                    ],
                    "line break mode",
                    n.attribute("lineBreakMode").unwrap_or("tailTruncation"),
                )?;
                if line_break != 4 {
                    self.a.set(id, "UILineBreakMode", Value::Int(line_break));
                }
                let scale = num(n, "minimumScaleFactor");
                if yes(n, "adjustsFontSizeToFit") == Some(true) {
                    self.a.set(id, "UIAdjustsFontSizeToFit", Value::Bool(true));
                    // IB derives a minimum size from the scale factor and
                    // the font's point size.
                    let size = keyed(n, "fontDescription", "fontDescription")
                        .and_then(|f| num(f, "pointSize"))
                        .unwrap_or(17.0);
                    let min = scale.map(|s| s * size).unwrap_or(0.0);
                    self.a
                        .set(id, "UIMinimumFontSize", Value::Float(min as f32));
                }
                self.a.set(id, "UITextAlignment", Value::Int(align));
                if let Some(s) = scale {
                    self.a
                        .set(id, "UIMinimumScaleFactor", Value::Float(s as f32));
                }
                if let Some(w) = num(n, "preferredMaxLayoutWidth") {
                    self.a
                        .set(id, "UIPreferredMaxLayoutWidth", Value::Float(w as f32));
                }
                self.a.set(
                    id,
                    "UIDisableUpdateTextColorOnTraitCollectionChange",
                    Value::Bool(!default_color),
                );
            }
            _ => {}
        }

        // IB keeps a placeholder for each layout guide the view declares
        // (safe area, scroll content and frame) in the objects list.
        for _ in n.children().filter(|c| c.has_tag_name("viewLayoutGuide")) {
            let g = self.a.add("UILayoutGuide");
            self.a.set(g, "UILayoutGuideOwningView", Value::Nil);
            let s = self.a.string("");
            self.a.set(g, "UILayoutGuideIdentifier", Value::Object(s));
            self.a
                .set(g, "UILayoutGuideOwningViewIsLocked", Value::Bool(false));
            self.a
                .set(g, "UILayoutGuideShouldBeArchived", Value::Bool(false));
            self.a.set(
                g,
                "UILayoutGuideAllowsNegativeDimensions",
                Value::Bool(false),
            );
            items.push(Item::Leaf(g));
        }
        if let Some(name) = custom {
            let s = self.a.string(&name);
            self.a.set(id, "UIClassName", Value::Object(s));
            let o = self.a.string(class);
            self.a.set(id, "UIOriginalClassName", Value::Object(o));
        }
        // Then the constraints and the subviews. A table view cell lists
        // its content view's subviews as its own, and a collection view
        // cell lists them instead of the content view.
        items.extend(constraint_ids.into_iter().map(Item::Leaf));
        for mut s in sub_out {
            match tag {
                "tableViewCell" => {
                    let (views, rest): (Vec<Item>, Vec<Item>) = std::mem::take(&mut s.items)
                        .into_iter()
                        .partition(|i| matches!(i, Item::View(_)));
                    s.items = rest;
                    items.push(Item::View(s));
                    items.extend(views);
                }
                "collectionViewCell" => {
                    // Its subviews, then the constraints moved to its
                    // content view (conformance's Extras.xib, Web.xib).
                    let (views, rest): (Vec<Item>, Vec<Item>) = std::mem::take(&mut s.items)
                        .into_iter()
                        .partition(|i| matches!(i, Item::View(_)));
                    items.extend(views);
                    items.extend(rest);
                }
                _ => items.push(Item::View(s)),
            }
        }
        items.extend(extra);
        Ok(ViewOut { id, items })
    }

    /// The safe area layout guide UIKit expects, with its system constraints.
    fn safe_area_guide(&mut self, view: ObjId) -> ObjId {
        let g = self.a.add("UILayoutGuide");
        self.a
            .set(g, "UILayoutGuideOwningView", Value::Object(view));
        let s = self.a.string("UIViewSafeAreaLayoutGuide");
        self.a.set(g, "UILayoutGuideIdentifier", Value::Object(s));
        self.a
            .set(g, "UILayoutGuideOwningViewIsLocked", Value::Bool(true));
        self.a
            .set(g, "UILayoutGuideShouldBeArchived", Value::Bool(true));
        self.a.set(
            g,
            "UILayoutGuideAllowsNegativeDimensions",
            Value::Bool(true),
        );
        let mut cs = Vec::new();
        for (first, second, attr, name) in [
            (g, view, 3, "top"),
            (g, view, 1, "left"),
            (view, g, 4, "bottom"),
            (view, g, 2, "right"),
        ] {
            let k = self.a.add("NSLayoutConstraint");
            self.a.set(k, "NSFirstItem", Value::Object(first));
            self.a.set(k, "NSFirstAttributeV2", Value::Int(attr));
            self.a.set(k, "NSFirstAttribute", Value::Int(attr));
            self.a.set(k, "NSSecondItem", Value::Object(second));
            self.a.set(k, "NSSecondAttributeV2", Value::Int(attr));
            self.a.set(k, "NSSecondAttribute", Value::Int(attr));
            self.a.set(k, "NSShouldBeArchived", Value::Bool(false));
            let s = self.a.string(&format!("UIViewSafeAreaLayoutGuide-{name}"));
            self.a.set(k, "NSLayoutIdentifier", Value::Object(s));
            cs.push(k);
        }
        let arr = self.a.array("NSArray", &cs);
        self.a
            .set(g, "UILayoutGuideSystemConstraints", Value::Object(arr));
        g
    }
}

impl Builder<'_, '_, '_> {
    /// A scroll view's content or frame layout guide, with the system
    /// constraints UIKit gives it.
    fn scroll_guide(&mut self, view: ObjId, content: bool) -> ObjId {
        let g = self.a.add(if content {
            "_UIScrollViewLayoutGuide"
        } else {
            "UILayoutGuide"
        });
        let name = if content {
            "UIScrollView-contentLayoutGuide"
        } else {
            "UIScrollView-frameLayoutGuide"
        };
        self.a
            .set(g, "UILayoutGuideOwningView", Value::Object(view));
        let s = self.a.string(name);
        self.a.set(g, "UILayoutGuideIdentifier", Value::Object(s));
        self.a
            .set(g, "UILayoutGuideOwningViewIsLocked", Value::Bool(true));
        self.a
            .set(g, "UILayoutGuideShouldBeArchived", Value::Bool(false));
        self.a.set(
            g,
            "UILayoutGuideAllowsNegativeDimensions",
            Value::Bool(false),
        );
        let attrs: &[(i64, &str)] = if content {
            &[(1, "minX"), (3, "minY")]
        } else {
            &[(1, "minX"), (3, "minY"), (7, "width"), (8, "height")]
        };
        let mut cs = Vec::new();
        for (attr, suffix) in attrs {
            let k = self.a.add("NSLayoutConstraint");
            self.a.set(k, "NSFirstItem", Value::Object(g));
            self.a.set(k, "NSFirstAttributeV2", Value::Int(*attr));
            self.a.set(k, "NSFirstAttribute", Value::Int(*attr));
            self.a.set(k, "NSSecondItem", Value::Object(view));
            self.a.set(k, "NSSecondAttributeV2", Value::Int(*attr));
            self.a.set(k, "NSSecondAttribute", Value::Int(*attr));
            self.a.set(k, "NSShouldBeArchived", Value::Bool(false));
            let s = self.a.string(&format!("{name}-{suffix}"));
            self.a.set(k, "NSLayoutIdentifier", Value::Object(s));
            cs.push(k);
        }
        let arr = self.a.array("NSArray", &cs);
        self.a
            .set(g, "UILayoutGuideSystemConstraints", Value::Object(arr));
        g
    }

    /// UIStackView: its arranged subviews (all of its subviews in a xib)
    /// and layout settings.
    fn stack_view(&mut self, n: Node, id: ObjId, subs: &[ViewOut]) -> Result<()> {
        for a in n.attributes() {
            if let "baselineRelativeArrangement" | "layoutMarginsRelativeArrangement" = a.name() {
                return Err(unsupported(
                    format!("stack view {}", a.name()),
                    format!(
                        "stack view attribute {} is not supported by banane yet",
                        a.name()
                    ),
                ));
            }
        }
        let ids: Vec<ObjId> = subs.iter().map(|s| s.id).collect();
        let arr = self.a.array("NSArray", &ids);
        self.a
            .set(id, "UIStackViewArrangedSubviews", Value::Object(arr));
        let axis = lookup(
            &[("horizontal", 0), ("vertical", 1)],
            "stack view axis",
            n.attribute("axis").unwrap_or("horizontal"),
        )?;
        let distribution = lookup(
            &[
                ("fill", 0),
                ("fillEqually", 1),
                ("fillProportionally", 2),
                ("equalSpacing", 3),
                ("equalCentering", 4),
            ],
            "stack view distribution",
            n.attribute("distribution").unwrap_or("fill"),
        )?;
        let alignment = lookup(
            &[
                ("fill", 0),
                ("leading", 1),
                ("top", 1),
                ("firstBaseline", 2),
                ("center", 3),
                ("trailing", 4),
                ("bottom", 4),
                ("lastBaseline", 5),
            ],
            "stack view alignment",
            n.attribute("alignment").unwrap_or("fill"),
        )?;
        self.a.set(id, "UIStackViewAxis", Value::Int(axis));
        self.a
            .set(id, "UIStackViewDistribution", Value::Int(distribution));
        self.a
            .set(id, "UIStackViewAlignment", Value::Int(alignment));
        self.a.set(
            id,
            "UIStackViewSpacing",
            Value::Double(num(n, "spacing").unwrap_or(0.0)),
        );
        self.a
            .set(id, "UIStackViewBaselineRelative", Value::Bool(false));
        self.a
            .set(id, "UIStackViewLayoutMarginsRelative", Value::Bool(false));
        Ok(())
    }

    /// UIScrollView's keys. Attributes not yet observed in Xcode's
    /// output are reported as unsupported.
    fn scroll_view(&mut self, n: Node, id: ObjId) -> Result<()> {
        for a in n.attributes() {
            match a.name() {
                "showsHorizontalScrollIndicator"
                | "alwaysBounceVertical"
                | "showsVerticalScrollIndicator"
                | "alwaysBounceHorizontal"
                | "pagingEnabled"
                | "keyboardDismissMode"
                | "bouncesZoom" => {}
                "bounces"
                | "directionalLockEnabled"
                | "scrollEnabled"
                | "delaysContentTouches"
                | "canCancelContentTouches"
                | "minimumZoomScale"
                | "maximumZoomScale"
                | "indicatorStyle"
                | "contentInsetAdjustmentBehavior" => {
                    return Err(unsupported(
                        format!("scroll view {}", a.name()),
                        format!(
                            "scroll view attribute {} is not supported by banane yet",
                            a.name()
                        ),
                    ))
                }
                _ => {}
            }
        }
        self.a.set(
            id,
            "UIScrollViewIndicatorInsetAdjustmentBehavior",
            Value::Int(1),
        );
        if yes(n, "showsHorizontalScrollIndicator") == Some(false) {
            self.a
                .set(id, "UIShowsHorizontalScrollIndicator", Value::Bool(false));
        }
        // Observed: table views leave the vertical indicator key out.
        if yes(n, "showsVerticalScrollIndicator") == Some(false) && !n.has_tag_name("tableView") {
            self.a
                .set(id, "UIShowsVerticalScrollIndicator", Value::Bool(false));
        }
        if yes(n, "pagingEnabled") == Some(true) {
            self.a.set(id, "UIPagingEnabled", Value::Bool(true));
        }
        let bounces_zoom = yes(n, "bouncesZoom") != Some(false);
        let keyboard = lookup(
            &[("none", 0), ("onDrag", 1), ("interactive", 2)],
            "keyboard dismiss mode",
            n.attribute("keyboardDismissMode").unwrap_or("none"),
        )?;
        if bounces_zoom {
            self.a.set(id, "UIBouncesZoom", Value::Bool(true));
        }
        if yes(n, "alwaysBounceHorizontal") == Some(true) {
            self.a
                .set(id, "UIAlwaysBounceHorizontal", Value::Bool(true));
        }
        if yes(n, "alwaysBounceVertical") == Some(true) {
            self.a.set(id, "UIAlwaysBounceVertical", Value::Bool(true));
        }
        if keyboard != 0 {
            self.a
                .set(id, "UIKeyboardDismissMode", Value::Int(keyboard));
        }
        self.a.set(
            id,
            "UIScrollViewContentInsetAdjustmentBehavior",
            Value::Int(0),
        );
        Ok(())
    }

    /// The separator IB places in a table view cell, along its bottom edge.
    fn separator(&mut self, w: f64, h: f64) -> ObjId {
        let id = self.a.add("_UITableViewCellSeparatorView");
        let inset = 8.0;
        self.a
            .set(id, "UIBounds", geometry(&[0.0, 0.0, w - inset, 1.0]));
        self.a
            .set(id, "UICenter", geometry(&[(inset + w) / 2.0, h - 0.5]));
        self.a.set(id, "UIDeepDrawRect", Value::Bool(true));
        self.a.set(id, "UIOpaque", Value::Bool(true));
        self.a.set(id, "UIAutoresizeSubviews", Value::Bool(true));
        self.a
            .set(id, "UIViewSemanticContentAttribute", Value::Int(0));
        self.a
            .set(id, "UIViewLargeContentStoredProperties", Value::Nil);
        id
    }

    /// UITableView's keys. Only the inset grouped style has been observed
    /// in Xcode's output so far.
    fn table_view(&mut self, n: Node, id: ObjId) -> Result<()> {
        if child(n, "prototypes").is_some() || child(n, "sections").is_some() {
            return Err(unsupported(
                "table view content",
                "table views with prototype cells or static sections are not supported by banane yet",
            ));
        }
        self.scroll_view(n, id)?;
        let (style, ui_style) = match n.attribute("style").unwrap_or("plain") {
            "plain" => (0, 0),
            "grouped" => (1, 1),
            "insetGrouped" => (2, 1),
            other => {
                return Err(unsupported(
                    format!("table view style {other}"),
                    format!("table view style {other} is not supported by banane yet"),
                ))
            }
        };
        self.a.set(id, "UITableViewStyle", Value::Int(style));
        self.a.set(id, "UIStyle", Value::Int(ui_style));
        let sep = lookup(
            &[("none", 0), ("default", 1), ("singleLine", 1)],
            "table view separator style",
            n.attribute("separatorStyle").unwrap_or("default"),
        )?;
        if sep == 0 {
            // Xcode writes no separator only under the iOS 9 key.
            self.a
                .set(id, "UISeparatorStyleIOS9AndLater", Value::Int(0));
        } else {
            self.a.set(id, "UISeparatorStyle", Value::Int(sep));
            self.a
                .set(id, "UISeparatorStyleIOS5AndLater", Value::Int(sep));
        }
        self.a.set(id, "UIPrefetchingEnabled", Value::Bool(true));
        for (attr, key) in [
            ("rowHeight", "UIRowHeight"),
            ("sectionHeaderHeight", "UISectionHeaderHeight"),
            ("sectionFooterHeight", "UISectionFooterHeight"),
            ("estimatedRowHeight", "UIEstimatedRowHeight"),
            (
                "estimatedSectionHeaderHeight",
                "UIEstimatedSectionHeaderHeight",
            ),
            (
                "estimatedSectionFooterHeight",
                "UIEstimatedSectionFooterHeight",
            ),
        ] {
            // Absent estimates are 0; absent heights are automatic.
            let default = if attr.starts_with("estimated") {
                0.0
            } else {
                -1.0
            };
            let v = num(n, attr).unwrap_or(default);
            self.a.set(id, key, Value::Float(v as f32));
        }
        self.a.set(id, "UIFillerRowHeight", Value::Double(0.0));
        self.a
            .set(id, "UISectionHeaderTopPadding", Value::Double(-1.0));
        self.a
            .set(id, "UIInsetsContentViewsToSafeArea", Value::Bool(true));
        if let Some(c) = keyed(n, "color", "separatorColor") {
            let c = self.color(c)?;
            self.a.set(id, "UISeparatorColor", Value::Object(c));
        }
        self.a.set(id, "UISeparatorInsetReference", Value::Int(0));
        Ok(())
    }

    /// UICollectionView's keys; returns its flow layout, which IB lists
    /// among the objects.
    fn collection_view(&mut self, n: Node, id: ObjId) -> Result<ObjId> {
        if n.attribute("dataMode").is_some_and(|m| m != "none") || child(n, "cells").is_some() {
            return Err(unsupported(
                "collection view prototypes",
                "collection views with prototype cells are not supported by banane yet",
            ));
        }
        self.scroll_view(n, id)?;
        let Some(l) = keyed(n, "collectionViewFlowLayout", "collectionViewLayout") else {
            return Err(unsupported(
                "collection view layout",
                "collection views without a flow layout are not supported by banane yet",
            ));
        };
        for a in l.attributes() {
            match (a.name(), a.value()) {
                ("key" | "id", _) => {}
                ("minimumLineSpacing" | "minimumInteritemSpacing" | "scrollDirection", _) => {}
                (name, _) => {
                    return Err(unsupported(
                        format!("flow layout {name}"),
                        format!("flow layout attribute {name} is not supported by banane yet"),
                    ))
                }
            }
        }
        // Keys IB writes when they differ from the layout's defaults, in
        // name order.
        let mut keys: Vec<(&str, Value)> = Vec::new();
        for (attr, key) in [
            ("minimumInteritemSpacing", "UIInteritemSpacing"),
            ("minimumLineSpacing", "UILineSpacing"),
        ] {
            let v = num(l, attr).unwrap_or(10.0);
            if v != 10.0 {
                keys.push((key, Value::Float(v as f32)));
            }
        }
        let direction = lookup(
            &[("vertical", 0), ("horizontal", 1)],
            "scroll direction",
            l.attribute("scrollDirection").unwrap_or("vertical"),
        )?;
        if direction != 0 {
            keys.push(("UIScrollDirection", Value::Int(direction)));
        }
        for c in l.children().filter(Node::is_element) {
            let key = c.attribute("key").unwrap_or("");
            match (c.tag_name().name(), key) {
                ("size", "itemSize") => {
                    let (w, h) = (
                        num(c, "width").unwrap_or(0.0),
                        num(c, "height").unwrap_or(0.0),
                    );
                    if (w, h) != (50.0, 50.0) {
                        keys.push(("UIItemSize", geometry(&[w, h])));
                    }
                }
                ("size", "headerReferenceSize" | "footerReferenceSize") => {
                    let (w, h) = (
                        num(c, "width").unwrap_or(0.0),
                        num(c, "height").unwrap_or(0.0),
                    );
                    if (w, h) != (0.0, 0.0) {
                        let k = if key == "headerReferenceSize" {
                            "UIHeaderReferenceSize"
                        } else {
                            "UIFooterReferenceSize"
                        };
                        keys.push((k, geometry(&[w, h])));
                    }
                }
                ("inset", "sectionInset") => {
                    let v = |k| num(c, k).unwrap_or(0.0);
                    let inset = [v("minY"), v("minX"), v("maxY"), v("maxX")];
                    if inset != [0.0; 4] {
                        keys.push(("UISectionInset", geometry(&inset)));
                    }
                }
                (tag, key) => {
                    return Err(unsupported(
                        format!("flow layout {tag} {key}"),
                        format!("flow layout <{tag} key=\"{key}\"> is not supported by banane yet"),
                    ))
                }
            }
        }
        // Xcode writes these in name order, except that the header size
        // comes before the footer size (conformance's Extras.xib).
        let order = |k: &str| {
            if k == "UIHeaderReferenceSize" {
                "UIFooterReferenceSize0"
            } else if k == "UIFooterReferenceSize" {
                "UIFooterReferenceSize1"
            } else {
                k
            }
            .to_string()
        };
        keys.sort_by_key(|a| order(a.0));
        let layout = self.a.add("UICollectionViewFlowLayout");
        for (k, v) in keys {
            self.a.set(layout, k, v);
        }
        self.a.set(id, "UICollectionLayout", Value::Object(layout));
        self.a.set(
            id,
            "UIAllowsUserInitiatedMultipleSelection",
            Value::Bool(true),
        );
        self.a
            .set(id, "UICollectionViewPrefetchingEnabled", Value::Bool(true));
        Ok(layout)
    }

    /// The effect of a visual effect view. Only blur styles observed in
    /// Xcode's output are supported.
    fn visual_effect(&mut self, n: Node) -> Result<ObjId> {
        let Some(blur) = child(n, "blurEffect") else {
            return Err(unsupported(
                "visual effect",
                "visual effects other than blurs are not supported by banane yet",
            ));
        };
        let style = blur.attribute("style").unwrap_or("");
        // (material style, automatic style, style), as Xcode writes them.
        let (material, automatic, legacy) = match style {
            "extraLight" => (None, None, 0),
            "light" => (None, None, 1),
            "dark" => (None, None, 2),
            "regular" => (None, Some(4), 1),
            "prominent" => (None, Some(5), 0),
            "systemThinMaterial" => (Some(7), Some(4), 1),
            "systemMaterial" => (Some(8), Some(4), 1),
            "systemChromeMaterial" => (Some(10), Some(5), 0),
            other => {
                return Err(unsupported(
                    format!("blur style {other}"),
                    format!("blur style {other} is not supported by banane yet"),
                ))
            }
        };
        let e = self.a.add("UIBlurEffect");
        if let Some(m) = material {
            self.a.set(e, "UIBlurEffectMaterialStyle", Value::Int(m));
        }
        if let Some(a) = automatic {
            self.a.set(e, "UIBlurEffectAutomaticStyle", Value::Int(a));
        }
        self.a.set(e, "UIBlurEffectStyle", Value::Int(legacy));
        Ok(e)
    }
}

/// A collection view cell whose content view has no IB id. Xcode 27.2
/// moves such a cell's constraints and safe area to its content view,
/// reading the cell as the content view, and pins the cell to the content
/// view with four generated constraints (conformance's Extras.xib). With an
/// id, it drops the constraints that refer to the cell instead (Lists.xib).
fn moves_constraints_to_content(cell: Node) -> bool {
    cell.has_tag_name("collectionViewCell")
        && keyed(cell, "view", "contentView").is_some_and(|v| v.attribute("id").is_none())
}

/// Xcode 27.2 drops a constraint that a collection view cell holds and that
/// refers to the cell itself (observed in conformance's Lists.xib), unless
/// it moves the cell's constraints to the content view.
fn dropped_cell_constraint(c: Node) -> bool {
    let Some(cell) = c
        .parent()
        .and_then(|p| p.parent())
        .filter(|o| o.has_tag_name("collectionViewCell") && !moves_constraints_to_content(*o))
    else {
        return false;
    };
    let cell_id = cell.attribute("id");
    c.attribute("firstItem").is_none()
        || c.attribute("firstItem") == cell_id
        || c.attribute("secondItem") == cell_id
}

/// The IB ids of every view a constraint under `root` refers to. A
/// constraint without a first item belongs to the view that holds it.
fn constrained_ids(root: Node) -> HashSet<String> {
    let mut ids = HashSet::new();
    // A stack view constrains its arranged subviews itself.
    for s in root.descendants().filter(|n| n.has_tag_name("stackView")) {
        if let Some(subs) = child(s, "subviews") {
            for v in subs.children().filter(Node::is_element) {
                if let Some(i) = v.attribute("id") {
                    ids.insert(i.to_string());
                }
            }
        }
    }
    for c in root
        .descendants()
        .filter(|n| n.has_tag_name("constraint") && !dropped_cell_constraint(*n))
    {
        for attr in ["firstItem", "secondItem"] {
            if let Some(i) = c.attribute(attr) {
                ids.insert(i.to_string());
            }
        }
        if c.attribute("firstItem").is_none() {
            // <constraints> sits in the view that owns the constraint.
            if let Some(owner) = c.parent().and_then(|p| p.parent()) {
                if let Some(i) = owner.attribute("id") {
                    ids.insert(i.to_string());
                }
            }
        }
    }
    ids
}

/// The Objective-C runtime name of an element's custom class. A class in a
/// Swift module gets its mangled runtime name (`_TtC6Module5Class`), as
/// Swift registers it; a class without a module keeps its name.
fn runtime_class_name(class: &str, n: Node, target_module: &str) -> String {
    let module = match (
        n.attribute("customModule"),
        n.attribute("customModuleProvider"),
    ) {
        // "Inherit Module From Target": the module the nib is built for,
        // whatever module IB recorded when the class was set.
        (_, Some("target")) if !target_module.is_empty() => target_module,
        (Some(m), _) => m,
        _ => return class.to_string(),
    };
    format!("_TtC{}{}{}{}", module.len(), module, class.len(), class)
}

impl Builder<'_, '_, '_> {
    /// `UIColor.labelColor`, the colour of a label left at its default.
    fn label_color(&mut self) -> ObjId {
        let id = self.a.add("UIColor");
        let s = self.a.string("labelColor");
        self.a.set(id, "UISystemColorName", Value::Object(s));
        self.a.set(id, "UIColorComponentCount", Value::Int(2));
        self.a.set(id, "UIWhite", Value::Float(0.0));
        self.a.set(id, "UIAlpha", Value::Float(1.0));
        self.a.set(id, "NSWhite", Value::Data(b"0".to_vec()));
        self.a.set(id, "NSColorSpace", Value::Int(4));
        id
    }
}

impl Builder<'_, '_, '_> {
    /// UIButton's keys: per-state content, type, font, insets and
    /// configuration, in the order IB writes them.
    fn button(&mut self, n: Node, id: ObjId) -> Result<()> {
        for (attr, default) in [
            ("contentHorizontalAlignment", "center"),
            ("contentVerticalAlignment", "center"),
        ] {
            if let Some(v) = n.attribute(attr) {
                if v != default {
                    return Err(unsupported(
                        format!("button {attr} {v}"),
                        format!("buttons with {attr} {v} are not supported by banane yet"),
                    ));
                }
            }
        }
        let config = keyed(n, "buttonConfiguration", "configuration");
        // The system's own buttons draw themselves: IB stores no title
        // content or font for them, whatever the document says.
        let system_type = match n.attribute("buttonType") {
            Some("detailDisclosure") => Some(2),
            Some("infoLight") => Some(3),
            Some("infoDark") => Some(4),
            Some("contactAdd") => Some(5),
            _ => None,
        };
        if yes(n, "enabled") == Some(false) {
            self.a.set(id, "UIDisabled", Value::Bool(true));
        }
        if config.is_none() && system_type.is_none() {
            let mut states: Vec<(i64, Node)> = Vec::new();
            for s in n.children().filter(|c| c.has_tag_name("state")) {
                let k = match s.attribute("key").unwrap_or("") {
                    "normal" => 0,
                    "highlighted" => 1,
                    "disabled" => 2,
                    "selected" => 4,
                    other => {
                        return Err(unsupported(
                            format!("button state {other}"),
                            format!("button state {other}"),
                        ))
                    }
                };
                states.push((k, s));
            }
            states.sort_by_key(|s| s.0);
            let mut items = Vec::new();
            for (k, s) in states {
                let key = self.a.add("NSNumber");
                self.a.set(key, "NS.intval", Value::Int(k));
                let content = self.a.add("UIButtonContent");
                if let Some(title) = s.attribute("title") {
                    let t = self.a.string(title);
                    self.a.set(content, "UITitle", Value::Object(t));
                }
                if let Some(image) = s.attribute("image") {
                    let i = self.image(image, s.attribute("catalog"));
                    self.a.set(content, "UIImage", Value::Object(i));
                }
                if let Some(c) = keyed(s, "color", "titleColor") {
                    let c = self.color(c)?;
                    self.a.set(content, "UITitleColor", Value::Object(c));
                }
                if let Some(c) = keyed(s, "color", "titleShadowColor") {
                    let c = self.color(c)?;
                    self.a.set(content, "UIShadowColor", Value::Object(c));
                }
                if s.children().any(|c| {
                    c.is_element()
                        && !(c.has_tag_name("color")
                            && matches!(
                                c.attribute("key"),
                                Some("titleColor" | "titleShadowColor")
                            ))
                }) {
                    return Err(unsupported(
                        "button state detail",
                        "button states with attributed titles or background images are not supported by banane yet",
                    ));
                }
                items.push(key);
                items.push(content);
            }
            if !items.is_empty() {
                let d = self.a.array("NSMutableDictionary", &items);
                self.a.set(id, "UIButtonStatefulContent", Value::Object(d));
            }
        }
        let line_break = lookup(
            &[
                ("wordWrap", 0),
                ("characterWrap", 1),
                ("clip", 2),
                ("headTruncation", 3),
                ("tailTruncation", 4),
                ("middleTruncation", 5),
            ],
            "line break mode",
            n.attribute("lineBreakMode").unwrap_or("middleTruncation"),
        )?;
        if line_break != 5 {
            self.a.set(id, "UILineBreakMode", Value::Int(line_break));
        }
        if yes(n, "pointerInteraction") == Some(true) {
            self.a
                .set(id, "UIPointerInteractionEnabled", Value::Bool(true));
        }
        if yes(n, "showsTouchWhenHighlighted") == Some(true) {
            self.a
                .set(id, "UIShowsTouchWhenHighlighted", Value::Bool(true));
        }
        self.a
            .set(id, "UIAdjustsImageWhenHighlighted", Value::Bool(true));
        self.a
            .set(id, "UIAdjustsImageWhenDisabled", Value::Bool(true));
        match n.attribute("buttonType") {
            None | Some("custom") => {}
            Some("system") | Some("roundedRect") => self.a.set(id, "UIButtonType", Value::Int(1)),
            Some(_) if system_type.is_some() => {
                self.a
                    .set(id, "UIButtonType", Value::Int(system_type.unwrap_or(0)))
            }
            Some(other) => {
                return Err(unsupported(
                    format!("button type {other}"),
                    format!("button type {other}"),
                ))
            }
        }
        if config.is_none() && system_type.is_none() {
            // Without a font description IB stores the system font: 15
            // points for system buttons, 18 for custom ones.
            let default_size = match n.attribute("buttonType") {
                Some("system") | Some("roundedRect") => 15.0,
                _ => 18.0,
            };
            let f = match keyed(n, "fontDescription", "fontDescription") {
                Some(f) => self.font(f)?,
                None => self.system_font(default_size, false),
            };
            self.a.set(id, "UIFont", Value::Object(f));
        }
        for (key, nib_key) in [
            ("contentEdgeInsets", "UIContentEdgeInsets"),
            ("titleEdgeInsets", "UITitleEdgeInsets"),
            ("imageEdgeInsets", "UIImageEdgeInsets"),
        ] {
            if let Some(i) = keyed(n, "inset", key) {
                let v = [
                    num(i, "minY").unwrap_or(0.0),
                    num(i, "minX").unwrap_or(0.0),
                    num(i, "maxY").unwrap_or(0.0),
                    num(i, "maxX").unwrap_or(0.0),
                ];
                self.a.set(id, nib_key, geometry(&v));
            }
        }
        match config {
            None => self.a.set(id, "UIButtonConfiguration", Value::Nil),
            Some(c) => {
                let c = self.button_configuration(c, keyed(n, "color", "tintColor"))?;
                self.a.set(id, "UIButtonConfiguration", Value::Object(c));
            }
        }
        Ok(())
    }

    /// An image by name: a symbol when `catalog` is `system`, otherwise
    /// one from the app's asset catalogs.
    fn image(&mut self, name: &str, catalog: Option<&str>) -> ObjId {
        let p = self.a.add("UIImageNibPlaceholder");
        let s = self.a.string(name);
        if catalog == Some("system") {
            self.a.set(p, "UIImageWidth", Value::Float(0.0));
            self.a.set(p, "UIImageHeight", Value::Float(0.0));
            self.a.set(p, "UIResourceName", Value::Object(s));
            self.a
                .set(p, "UISystemSymbolResourceName", Value::Object(s));
        } else {
            self.a.set(p, "UIImageWidth", Value::Float(1.0));
            self.a.set(p, "UIImageHeight", Value::Float(1.0));
            self.a.set(p, "UIResourceName", Value::Object(s));
            self.a.set(p, "UISystemSymbolResourceName", Value::Nil);
        }
        self.a.set(p, "UISymbolImageConfiguration", Value::Nil);
        self.a.set(p, "UIResourceCatalogName", Value::Nil);
        p
    }

    /// A UIButton.Configuration (iOS 15) from `<buttonConfiguration>`.
    fn button_configuration(&mut self, c: Node, tint: Option<Node>) -> Result<ObjId> {
        let style = match c.attribute("style").unwrap_or("plain") {
            "plain" => 0,
            "filled" => 3,
            other => {
                return Err(unsupported(
                    format!("button configuration style {other}"),
                    format!("button configuration style {other}"),
                ))
            }
        };
        let title_font = keyed(c, "fontDescription", "titleFontDescription");
        if c.children()
            .any(|e| e.is_element() && Some(e) != title_font)
        {
            return Err(unsupported(
                "button configuration detail",
                "button configurations with fonts, colours or insets are not supported by banane yet",
            ));
        }
        let clear = self.a.add("UIColor");
        let s = self.a.string("clearColor");
        self.a.set(clear, "UISystemColorName", Value::Object(s));
        self.a.set(clear, "UIColorComponentCount", Value::Int(2));
        self.a.set(clear, "UIWhite", Value::Float(0.0));
        self.a.set(clear, "UIAlpha", Value::Float(0.0));
        self.a.set(clear, "NSWhite", Value::Data(b"0 0".to_vec()));
        self.a.set(clear, "NSColorSpace", Value::Int(4));
        let fill = if style == 3 {
            // The default tint colour.
            let f = self.a.add("UIColor");
            self.a.set(f, "UIColorComponentCount", Value::Int(4));
            component(&mut self.a, f, "UIRed", 0.0, false);
            self.a.set(f, "UIGreen", Value::Float(0.53333336));
            self.a
                .set(f, "UIGreen-Double", Value::Double(0.5333333333333333));
            component(&mut self.a, f, "UIBlue", 1.0, false);
            component(&mut self.a, f, "UIAlpha", 1.0, true);
            self.a.set(f, "NSRGB", Value::Data(b"0 0.533 1".to_vec()));
            self.a.set(f, "NSColorSpace", Value::Int(2));
            f
        } else if let Some(t) = tint {
            // A plain configuration's background is the button's tint at
            // 18% opacity.
            if t.attribute("systemColor").is_some() || t.attribute("name").is_some() {
                return Err(unsupported(
                    "button configuration tint",
                    "button configurations with named tint colours are not supported by banane yet",
                ));
            }
            let mut xml = String::from("<color");
            for a in t
                .attributes()
                .filter(|a| a.name() != "alpha" && a.name() != "key")
            {
                xml += &format!(" {}=\"{}\"", a.name(), a.value());
            }
            xml += " alpha=\"0.18\"/>";
            let doc = Document::parse(&xml)?;
            self.color(doc.root_element())?
        } else {
            clear
        };
        if style == 3 && tint.is_some() {
            return Err(unsupported(
                "filled button configuration tint",
                "filled button configurations with a tint colour are not supported by banane yet",
            ));
        }
        let insets = self.a.string("{0, 0, 0, 0}");
        let bg = self.a.add("UIBackgroundConfiguration");
        let flag = |a: &mut Archive, key: &str, v: Value, customized: Option<bool>| {
            a.set(bg, key, v);
            if let Some(c) = customized {
                a.set(bg, &format!("hasCustomized-{key}"), Value::Bool(c));
            }
        };
        flag(&mut self.a, "customView", Value::Nil, Some(false));
        flag(
            &mut self.a,
            "cornerRadius",
            Value::Double(17.0),
            Some(false),
        );
        flag(&mut self.a, "maskedCorners", Value::Int(15), Some(false));
        flag(
            &mut self.a,
            "backgroundColor",
            Value::Object(fill),
            Some(false),
        );
        flag(
            &mut self.a,
            "backgroundColorTransformerIdentifier",
            Value::Int(0),
            Some(false),
        );
        flag(&mut self.a, "visualEffect", Value::Nil, Some(false));
        flag(
            &mut self.a,
            "visualEffectGroupName",
            Value::Nil,
            Some(false),
        );
        flag(
            &mut self.a,
            "visualEffectblurClippingMode",
            Value::Int(0),
            None,
        );
        flag(&mut self.a, "image", Value::Nil, Some(false));
        flag(&mut self.a, "imageContentMode", Value::Int(0), Some(false));
        flag(
            &mut self.a,
            "backgroundInsets",
            Value::Object(insets),
            Some(false),
        );
        flag(
            &mut self.a,
            "edgesAddingLayoutMarginsToBackgroundInsets",
            Value::Int(0),
            Some(false),
        );
        flag(&mut self.a, "strokeColor", Value::Object(clear), Some(true));
        flag(
            &mut self.a,
            "strokeColorTransformerIdentifier",
            Value::Int(0),
            Some(false),
        );
        flag(&mut self.a, "strokeWidth", Value::Double(1.0), Some(true));
        flag(&mut self.a, "strokeOutset", Value::Double(0.0), Some(false));
        flag(&mut self.a, "strokeLocation", Value::Int(0), None);
        flag(&mut self.a, "defaultStyle", Value::Int(0), None);
        flag(&mut self.a, "defaultStyle_v2", Value::Int(0), None);

        let k = self.a.add("UIButtonConfiguration");
        let set = |a: &mut Archive, key: &str, v: Value| {
            a.set(k, &format!("UIButtonConfiguration{key}"), v)
        };
        set(&mut self.a, "ButtonStyle", Value::Int(style));
        set(&mut self.a, "Background", Value::Object(bg));
        set(&mut self.a, "CornerStyle", Value::Int(0));
        set(&mut self.a, "ButtonSize", Value::Int(0));
        set(&mut self.a, "MacIdiomStyle", Value::Int(0));
        set(&mut self.a, "BaseBackgroundColor", Value::Nil);
        set(&mut self.a, "BaseForegroundColor", Value::Nil);
        let image = match c.attribute("image") {
            Some(i) => Value::Object(self.image(i, c.attribute("catalog"))),
            None => Value::Nil,
        };
        set(&mut self.a, "Image", image);
        set(
            &mut self.a,
            "PreferredSymbolConfigurationForImage",
            Value::Nil,
        );
        set(&mut self.a, "SymbolContentTransition", Value::Nil);
        set(&mut self.a, "ShowsActivityIndicator", Value::Bool(false));
        let attrs = match title_font {
            Some(f) => {
                let k = self.a.string("NSFont");
                let f = self.font(f)?;
                self.a.array("NSDictionary", &[k, f])
            }
            None => self.a.array("NSDictionary", &[]),
        };
        let title = self.a.add("NSAttributedString");
        let ts = self.a.string(c.attribute("title").unwrap_or(""));
        self.a.set(title, "NSString", Value::Object(ts));
        self.a.set(title, "NSAttributes", Value::Object(attrs));
        set(&mut self.a, "Title", Value::Object(title));
        let subtitle = self.a.add("NSAttributedString");
        let ss = self.a.string(c.attribute("subtitle").unwrap_or(""));
        self.a.set(subtitle, "NSString", Value::Object(ss));
        set(&mut self.a, "Subtitle", Value::Object(subtitle));
        set(&mut self.a, "ImagePlacement", Value::Int(2));
        set(&mut self.a, "ImagePadding", Value::Float(0.0));
        set(&mut self.a, "TitlePadding", Value::Float(1.0));
        set(&mut self.a, "TitleAlignment", Value::Int(0));
        Ok(k)
    }
}

/// The screen size in points of the document's `<device>`, for the devices
/// IB offers, in its orientation.
fn device_size(root: Node) -> Option<(f64, f64)> {
    let d = child(root, "device")?;
    let (w, h) = match d.attribute("id")? {
        "retina3_5" => (320.0, 480.0),
        "retina4_0" => (320.0, 568.0),
        "retina4_7" => (375.0, 667.0),
        "retina5_5" => (414.0, 736.0),
        "retina5_9" => (375.0, 812.0),
        "retina6_1" | "retina6_5" => (414.0, 896.0),
        "retina6_0" => (390.0, 844.0),
        "retina6_7" => (428.0, 926.0),
        "retina6_12" => (393.0, 852.0),
        "retina6_72" => (430.0, 932.0),
        _ => return None,
    };
    Some(if d.attribute("orientation") == Some("landscape") {
        (h, w)
    } else {
        (w, h)
    })
}

/// `20.0` -> `20`, `20.5` -> `20.5`, as NSStringFromCGRect writes them.
fn point(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn lookup(table: &[(&str, i64)], what: &str, v: &str) -> Result<i64> {
    table
        .iter()
        .find(|(k, _)| *k == v)
        .map(|(_, n)| *n)
        .ok_or_else(|| {
            unsupported(
                format!("{what} {v}"),
                format!("{what} {v} is not supported by banane yet"),
            )
        })
}

fn text_alignment(n: Node) -> Result<i64> {
    lookup(
        &[
            ("left", 0),
            ("center", 1),
            ("right", 2),
            ("justified", 3),
            ("natural", 4),
        ],
        "text alignment",
        n.attribute("textAlignment").unwrap_or("left"),
    )
}

impl Builder<'_, '_, '_> {
    /// The text input traits of a text field, in IB's key order. Traits
    /// IB has not been observed writing are reported as unsupported.
    fn text_input_traits(&mut self, n: Node, id: ObjId) -> Result<()> {
        let Some(t) = keyed(n, "textInputTraits", "textInputTraits") else {
            return Ok(());
        };
        for a in t.attributes() {
            match a.name() {
                "key"
                | "autocapitalizationType"
                | "autocorrectionType"
                | "spellCheckingType"
                | "keyboardType"
                | "returnKeyType"
                | "secureTextEntry"
                | "textContentType"
                | "smartDashesType"
                | "smartInsertDeleteType"
                | "smartQuotesType" => {}
                other => {
                    return Err(unsupported(
                        format!("text input trait {other}"),
                        format!("text input trait {other} is not supported by banane yet"),
                    ))
                }
            }
        }
        let int = |b: &mut Self, attr: &str, key: &str, table: &[(&str, i64)]| -> Result<()> {
            if let Some(v) = t.attribute(attr) {
                let v = lookup(table, attr, v)?;
                if v != 0 {
                    b.a.set(id, key, Value::Int(v));
                }
            }
            Ok(())
        };
        int(
            self,
            "autocapitalizationType",
            "UIAutocapitalizationType",
            &[
                ("none", 0),
                ("words", 1),
                ("sentences", 2),
                ("allCharacters", 3),
            ],
        )?;
        let yes_no = [("default", 0), ("no", 1), ("yes", 2)];
        int(self, "autocorrectionType", "UIAutocorrectionType", &yes_no)?;
        // Secure entry turns autocorrection off unless the document says.
        if yes(t, "secureTextEntry") == Some(true) && t.attribute("autocorrectionType").is_none() {
            self.a.set(id, "UIAutocorrectionType", Value::Int(1));
        }
        int(self, "spellCheckingType", "UISpellCheckingType", &yes_no)?;
        int(
            self,
            "keyboardType",
            "UIKeyboardType",
            &[
                ("default", 0),
                ("alphabet", 1),
                ("numbersAndPunctuation", 2),
                ("URL", 3),
                ("numberPad", 4),
                ("phonePad", 5),
                ("namePhonePad", 6),
                ("emailAddress", 7),
                ("decimalPad", 8),
                ("twitter", 9),
                ("webSearch", 10),
                ("asciiCapableNumberPad", 11),
            ],
        )?;
        int(
            self,
            "returnKeyType",
            "UIReturnKeyType",
            &[
                ("default", 0),
                ("go", 1),
                ("google", 2),
                ("join", 3),
                ("next", 4),
                ("route", 5),
                ("search", 6),
                ("send", 7),
                ("yahoo", 8),
                ("done", 9),
                ("emergencyCall", 10),
                ("continue", 11),
            ],
        )?;
        for (attr, key) in [
            ("smartInsertDeleteType", "UITextSmartInsertDeleteType"),
            ("smartQuotesType", "UITextSmartQuotesType"),
            ("smartDashesType", "UITextSmartDashesType"),
        ] {
            int(self, attr, key, &yes_no)?;
        }
        let secure = yes(t, "secureTextEntry") == Some(true);
        if secure {
            self.a.set(id, "UISecureTextEntry", Value::Bool(true));
        }
        if let Some(c) = t.attribute("textContentType") {
            let s = self.a.string(c);
            self.a.set(id, "UITextContentType", Value::Object(s));
        }
        if secure {
            self.a.set(id, "UITextInlinePredictionType", Value::Int(1));
        }
        Ok(())
    }

    fn text_field(&mut self, n: Node, id: ObjId) -> Result<()> {
        for a in n.attributes() {
            if let ("background" | "disabledBackground" | "adjustsFontForContentSizeCategory", _) =
                (a.name(), ())
            {
                return Err(unsupported(
                    format!("text field {}", a.name()),
                    format!(
                        "text field attribute {} is not supported by banane yet",
                        a.name()
                    ),
                ));
            }
        }
        let h = lookup(
            &[
                ("center", 0),
                ("left", 1),
                ("right", 2),
                ("fill", 3),
                ("leading", 4),
                ("trailing", 5),
            ],
            "content horizontal alignment",
            n.attribute("contentHorizontalAlignment")
                .unwrap_or("center"),
        )?;
        if h != 0 {
            self.a
                .set(id, "UIContentHorizontalAlignment", Value::Int(h));
        }
        if n.attribute("contentVerticalAlignment").unwrap_or("center") != "center" {
            return Err(unsupported(
                "text field vertical alignment",
                "text field vertical alignment",
            ));
        }
        let f = match keyed(n, "fontDescription", "fontDescription") {
            Some(f) => self.font(f)?,
            None => self.system_font(14.0, false),
        };
        self.a.set(id, "UIFont", Value::Object(f));
        if let Some(p) = n.attribute("placeholder") {
            let s = self.a.string(p);
            self.a.set(id, "UIPlaceholder", Value::Object(s));
        }
        let align = text_alignment(n)?;
        if align != 0 {
            self.a.set(id, "UITextAlignment", Value::Int(align));
        }
        if let Some(text) = n.attribute("text") {
            let s = self.a.string(text);
            self.a.set(id, "UIText", Value::Object(s));
        }
        let c = match keyed(n, "color", "textColor") {
            Some(c) => self.color(c)?,
            None => self.label_color(),
        };
        self.a.set(id, "UITextColor", Value::Object(c));
        let border = lookup(
            &[("none", 0), ("line", 1), ("bezel", 2), ("roundedRect", 3)],
            "border style",
            n.attribute("borderStyle").unwrap_or("none"),
        )?;
        if border != 0 {
            self.a.set(id, "UIBorderStyle", Value::Int(border));
        }
        if yes(n, "clearsOnBeginEditing") == Some(true) {
            self.a.set(id, "UIClearsOnBeginEditing", Value::Bool(true));
        }
        if yes(n, "adjustsFontSizeToFit") != Some(false) {
            self.a.set(id, "UIAdjustsFontSizeToFit", Value::Bool(true));
        }
        self.a.set(
            id,
            "UIMinimumFontSize",
            Value::Float(num(n, "minimumFontSize").unwrap_or(17.0) as f32),
        );
        let clear = lookup(
            &[
                ("never", 0),
                ("whileEditing", 1),
                ("unlessEditing", 2),
                ("always", 3),
            ],
            "clear button mode",
            n.attribute("clearButtonMode").unwrap_or("never"),
        )?;
        if clear != 0 {
            self.a.set(id, "UIClearButtonMode", Value::Int(clear));
        }
        self.a.set(id, "UIClearButtonOffset", geometry(&[3.0, 1.0]));
        self.text_input_traits(n, id)?;
        self.a.set(
            id,
            "UIDisableTextColorUpdateOnTraitCollectionChange",
            Value::Bool(true),
        );
        if border == 3 {
            self.a.set(
                id,
                "UIRoundedRectBackgroundCornerRadius",
                Value::Double(0.0),
            );
        }
        Ok(())
    }

    fn segmented_control(&mut self, n: Node, id: ObjId) -> Result<()> {
        if n.attribute("segmentControlStyle").unwrap_or("plain") != "plain" {
            return Err(unsupported(
                "segmented control style",
                "segmented control styles other than plain",
            ));
        }
        let titles: Vec<&str> = child(n, "segments")
            .map(|s| {
                s.children()
                    .filter(|c| c.has_tag_name("segment"))
                    .map(|c| c.attribute("title").unwrap_or(""))
                    .collect()
            })
            .unwrap_or_default();
        if child(n, "segments").is_some_and(|s| {
            s.children().any(|c| {
                c.has_tag_name("segment")
                    && (c.attribute("image").is_some() || c.attribute("enabled").is_some())
            })
        }) {
            return Err(unsupported(
                "segment image",
                "segments with images or disabled segments are not supported by banane yet",
            ));
        }
        let count = titles.len();
        let mut segs = Vec::new();
        for (i, title) in titles.iter().enumerate() {
            let s = self.a.add("UISegment");
            self.a.set(s, "UIBounds", geometry(&[0.0, 0.0, 0.0, 32.0]));
            self.a.set(s, "UICenter", geometry(&[0.0, 16.0]));
            self.a.set(s, "UIDeepDrawRect", Value::Bool(true));
            self.a.set(s, "UIAutoresizeSubviews", Value::Bool(true));
            self.a
                .set(s, "UIViewSemanticContentAttribute", Value::Int(0));
            self.a
                .set(s, "UIViewLargeContentStoredProperties", Value::Nil);
            let t = self.a.string(title);
            self.a.set(s, "UISegmentInfo", Value::Object(t));
            self.a.set(s, "UISegmentStyle", Value::Int(5));
            // Position: first (0, not written), last 1, alone 2, middle 3.
            let pos = match (i, count) {
                (_, 1) => 2,
                (0, _) => 0,
                (i, c) if i == c - 1 => 1,
                _ => 3,
            };
            if pos != 0 {
                self.a.set(s, "UISegmentPosition", Value::Int(pos));
            }
            segs.push(s);
        }
        // Subviews: the first segment, the last, then the ones between.
        let mut sub = Vec::new();
        if let Some(f) = segs.first() {
            sub.push(*f);
        }
        if segs.len() > 1 {
            sub.push(*segs.last().unwrap());
            sub.extend(&segs[1..segs.len() - 1]);
        }
        let arr = self.a.array("NSMutableArray", &sub);
        // UISubviews comes first among the view's keys.
        let obj = &mut self.a.objects[id.0 as usize];
        let at = obj
            .values
            .iter()
            .position(|(k, _)| k == "UICenter")
            .map_or(0, |p| p + 1);
        obj.values
            .insert(at, ("UISubviews".into(), Value::Object(arr)));
        let v = lookup(
            &[("center", 0), ("top", 1), ("bottom", 2), ("fill", 3)],
            "content vertical alignment",
            n.attribute("contentVerticalAlignment").unwrap_or("center"),
        )?;
        if v != 0 {
            self.a.set(id, "UIContentVerticalAlignment", Value::Int(v));
            self.a.set(id, "UIContentVerticalAlignment2", Value::Int(v));
        }
        let h = lookup(
            &[
                ("center", 0),
                ("left", 1),
                ("right", 2),
                ("fill", 3),
                ("leading", 4),
                ("trailing", 5),
            ],
            "content horizontal alignment",
            n.attribute("contentHorizontalAlignment")
                .unwrap_or("center"),
        )?;
        if h != 0 {
            self.a
                .set(id, "UIContentHorizontalAlignment", Value::Int(h));
        }
        self.a
            .set(id, "UIPointerInteractionEnabled", Value::Bool(true));
        let all = self.a.array("NSMutableArray", &segs);
        self.a.set(id, "UISegments", Value::Object(all));
        if let Some(i) = n
            .attribute("selectedSegmentIndex")
            .and_then(|v| v.parse::<i64>().ok())
        {
            if i >= 0 {
                self.a.set(id, "UISelectedSegmentIndex", Value::Int(i));
            }
        }
        if keyed(n, "color", "selectedSegmentTintColor").is_some() {
            return Err(unsupported(
                "segment tint",
                "segmented control tint colours are not supported by banane yet",
            ));
        }
        Ok(())
    }

    fn progress_view(&mut self, n: Node, id: ObjId) -> Result<()> {
        if n.attribute("progressViewStyle")
            .is_some_and(|s| s != "default")
        {
            return Err(unsupported(
                "progress view style",
                "progress view styles other than default",
            ));
        }
        self.a.set(
            id,
            "UIProgress",
            Value::Float(num(n, "progress").unwrap_or(0.0) as f32),
        );
        if let Some(c) = keyed(n, "color", "progressTintColor") {
            let c = self.color(c)?;
            self.a
                .set(id, "UIProgressProgressTintColor", Value::Object(c));
        }
        if let Some(c) = keyed(n, "color", "trackTintColor") {
            let c = self.color(c)?;
            self.a.set(id, "UIProgressTrackTintColor", Value::Object(c));
        }
        Ok(())
    }

    fn activity_indicator(&mut self, n: Node, id: ObjId) -> Result<()> {
        let (modern, legacy) = match n.attribute("style").unwrap_or("medium") {
            "medium" => (100, 1),
            "large" => (101, 0),
            // The pre-iOS 13 styles keep their own values.
            "whiteLarge" => (0, 0),
            "white" => (1, 1),
            "gray" => (2, 2),
            other => {
                return Err(unsupported(
                    format!("activity indicator style {other}"),
                    format!("activity indicator style {other} is not supported by banane yet"),
                ))
            }
        };
        self.a.set(
            id,
            "UIActivityIndicatorViewStyle-Modern",
            Value::Int(modern),
        );
        self.a
            .set(id, "UIActivityIndicatorViewStyle", Value::Int(legacy));
        if yes(n, "animating") == Some(true) {
            self.a.set(id, "UIAnimating", Value::Bool(true));
        }
        if yes(n, "hidesWhenStopped") == Some(false) {
            return Err(unsupported(
                "activity indicator hidesWhenStopped",
                "activity indicators that stay visible when stopped",
            ));
        }
        match keyed(n, "color", "color") {
            Some(c) => {
                let c = self.color(c)?;
                self.a.set(id, "UIColor", Value::Object(c));
                self.a.set(id, "UITintColor", Value::Object(c));
                self.a.set(
                    id,
                    "UIDisableUpdateColorOnTraitCollectionChange",
                    Value::Bool(true),
                );
            }
            None if modern < 100 => self.a.set(id, "UIColor", Value::Nil),
            None => {
                self.a.set(id, "UIColor", Value::Nil);
                let c = self.a.add("UIColor");
                let s = self.a.string("secondaryLabelColor");
                self.a.set(c, "UISystemColorName", Value::Object(s));
                self.a.set(c, "UIColorComponentCount", Value::Int(4));
                for k in ["UIRed", "UIGreen"] {
                    self.a.set(c, k, Value::Float(0.23529412));
                    self.a
                        .set(c, &format!("{k}-Double"), Value::Double(0.2352941176));
                }
                self.a.set(c, "UIBlue", Value::Float(0.2627451));
                self.a.set(c, "UIBlue-Double", Value::Double(0.262745098));
                self.a.set(c, "UIAlpha", Value::Float(0.6));
                self.a.set(c, "UIAlpha-Double", Value::Double(0.6));
                self.a
                    .set(c, "NSRGB", Value::Data(b"0.235 0.235 0.263 0.6".to_vec()));
                self.a.set(c, "NSColorSpace", Value::Int(2));
                self.a.set(id, "UITintColor", Value::Object(c));
            }
        }
        Ok(())
    }

    /// UISlider (Bars.xib): the range and value, written when not 0 to 1
    /// and 0, then the track and thumb colours.
    fn slider(&mut self, n: Node, id: ObjId) -> Result<()> {
        for (attr, default) in [
            ("contentHorizontalAlignment", "center"),
            ("contentVerticalAlignment", "center"),
        ] {
            if n.attribute(attr).is_some_and(|v| v != default) {
                return Err(unsupported(
                    format!("slider {attr}"),
                    format!(
                        "sliders with a {attr} other than center are not supported by banane yet"
                    ),
                ));
            }
        }
        for c in n.children().filter(Node::is_element) {
            let ok = match c.tag_name().name() {
                "rect" | "autoresizingMask" | "connections" | "constraints" => true,
                "color" => matches!(
                    c.attribute("key"),
                    Some(
                        "backgroundColor"
                            | "tintColor"
                            | "minimumTrackTintColor"
                            | "maximumTrackTintColor"
                            | "thumbTintColor"
                    )
                ),
                _ => false,
            };
            if !ok {
                return Err(unsupported(
                    format!("slider {}", c.tag_name().name()),
                    format!(
                        "slider <{} key=\"{}\"> is not supported by banane yet",
                        c.tag_name().name(),
                        c.attribute("key").unwrap_or("")
                    ),
                ));
            }
        }
        for attr in ["minimumValueImage", "maximumValueImage"] {
            if n.attribute(attr).is_some() {
                return Err(unsupported(
                    format!("slider {attr}"),
                    format!("sliders with a {attr} are not supported by banane yet"),
                ));
            }
        }
        if yes(n, "enabled") == Some(false) {
            self.a.set(id, "UIDisabled", Value::Bool(true));
        }
        let value = num(n, "value").unwrap_or(0.0);
        if value != 0.0 {
            self.a.set(id, "UIValue", Value::Float(value as f32));
        }
        let min = num(n, "minValue").unwrap_or(0.0);
        if min != 0.0 {
            self.a.set(id, "UIMinValue", Value::Float(min as f32));
        }
        let max = num(n, "maxValue").unwrap_or(1.0);
        if max != 1.0 {
            self.a.set(id, "UIMaxValue", Value::Float(max as f32));
        }
        if yes(n, "continuous") == Some(false) {
            self.a.set(id, "UIContinuous", Value::Bool(false));
        }
        for (key, out) in [
            ("minimumTrackTintColor", "UIMinimumTintColor"),
            ("maximumTrackTintColor", "UIMaximumTintColor"),
            ("thumbTintColor", "UIThumbTintColor"),
        ] {
            if let Some(c) = keyed(n, "color", key) {
                let c = self.color(c)?;
                self.a.set(id, out, Value::Object(c));
            }
        }
        self.a.set(id, "UIBehavioralStyle", Value::Int(0));
        Ok(())
    }

    /// UIToolbar (Bars.xib): the bar style and the items, which follow the
    /// toolbar's subviews in the objects list.
    fn toolbar(&mut self, n: Node, id: ObjId) -> Result<Vec<ObjId>> {
        for attr in ["translucent", "barTintColor"] {
            if n.attribute(attr).is_some() {
                return Err(unsupported(
                    format!("toolbar {attr}"),
                    format!("toolbars with {attr} are not supported by banane yet"),
                ));
            }
        }
        for c in n.children().filter(Node::is_element) {
            let ok = match c.tag_name().name() {
                "rect" | "autoresizingMask" | "items" | "constraints" | "connections" => true,
                "color" => matches!(c.attribute("key"), Some("backgroundColor" | "tintColor")),
                _ => false,
            };
            if !ok {
                return Err(unsupported(
                    format!("toolbar {}", c.tag_name().name()),
                    format!(
                        "toolbar <{} key=\"{}\"> is not supported by banane yet",
                        c.tag_name().name(),
                        c.attribute("key").unwrap_or("")
                    ),
                ));
            }
        }
        let style = lookup(
            &[("default", 0), ("black", 1), ("blackTranslucent", 2)],
            "bar style",
            n.attribute("barStyle").unwrap_or("default"),
        )?;
        if style != 0 {
            self.a.set(id, "UIBarStyle", Value::Int(style));
        }
        let mut items = Vec::new();
        if let Some(list) = child(n, "items") {
            for c in list.children().filter(Node::is_element) {
                if !c.has_tag_name("barButtonItem") {
                    return Err(unsupported(
                        format!("toolbar item {}", c.tag_name().name()),
                        format!(
                            "toolbar items <{}> are not supported by banane yet",
                            c.tag_name().name()
                        ),
                    ));
                }
                items.push(self.bar_button_item(c)?);
            }
        }
        let arr = self.a.array("NSArray", &items);
        self.a.set(id, "UIItems", Value::Object(arr));
        self.a.set(id, "UIBarPosition", Value::Int(1));
        self.a.set(id, "UIBarTranslucence", Value::Int(1));
        Ok(items)
    }

    /// A standalone navigation bar, as iPhone OS 3 views have, with its
    /// stack of navigation items (conformance's Pages.xib). IB lists the
    /// items after the bar's subviews, each followed by its bar button items.
    fn navigation_bar(&mut self, n: Node, id: ObjId) -> Result<Vec<Item>> {
        for c in n.children().filter(Node::is_element) {
            let ok = match c.tag_name().name() {
                "rect" | "autoresizingMask" | "items" | "constraints" | "connections" => true,
                "color" => matches!(c.attribute("key"), Some("backgroundColor" | "tintColor")),
                _ => false,
            };
            if !ok {
                return Err(unsupported(
                    format!("navigation bar {}", c.tag_name().name()),
                    format!(
                        "navigation bar <{} key=\"{}\"> is not supported by banane yet",
                        c.tag_name().name(),
                        c.attribute("key").unwrap_or("")
                    ),
                ));
            }
        }
        for attr in ["barTintColor", "prefersLargeTitles"] {
            if n.attribute(attr).is_some() {
                return Err(unsupported(
                    format!("navigation bar {attr}"),
                    format!("navigation bars with {attr} are not supported by banane yet"),
                ));
            }
        }
        self.a
            .set(id, "UIViewLayoutMargins", geometry(&[0.0, 0.0, 0.0, 0.0]));
        self.a
            .set(id, "UIViewLayoutMarginsAreDirectional", Value::Bool(true));
        let style = lookup(
            &[("default", 0), ("black", 1), ("blackTranslucent", 2)],
            "bar style",
            n.attribute("barStyle").unwrap_or("default"),
        )?;
        if style != 0 {
            self.a.set(id, "UIBarStyle", Value::Int(style));
        }
        let mut out = Vec::new();
        let mut items = Vec::new();
        if let Some(list) = child(n, "items") {
            for c in list.children().filter(Node::is_element) {
                if !c.has_tag_name("navigationItem") {
                    return Err(unsupported(
                        format!("navigation bar item {}", c.tag_name().name()),
                        format!(
                            "navigation bar items <{}> are not supported by banane yet",
                            c.tag_name().name()
                        ),
                    ));
                }
                let mut objs = Vec::new();
                let ni = self.navigation_item(c, &mut objs)?;
                self.a.set(ni, "UINavigationBar", Value::Object(id));
                items.push(ni);
                out.push(Item::View(ViewOut {
                    id: ni,
                    items: objs[1..].iter().map(|&o| Item::Leaf(o)).collect(),
                }));
            }
        }
        let arr = self.a.array("NSMutableArray", &items);
        self.a.set(id, "UIItems", Value::Object(arr));
        self.a.set(id, "UIBarPosition", Value::Int(2));
        let translucence = if yes(n, "translucent") == Some(false) {
            2
        } else {
            1
        };
        self.a
            .set(id, "UIBarTranslucence", Value::Int(translucence));
        Ok(out)
    }

    /// A page control (conformance's Pages.xib).
    /// An MKMapView. IB stores the map type twice: as MKMapType and as the
    /// matching preferred configuration (iOS 16). A delegate outlet is a
    /// connection, so MKDelegate stays nil.
    fn map_view(&mut self, n: Node, id: ObjId) -> Result<()> {
        for c in n.children().filter(Node::is_element) {
            let ok = match c.tag_name().name() {
                "rect" | "autoresizingMask" | "constraints" | "connections" => true,
                "color" => matches!(c.attribute("key"), Some("backgroundColor" | "tintColor")),
                _ => false,
            };
            if !ok {
                return Err(unsupported(
                    format!("map view {}", c.tag_name().name()),
                    format!(
                        "map view <{} key=\"{}\"> is not supported by banane yet",
                        c.tag_name().name(),
                        c.attribute("key").unwrap_or("")
                    ),
                ));
            }
        }
        for attr in [
            "pitchEnabled",
            "rotateEnabled",
            "showsBuildings",
            "showsTraffic",
            "showsCompass",
            "showsScale",
            "showsPointsOfInterest",
            "showsUserTrackingButton",
            "pointOfInterestFilter",
        ] {
            if n.attribute(attr).is_some() {
                return Err(unsupported(
                    format!("map view {attr}"),
                    format!("map views with {attr} are not supported by banane yet"),
                ));
            }
        }
        let (map_type, configuration) = match n.attribute("mapType").unwrap_or("standard") {
            "standard" => (0, "MKStandardMapConfiguration"),
            "satellite" => (1, "MKImageryMapConfiguration"),
            "hybrid" => (2, "MKHybridMapConfiguration"),
            other => {
                return Err(unsupported(
                    format!("map type {other}"),
                    format!("map type {other} is not supported by banane yet"),
                ))
            }
        };
        self.a.set(id, "MKDelegate", Value::Nil);
        self.a.set(id, "MKMapType", Value::Int(map_type));
        self.a.set(
            id,
            "MKZoomEnabled",
            Value::Bool(yes(n, "zoomEnabled") != Some(false)),
        );
        self.a.set(
            id,
            "MKScrollEnabled",
            Value::Bool(yes(n, "scrollEnabled") != Some(false)),
        );
        self.a.set(
            id,
            "MKShowsUserLocation",
            Value::Bool(yes(n, "showsUserLocation") == Some(true)),
        );
        for (key, v) in [
            ("MKPitchEnabled", true),
            ("MKRotateEnabled", true),
            ("MKShowsBuildings", true),
            ("MKShowsTraffic", false),
            ("MKShowsCompass", true),
            ("MKShowsScaleKey", false),
            ("MKShowsPointsOfInterest", true),
        ] {
            self.a.set(id, key, Value::Bool(v));
        }
        self.a.set(id, "MKPointOfInterestFilter", Value::Nil);
        let c = self.a.add(configuration);
        self.a
            .set(c, "MKMapConfigurationElevationStyle", Value::Int(0));
        self.a
            .set(c, "MKMapConfigurationShowsTraffic", Value::Bool(false));
        self.a
            .set(c, "MKMapConfigurationShowsHiking", Value::Bool(false));
        self.a.set(
            c,
            "MKMapConfigurationShowsTopographicFeatures",
            Value::Bool(false),
        );
        self.a
            .set(c, "MKMapConfigurationPointOfInterestFilter", Value::Nil);
        if map_type == 0 {
            self.a
                .set(c, "MKStandardMapConfigurationEmphasisStyle", Value::Int(0));
        }
        self.a.set(id, "MKPreferredConfiguration", Value::Object(c));
        self.a.set(id, "MKPitchButtonVisibility", Value::Int(1));
        self.a
            .set(id, "MKShowsUserTrackingButton", Value::Bool(false));
        Ok(())
    }

    fn page_control(&mut self, n: Node, id: ObjId) -> Result<()> {
        for c in n.children().filter(Node::is_element) {
            let ok = match c.tag_name().name() {
                "rect" | "autoresizingMask" | "constraints" | "connections" => true,
                "color" => matches!(
                    c.attribute("key"),
                    Some(
                        "backgroundColor"
                            | "pageIndicatorTintColor"
                            | "currentPageIndicatorTintColor"
                    )
                ),
                _ => false,
            };
            if !ok {
                return Err(unsupported(
                    format!("page control {}", c.tag_name().name()),
                    format!(
                        "page control <{} key=\"{}\"> is not supported by banane yet",
                        c.tag_name().name(),
                        c.attribute("key").unwrap_or("")
                    ),
                ));
            }
        }
        for attr in [
            "backgroundStyle",
            "allowsContinuousInteraction",
            "preferredIndicatorImage",
        ] {
            if n.attribute(attr).is_some() {
                return Err(unsupported(
                    format!("page control {attr}"),
                    format!("page controls with {attr} are not supported by banane yet"),
                ));
            }
        }
        let pages = n
            .attribute("numberOfPages")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(3);
        let current = n
            .attribute("currentPage")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        self.a.set(id, "UINumberOfPages", Value::Int(pages));
        self.a.set(id, "UICurrentPage", Value::Int(current));
        if yes(n, "hidesForSinglePage") == Some(true) {
            self.a.set(id, "UIHideForSinglePage", Value::Bool(true));
        }
        if yes(n, "defersCurrentPageDisplay") == Some(true) {
            self.a
                .set(id, "UIDefersCurrentPageDisplay", Value::Bool(true));
        }
        for (key, k) in [
            (
                "currentPageIndicatorTintColor",
                "UICurrentPageIndicatorTintColor",
            ),
            ("pageIndicatorTintColor", "UIPageIndicatorTintColor"),
        ] {
            if let Some(c) = keyed(n, "color", key) {
                let c = self.color(c)?;
                self.a.set(id, k, Value::Object(c));
            }
        }
        Ok(())
    }

    fn switch(&mut self, n: Node, id: ObjId, frame: (f64, f64, f64, f64)) -> Result<()> {
        if n.children().any(|c| c.has_tag_name("color")) {
            return Err(unsupported(
                "switch colours",
                "switches with tint colours are not supported by banane yet",
            ));
        }
        self.a.set(id, "UISwitchEnabled", Value::Bool(true));
        if yes(n, "on") == Some(true) {
            self.a.set(id, "UISwitchOn", Value::Bool(true));
        }
        // A switch picks its own size when created, so IB restores the
        // frame from the document afterwards.
        let (x, y, w, h) = frame;
        let rect = format!(
            "{{{{{}, {}}}, {{{}, {}}}}}",
            point(x),
            point(y),
            point(w),
            point(h)
        );
        let v = self.a.add("NSValue");
        self.a.set(v, "NS.special", Value::Int(3));
        let r = self.a.string(&rect);
        self.a.set(v, "NS.rectval", Value::Object(r));
        let pair = self.a.add("UINibKeyValuePair");
        self.a.set(pair, "UIObject", Value::Object(id));
        self.a.set(pair, "UIValue", Value::Object(v));
        let k = self.a.string("frame");
        self.a.set(pair, "UIKeyPath", Value::Object(k));
        self.kv.push(pair);
        Ok(())
    }

    /// UITextView: the scroll view keys, then the text, its attributed
    /// form and the find-highlight attributes.
    fn text_view(&mut self, n: Node, id: ObjId) -> Result<()> {
        if child(n, "attributedString").is_some() || n.attribute("dataDetectorTypes").is_some() {
            return Err(unsupported(
                "text view attributed text",
                "text views with attributed text or data detectors are not supported by banane yet",
            ));
        }
        self.a.set(
            id,
            "UIScrollViewIndicatorInsetAdjustmentBehavior",
            Value::Int(1),
        );
        self.a.set(id, "UIBouncesZoom", Value::Bool(true));
        self.a.set(
            id,
            "UIScrollViewContentInsetAdjustmentBehavior",
            Value::Int(0),
        );
        let text = n.attribute("text").unwrap_or("");
        let font = match keyed(n, "fontDescription", "fontDescription") {
            Some(f) => self.font(f)?,
            None => {
                return Err(unsupported(
                    "text view without font",
                    "text views without a font are not supported by banane yet",
                ))
            }
        };
        let color = match keyed(n, "color", "textColor") {
            Some(c) => self.color(c)?,
            None => self.label_color(),
        };
        let align = text_alignment(n)?;
        let s = self.a.string(text);
        self.a.set(id, "UIText", Value::Object(s));
        let style = self.a.add("NSMutableParagraphStyle");
        self.a.set(style, "NSAlignment", Value::Int(align));
        self.a.set(style, "NSTabStops", Value::Nil);
        let kc = self.a.string("NSColor");
        let kf = self.a.string("NSFont");
        let kp = self.a.string("NSParagraphStyle");
        let attrs = self
            .a
            .array("NSDictionary", &[kc, color, kf, font, kp, style]);
        let at = self.a.add("NSAttributedString");
        self.a.set(at, "NSString", Value::Object(s));
        self.a.set(at, "NSAttributes", Value::Object(attrs));
        self.a.set(id, "UIAttributedText", Value::Object(at));
        self.a.set(id, "UIFont", Value::Object(font));
        self.a.set(id, "UITextColor", Value::Object(color));
        self.a.set(id, "UITextAlignment", Value::Int(align));
        if yes(n, "editable") == Some(false) {
            self.a.set(id, "UIEditable", Value::Bool(false));
        }
        // The find-highlight colours: systemBlue and secondarySystemFill.
        let blue = self.system_color("systemBlueColor")?;
        let fill = self.system_color("secondarySystemFillColor")?;
        let ko = self.a.string("NSTextHighlightOutlineColor");
        let hl = self.a.array("NSDictionary", &[kc, blue, ko, fill]);
        self.a
            .set(id, "UITextHighlightAttributes", Value::Object(hl));
        self.a
            .set(id, "UITextAllowsNumberPadPopover", Value::Bool(true));
        Ok(())
    }
}

/// A connection in a xib, before its ends are resolved.
struct Conn {
    kind: ConnKind,
    label: String,
    source: String,
    destination: String,
}

enum ConnKind {
    Outlet,
    /// The collection class (`NSArray` or `NSMutableArray`).
    Collection(String),
    /// The UIControlEvents mask.
    Event(Option<i64>),
}

fn event_mask(s: &str) -> Result<i64> {
    Ok(match s {
        "touchDown" => 1 << 0,
        "touchDownRepeat" => 1 << 1,
        "touchDragInside" => 1 << 2,
        "touchDragOutside" => 1 << 3,
        "touchDragEnter" => 1 << 4,
        "touchDragExit" => 1 << 5,
        "touchUpInside" => 1 << 6,
        "touchUpOutside" => 1 << 7,
        "touchCancel" => 1 << 8,
        "valueChanged" => 1 << 12,
        "primaryActionTriggered" => 1 << 13,
        "menuActionTriggered" => 1 << 14,
        "editingDidBegin" => 1 << 16,
        "editingChanged" => 1 << 17,
        "editingDidEnd" => 1 << 18,
        "editingDidEndOnExit" => 1 << 19,
        other => {
            return Err(unsupported(
                format!("control event {other}"),
                format!("control event {other}"),
            ))
        }
    })
}

/// Every connection in the document, with its source element's id.
fn connections(objects: Node) -> Result<Vec<Conn>> {
    let mut out = Vec::new();
    for list in objects
        .descendants()
        .filter(|n| n.has_tag_name("connections"))
    {
        let Some(source) = list.parent().and_then(|p| p.attribute("id")) else {
            continue;
        };
        for c in list.children().filter(Node::is_element) {
            let destination = c.attribute("destination").unwrap_or("").to_string();
            let (kind, label) = match c.tag_name().name() {
                "outlet" => (ConnKind::Outlet, c.attribute("property")),
                "outletCollection" => (
                    ConnKind::Collection(
                        c.attribute("collectionClass")
                            .unwrap_or("NSArray")
                            .to_string(),
                    ),
                    c.attribute("property"),
                ),
                "action" => (
                    // A bar button item's action has no event.
                    ConnKind::Event(match c.attribute("eventType") {
                        Some(e) => Some(event_mask(e)?),
                        None => None,
                    }),
                    c.attribute("selector"),
                ),
                other => {
                    return Err(unsupported(
                        format!("connection {other}"),
                        format!("<{other}> connections are not supported by banane yet"),
                    ))
                }
            };
            out.push(Conn {
                kind,
                label: label.unwrap_or("").to_string(),
                source: source.to_string(),
                destination,
            });
        }
    }
    Ok(out)
}

/// Writes `<output>`, the `.nib` file compiled from the `.xib` at `input`.
/// The tab bar system items, as `UITabBarSystemItem` numbers them.
const TAB_BAR_SYSTEM_ITEMS: &[(&str, i64)] = &[
    ("more", 0),
    ("favorites", 1),
    ("featured", 2),
    ("topRated", 3),
    ("recents", 4),
    ("contacts", 5),
    ("history", 6),
    ("bookmarks", 7),
    ("search", 8),
    ("downloads", 9),
    ("mostRecent", 10),
    ("mostViewed", 11),
];

/// The elements a controller in a xib may hold that don't change its nib:
/// IB's canvas position and its simulated metrics.
fn design_only(c: Node) -> bool {
    let name = c.tag_name().name();
    matches!(name, "point" | "extendedEdge" | "nil")
        || name.starts_with("simulated")
        || name.ends_with("SimulatedSizeMetrics")
}

impl Builder<'_, '_, '_> {
    /// IB sizes a top-level view, window or view controller's view to the
    /// document's device, unless it has a freeform size.
    fn size_to_device(&mut self, n: Node, id: ObjId, root: Node) {
        if child(n, "freeformSimulatedSizeMetrics").is_some() {
            return;
        }
        if let Some((w, h)) = device_size(root) {
            self.a.replace(id, "UIBounds", geometry(&[0.0, 0.0, w, h]));
            self.a
                .replace(id, "UICenter", geometry(&[w / 2.0, h / 2.0]));
        }
    }

    /// A top-level object of a custom class, such as an iPhone OS 3 app
    /// delegate in MainWindow.xib (conformance's Window.xib): a class
    /// swapper with no keys of its own, or a plain UICustomObject for
    /// NSObject.
    fn custom_object(&mut self, n: Node) -> Result<ViewOut> {
        if let Some(c) = n
            .children()
            .find(|c| c.is_element() && !c.has_tag_name("connections"))
        {
            return Err(unsupported(
                format!("custom object {}", c.tag_name().name()),
                format!(
                    "custom object <{}> is not supported by banane yet",
                    c.tag_name().name()
                ),
            ));
        }
        let id = match n.attribute("customClass").filter(|&c| c != "NSObject") {
            Some(c) => {
                let id = self.a.add("UIClassSwapper");
                let name = runtime_class_name(c, n, &self.module);
                let s = self.a.string(&name);
                self.a.set(id, "UIClassName", Value::Object(s));
                let o = self.a.string("UICustomObject");
                self.a.set(id, "UIOriginalClassName", Value::Object(o));
                id
            }
            None => self.a.add("UICustomObject"),
        };
        if let Some(i) = n.attribute("id") {
            self.ids.insert(i.to_string(), id);
        }
        Ok(ViewOut {
            id,
            items: Vec::new(),
        })
    }

    /// A tab bar item (Tabs.xib): a system item, or a title, tag and image.
    fn tab_bar_item(&mut self, n: Node) -> Result<ObjId> {
        if let Some(c) = n.children().find(Node::is_element) {
            return Err(unsupported(
                format!("tab bar item {}", c.tag_name().name()),
                format!(
                    "tab bar item <{}> is not supported by banane yet",
                    c.tag_name().name()
                ),
            ));
        }
        for attr in [
            "badgeValue",
            "selectedImage",
            "landscapeImage",
            "largeContentSizeImage",
        ] {
            if n.attribute(attr).is_some() {
                return Err(unsupported(
                    format!("tab bar item {attr}"),
                    format!("tab bar items with {attr} are not supported by banane yet"),
                ));
            }
        }
        let item = self.a.add("UITabBarItem");
        if let Some(i) = n.attribute("id") {
            self.ids.insert(i.to_string(), item);
        }
        if let Some(s) = n.attribute("systemItem") {
            let v = lookup(TAB_BAR_SYSTEM_ITEMS, "tab bar system item", s)?;
            self.a.set(item, "UISystemItem", Value::Int(v));
        }
        if yes(n, "enabled") != Some(false) {
            self.a.set(item, "UIEnabled", Value::Bool(true));
        }
        if let Some(t) = n
            .attribute("tag")
            .and_then(|t| t.parse::<i64>().ok())
            .filter(|&t| t != 0)
        {
            self.a.set(item, "UITag", Value::Int(t));
        }
        if n.attribute("systemItem").is_none() {
            if let Some(t) = n.attribute("title") {
                let t = self.a.string(t);
                self.a.set(item, "UITitle", Value::Object(t));
            }
            if let Some(name) = n.attribute("image") {
                let p = self.image(name, n.attribute("catalog"));
                self.a.set(item, "UIImage", Value::Object(p));
            }
        }
        Ok(item)
    }

    /// A view controller in a xib, top-level or inside a navigation or tab
    /// bar controller (`parent`): its view, if the xib holds it, or the nib
    /// it loads its view from (Window.xib, Tabs.xib).
    fn xib_view_controller(
        &mut self,
        n: Node,
        parent: Option<ObjId>,
        root: Node,
    ) -> Result<ViewOut> {
        for c in n.children().filter(Node::is_element) {
            let ok = match (c.tag_name().name(), c.attribute("key")) {
                ("view", Some("view"))
                | ("navigationItem", Some("navigationItem"))
                | ("tabBarItem", Some("tabBarItem"))
                | ("connections", _) => true,
                _ => design_only(c),
            };
            if !ok {
                return Err(unsupported(
                    format!("view controller {}", c.tag_name().name()),
                    format!(
                        "view controller <{} key=\"{}\"> in a xib is not supported by banane yet",
                        c.tag_name().name(),
                        c.attribute("key").unwrap_or("")
                    ),
                ));
            }
        }
        let custom = n
            .attribute("customClass")
            .map(|c| runtime_class_name(c, n, &self.module));
        let id = self.a.add(if custom.is_some() {
            "UIClassSwapper"
        } else {
            "UIViewController"
        });
        if let Some(i) = n.attribute("id") {
            self.ids.insert(i.to_string(), id);
        }
        let mut items = Vec::new();
        if let Some(v) = keyed(n, "view", "view") {
            let mut out = self.view(v, None)?;
            self.size_to_device(v, out.id, root);
            // IB adds a safe area placeholder for a view controller's view
            // that declares none (Tabs.xib).
            if !v.children().any(|c| c.has_tag_name("viewLayoutGuide")) {
                let g = self.a.add("UILayoutGuide");
                self.a.set(g, "UILayoutGuideOwningView", Value::Nil);
                let s = self.a.string("");
                self.a.set(g, "UILayoutGuideIdentifier", Value::Object(s));
                self.a
                    .set(g, "UILayoutGuideOwningViewIsLocked", Value::Bool(false));
                self.a
                    .set(g, "UILayoutGuideShouldBeArchived", Value::Bool(false));
                self.a.set(
                    g,
                    "UILayoutGuideAllowsNegativeDimensions",
                    Value::Bool(false),
                );
                out.items.insert(0, Item::Leaf(g));
            }
            self.a.set(id, "UIView", Value::Object(out.id));
            items.push(out);
        }
        let mut leading = Vec::new();
        if let Some(t) = keyed(n, "tabBarItem", "tabBarItem") {
            let t = self.tab_bar_item(t)?;
            self.a.set(id, "UITabBarItem", Value::Object(t));
            leading.push(Item::Leaf(t));
        }
        if let Some(ni) = keyed(n, "navigationItem", "navigationItem") {
            let mut objs = Vec::new();
            let item = self.navigation_item(ni, &mut objs)?;
            self.a.set(id, "UINavigationItem", Value::Object(item));
            leading.push(Item::View(ViewOut {
                id: item,
                items: objs[1..].iter().map(|&o| Item::Leaf(o)).collect(),
            }));
        }
        if let Some(name) = n.attribute("nibName") {
            let s = self.a.string(name);
            self.a.set(id, "UINibName", Value::Object(s));
        }
        if let Some(p) = parent {
            self.a.set(id, "UIParentViewController", Value::Object(p));
        }
        if let Some(name) = custom {
            let s = self.a.string(&name);
            self.a.set(id, "UIClassName", Value::Object(s));
            let o = self.a.string("UIViewController");
            self.a.set(id, "UIOriginalClassName", Value::Object(o));
        }
        // IB lists the bar items before the view.
        leading.extend(items.into_iter().map(Item::View));
        Ok(ViewOut { id, items: leading })
    }

    /// The child view controllers of a navigation or tab bar controller in
    /// a xib.
    fn xib_children(&mut self, n: Node, parent: ObjId, root: Node) -> Result<Vec<ViewOut>> {
        let mut out = Vec::new();
        if let Some(list) = child(n, "viewControllers") {
            for c in list.children().filter(Node::is_element) {
                if !c.has_tag_name("viewController") {
                    return Err(unsupported(
                        format!("child controller {}", c.tag_name().name()),
                        format!(
                            "<{}> inside a container controller in a xib is not supported by banane yet",
                            c.tag_name().name()
                        ),
                    ));
                }
                out.push(self.xib_view_controller(c, Some(parent), root)?);
            }
        }
        Ok(out)
    }

    /// A container controller's class: a swapper for a custom class.
    fn container(&mut self, n: Node, class: &str) -> (ObjId, Option<String>) {
        let custom = n
            .attribute("customClass")
            .map(|c| runtime_class_name(c, n, &self.module));
        let id = self.a.add(if custom.is_some() {
            "UIClassSwapper"
        } else {
            class
        });
        if let Some(i) = n.attribute("id") {
            self.ids.insert(i.to_string(), id);
        }
        (id, custom)
    }

    fn container_class(&mut self, id: ObjId, custom: Option<String>, class: &str) {
        if let Some(name) = custom {
            let s = self.a.string(&name);
            self.a.set(id, "UIClassName", Value::Object(s));
            let o = self.a.string(class);
            self.a.set(id, "UIOriginalClassName", Value::Object(o));
        }
    }

    /// A container's bar (a navigation or tab bar): Xcode writes it 0 wide
    /// and 54 high, centred 27 below the document's top edge (Window.xib,
    /// Tabs.xib).
    fn container_bar(&mut self, bar: Node, class: &str) -> ObjId {
        let y = keyed(bar, "rect", "frame")
            .and_then(|r| num(r, "y"))
            .unwrap_or(0.0);
        let nb = self.a.add(class);
        if let Some(i) = bar.attribute("id") {
            self.ids.insert(i.to_string(), nb);
        }
        self.a.set(nb, "UIBounds", geometry(&[0.0, 0.0, 0.0, 54.0]));
        self.a.set(nb, "UICenter", geometry(&[0.0, y + 27.0]));
        nb
    }

    fn container_children_check(n: Node, bar: &str) -> Result<()> {
        for c in n.children().filter(Node::is_element) {
            let ok = match c.tag_name().name() {
                t if t == bar => c.attribute("key") == Some(bar),
                "viewControllers" | "connections" => true,
                _ => design_only(c),
            };
            if !ok {
                return Err(unsupported(
                    format!("container controller {}", c.tag_name().name()),
                    format!(
                        "<{}> in a container controller in a xib is not supported by banane yet",
                        c.tag_name().name()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// A navigation controller in a xib, as iPhone OS 3 MainWindow.xibs
    /// have (Window.xib).
    fn xib_navigation_controller(&mut self, n: Node, root: Node) -> Result<ViewOut> {
        Self::container_children_check(n, "navigationBar")?;
        let bar = keyed(n, "navigationBar", "navigationBar").ok_or_else(|| {
            unsupported(
                "navigation controller without a bar",
                "a navigation controller without a navigation bar",
            )
        })?;
        let tint_only = |c: Node| match c.tag_name().name() {
            "rect" | "autoresizingMask" => true,
            "color" => c.attribute("key") == Some("tintColor"),
            _ => false,
        };
        if bar.children().any(|c| c.is_element() && !tint_only(c))
            || bar.attribute("translucent").is_some()
        {
            return Err(unsupported(
                "navigation bar detail",
                "navigation controller bars with background colours, subviews or translucency set are not supported by banane yet",
            ));
        }
        let (nc, custom) = self.container(n, "UINavigationController");
        let vcs = self.xib_children(n, nc, root)?;
        let nb = self.container_bar(bar, "UINavigationBar");
        self.a.set(nb, "UIDeepDrawRect", Value::Bool(true));
        self.a.set(nb, "UIAutoresizeSubviews", Value::Bool(true));
        self.a.set(nb, "UIAutoresizingMask", Value::Int(2));
        // Written where a standalone bar has it (Pages.xib).
        if let Some(c) = keyed(bar, "color", "tintColor") {
            let c = self.color(c)?;
            self.a.set(nb, "UITintColor", Value::Object(c));
        }
        let hug = self.a.string("{250, 250}");
        self.a
            .set(nb, "UIViewContentHuggingPriority", Value::Object(hug));
        self.a
            .set(nb, "UIViewLayoutMargins", geometry(&[0.0, 0.0, 0.0, 0.0]));
        self.a
            .set(nb, "UIViewLayoutMarginsAreDirectional", Value::Bool(true));
        self.a
            .set(nb, "UIViewSemanticContentAttribute", Value::Int(0));
        self.a
            .set(nb, "UIViewLargeContentStoredProperties", Value::Nil);
        let style = lookup(
            &[("default", 0), ("black", 1), ("blackTranslucent", 2)],
            "bar style",
            bar.attribute("barStyle").unwrap_or("default"),
        )?;
        if style != 0 {
            self.a.set(nb, "UIBarStyle", Value::Int(style));
        }
        self.a.set(nb, "UIIsLocked", Value::Bool(true));
        let mut nav_items = Vec::new();
        for v in &vcs {
            if let Some(Value::Object(ni)) = self.a.object(v.id).get("UINavigationItem").cloned() {
                self.a.set(ni, "UINavigationBar", Value::Object(nb));
                nav_items.push(ni);
            }
        }
        let arr = self.a.array("NSMutableArray", &nav_items);
        self.a.set(nb, "UIItems", Value::Object(arr));
        self.a.set(nb, "UIDelegate", Value::Object(nc));
        self.a.set(nb, "UIBarPosition", Value::Int(2));
        self.a.set(nb, "UIBarTranslucence", Value::Int(1));

        let ids: Vec<ObjId> = vcs.iter().map(|v| v.id).collect();
        let children = self.a.array("NSMutableArray", &ids);
        self.a
            .set(nc, "UIChildViewControllers", Value::Object(children));
        let all = self.a.array("NSMutableArray", &ids);
        self.a.set(nc, "UIViewControllers", Value::Object(all));
        self.a.set(nc, "UINavigationBar", Value::Object(nb));
        self.container_class(nc, custom, "UINavigationController");
        let mut items = vec![Item::Leaf(nb)];
        items.extend(vcs.into_iter().map(Item::View));
        Ok(ViewOut { id: nc, items })
    }

    /// A tab bar controller in a xib, as iPhone OS 3 MainWindow.xibs have
    /// (Tabs.xib).
    fn xib_tab_bar_controller(&mut self, n: Node, root: Node) -> Result<ViewOut> {
        Self::container_children_check(n, "tabBar")?;
        let bar = keyed(n, "tabBar", "tabBar").ok_or_else(|| {
            unsupported(
                "tab bar controller without a bar",
                "a tab bar controller without a tab bar",
            )
        })?;
        for c in bar.children().filter(Node::is_element) {
            let ok = match c.tag_name().name() {
                "rect" | "autoresizingMask" => true,
                "color" => c.attribute("key") == Some("backgroundColor"),
                _ => false,
            };
            if !ok {
                return Err(unsupported(
                    format!("tab bar {}", c.tag_name().name()),
                    format!(
                        "tab bar <{}> is not supported by banane yet",
                        c.tag_name().name()
                    ),
                ));
            }
        }
        let (tc, custom) = self.container(n, "UITabBarController");
        let vcs = self.xib_children(n, tc, root)?;
        let tb = self.container_bar(bar, "UITabBar");
        if let Some(c) = keyed(bar, "color", "backgroundColor") {
            let c = self.color(c)?;
            self.a.set(tb, "UIBackgroundColor", Value::Object(c));
        }
        self.a.set(tb, "UIDeepDrawRect", Value::Bool(true));
        if yes(bar, "opaque") != Some(false) {
            self.a.set(tb, "UIOpaque", Value::Bool(true));
        }
        self.a.set(tb, "UIAutoresizeSubviews", Value::Bool(true));
        let mask = autoresizing(bar);
        if mask != 0 {
            self.a.set(tb, "UIAutoresizingMask", Value::Int(mask));
        }
        let hug = self.a.string("{250, 250}");
        self.a
            .set(tb, "UIViewContentHuggingPriority", Value::Object(hug));
        self.a
            .set(tb, "UIViewSemanticContentAttribute", Value::Int(0));
        self.a
            .set(tb, "UIViewLargeContentStoredProperties", Value::Nil);
        self.a.set(tb, "UIDelegate", Value::Object(tc));
        let mut tab_items = Vec::new();
        for v in &vcs {
            if let Some(Value::Object(t)) = self.a.object(v.id).get("UITabBarItem").cloned() {
                tab_items.push(t);
            }
        }
        let arr = self.a.array("NSArray", &tab_items);
        self.a.set(tb, "UIItems", Value::Object(arr));
        self.a.set(tb, "UIBarTranslucence", Value::Int(1));

        let ids: Vec<ObjId> = vcs.iter().map(|v| v.id).collect();
        let children = self.a.array("NSMutableArray", &ids);
        self.a
            .set(tc, "UIChildViewControllers", Value::Object(children));
        self.a.set(tc, "UITabBar", Value::Object(tb));
        let custom_vcs = self.a.array("NSMutableArray", &ids);
        self.a.set(
            tc,
            "UICustomizableViewControllers",
            Value::Object(custom_vcs),
        );
        let all = self.a.array("NSMutableArray", &ids);
        self.a.set(tc, "UIViewControllers", Value::Object(all));
        self.container_class(tc, custom, "UITabBarController");
        let mut items = vec![Item::Leaf(tb)];
        items.extend(vcs.into_iter().map(Item::View));
        Ok(ViewOut { id: tc, items })
    }
}

pub fn compile_xib_file(input: &Path, output: &Path, module: &str) -> Result<()> {
    let mut text =
        std::fs::read_to_string(input).with_context(|| format!("reading {}", input.display()))?;
    // Xcode 3's archive format, which iPhone OS 2 and 3 projects have.
    if crate::legacy_xib::is_legacy(&text) {
        text = crate::legacy_xib::to_document(&text)
            .with_context(|| format!("reading {} (Interface Builder 3)", input.display()))?;
    }
    let nib =
        compile_xib(&text, module).with_context(|| format!("compiling {}", input.display()))?;
    if output.is_dir() {
        std::fs::remove_dir_all(output)?;
    }
    if let Some(p) = output.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(output, nib)?;
    Ok(())
}

/// Compiles a `.xib` into one nib. The top-level objects are the
/// placeholders (as proxies) and the document's objects, in order.
pub fn compile_xib(xml: &str, module: &str) -> Result<Vec<u8>> {
    let doc = Document::parse(xml).context("parsing xib XML")?;
    let root = doc.root_element();
    if root.attribute("type") != Some("com.apple.InterfaceBuilder3.CocoaTouch.XIB") {
        return Err(unsupported(
            "interface builder document type",
            format!(
                "not an iOS xib (type {:?})",
                root.attribute("type").unwrap_or("")
            ),
        ));
    }
    let objects = child(root, "objects").context("xib without objects")?;
    let resources = Resources::read(root);
    let mut b = Builder {
        a: Builder::new_archive(),
        res: &resources,
        ids: HashMap::new(),
        module: module.to_string(),
        constrained: constrained_ids(objects),
        kv: Vec::new(),
    };
    let mut top = Vec::new();
    let mut all = Vec::new();
    let mut views = Vec::new();
    for o in objects.children().filter(Node::is_element) {
        match o.tag_name().name() {
            "placeholder" => {
                let name = o.attribute("placeholderIdentifier").unwrap_or("");
                let p = b.proxy(name);
                if let Some(i) = o.attribute("id") {
                    b.ids.insert(i.to_string(), p);
                }
                top.push(p);
                all.push(p);
            }
            "customObject" => {
                let v = b.custom_object(o)?;
                top.push(v.id);
                views.push(v);
            }
            "viewController" => {
                let v = b.xib_view_controller(o, None, root)?;
                top.push(v.id);
                views.push(v);
            }
            "navigationController" => {
                let v = b.xib_navigation_controller(o, root)?;
                top.push(v.id);
                views.push(v);
            }
            "tabBarController" => {
                let v = b.xib_tab_bar_controller(o, root)?;
                top.push(v.id);
                views.push(v);
            }
            _ => {
                let v = b.view(o, None)?;
                if o.has_tag_name("view") || o.has_tag_name("window") {
                    b.size_to_device(o, v.id, root);
                }
                top.push(v.id);
                views.push(v);
            }
        }
    }
    // Objects: the proxies, the top-level views, then each view's subtree.
    for v in &views {
        all.push(v.id);
    }
    all.extend(breadth_first(&views.iter().collect::<Vec<_>>()));
    // IB orders connections: outlet collections, outlets, then actions;
    // outlets by label, actions by event mask (none first), then label
    // (Buttons.xib, Bars.xib).
    let mut conns = connections(objects)?;
    conns.sort_by(|x, y| {
        let rank = |k: &ConnKind| match k {
            ConnKind::Collection(_) => (0, 0),
            ConnKind::Outlet => (1, 0),
            ConnKind::Event(mask) => (2, mask.unwrap_or(0)),
        };
        (rank(&x.kind), &x.label).cmp(&(rank(&y.kind), &y.label))
    });
    let resolve = |b: &Builder, id: &str| -> Result<ObjId> {
        b.ids.get(id).copied().ok_or_else(|| {
            unsupported(
                "connection to unknown object",
                format!("connection end {id} is not an object banane compiled"),
            )
        })
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < conns.len() {
        let c = &conns[i];
        let source = resolve(&b, &c.source)?;
        let destination = resolve(&b, &c.destination)?;
        match &c.kind {
            ConnKind::Outlet => out.push(outlet(&mut b.a, &c.label, source, destination)),
            ConnKind::Collection(class) => {
                // One connection per property, holding every destination.
                let mut dests = vec![destination];
                let mut j = i + 1;
                while j < conns.len()
                    && matches!(conns[j].kind, ConnKind::Collection(_))
                    && conns[j].label == c.label
                    && conns[j].source == c.source
                {
                    dests.push(resolve(&b, &conns[j].destination)?);
                    j += 1;
                }
                let k = b.a.add("UIRuntimeOutletCollectionConnection");
                let l = b.a.string(&c.label);
                b.a.set(k, "UILabel", Value::Object(l));
                b.a.set(k, "UISource", Value::Object(source));
                let arr = b.a.array("NSMutableArray", &dests);
                b.a.set(k, "UIDestination", Value::Object(arr));
                let cn = b.a.string(class);
                b.a.set(k, "runtimeCollectionClassName", Value::Object(cn));
                b.a.set(k, "addsContentToExistingCollection", Value::Bool(false));
                out.push(k);
                i = j;
                continue;
            }
            ConnKind::Event(mask) => {
                let k = b.a.add("UIRuntimeEventConnection");
                let l = b.a.string(&c.label);
                b.a.set(k, "UILabel", Value::Object(l));
                b.a.set(k, "UISource", Value::Object(source));
                b.a.set(k, "UIDestination", Value::Object(destination));
                if let Some(mask) = mask {
                    b.a.set(k, "UIEventMask", Value::Int(*mask));
                }
                out.push(k);
            }
        }
        i += 1;
    }
    let kv = std::mem::take(&mut b.kv);
    finish(&mut b.a, &top, &all, &out, &kv);
    Ok(b.a.to_bytes())
}

/// Returns the unsupported-feature detail if `e` (or its cause) is one.
pub fn as_unsupported(e: &anyhow::Error) -> Option<&Unsupported> {
    e.chain().find_map(|c| c.downcast_ref::<Unsupported>())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STORYBOARD: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<document type="com.apple.InterfaceBuilder3.CocoaTouch.Storyboard.XIB" version="3.0" initialViewController="vc">
  <scenes><scene sceneID="s"><objects>
    <viewController storyboardIdentifier="Home" id="vc" customClass="ViewController" customModuleProvider="target" sceneMemberID="viewController">
      <view key="view" contentMode="scaleToFill" id="root">
        <rect key="frame" x="0.0" y="0.0" width="390" height="844"/>
        <autoresizingMask key="autoresizingMask" widthSizable="YES" heightSizable="YES"/>
        <subviews>
          <label text="Hi" textAlignment="center" translatesAutoresizingMaskIntoConstraints="NO" id="lbl">
            <rect key="frame" x="10" y="20" width="100" height="40"/>
            <fontDescription key="fontDescription" type="boldSystem" pointSize="20"/>
            <color key="textColor" red="0.5" green="0.25" blue="1" alpha="1" colorSpace="custom" customColorSpace="sRGB"/>
          </label>
        </subviews>
        <viewLayoutGuide key="safeArea" id="sa"/>
        <color key="backgroundColor" name="Brand"/>
        <constraints>
          <constraint firstItem="lbl" firstAttribute="top" secondItem="sa" secondAttribute="top" constant="8" id="c1"/>
          <constraint firstAttribute="width" secondItem="lbl" secondAttribute="width" multiplier="2" priority="750" id="c2"/>
        </constraints>
      </view>
      <connections><outlet property="title" destination="lbl" id="o1"/></connections>
    </viewController>
  </objects></scene></scenes>
  <resources><namedColor name="Brand"><color white="0.5" alpha="1" colorSpace="custom" customColorSpace="genericGamma22GrayColorSpace"/></namedColor></resources>
</document>"#;

    fn class_count(a: &Archive, class: &str) -> usize {
        a.objects.iter().filter(|o| o.class == class).count()
    }

    #[test]
    fn compiles_a_view_controller() {
        let c = compile(STORYBOARD, "App").unwrap();
        assert_eq!(
            c.info["UIStoryboardDesignatedEntryPointIdentifier"].as_string(),
            Some("Home")
        );
        let names: Vec<&str> = c.nibs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["Home", "vc-view-root"]);

        let vc = Archive::parse(&c.nibs[0].1).unwrap();
        let strings: Vec<String> = vc
            .objects
            .iter()
            .filter_map(|o| match o.get("NS.bytes") {
                Some(Value::Data(d)) => Some(String::from_utf8_lossy(d).into_owned()),
                _ => None,
            })
            .collect();
        assert!(strings.contains(&"App.ViewController".to_string()));
        assert!(strings.contains(&"UpstreamPlaceholder-1".to_string()));

        let view = Archive::parse(&c.nibs[1].1).unwrap();
        assert_eq!(class_count(&view, "UILabel"), 1);
        // Two of ours plus the safe area guide's four system constraints.
        assert_eq!(class_count(&view, "NSLayoutConstraint"), 6);
        assert_eq!(class_count(&view, "UIRuntimeOutletConnection"), 2);
        let label = view.objects.iter().find(|o| o.class == "UILabel").unwrap();
        assert_eq!(label.get("UITextAlignment"), Some(&Value::Int(1)));
        let color = view
            .objects
            .iter()
            .find(|o| o.get("UIDynamicCatalogName").is_some())
            .unwrap();
        assert_eq!(color.get("NSWhite"), Some(&Value::Data(b"0.5".to_vec())));
        let wide = view
            .objects
            .iter()
            .find(|o| o.get("NSPriority").is_some())
            .unwrap();
        assert_eq!(wide.get("NSMultiplier"), Some(&Value::Double(2.0)));
    }

    #[test]
    fn compiles_a_navigation_controller() {
        let sb = r#"<?xml version="1.0" encoding="UTF-8"?>
<document type="com.apple.InterfaceBuilder3.CocoaTouch.Storyboard.XIB" version="3.0" initialViewController="nc">
  <scenes>
    <scene sceneID="s0">
      <objects>
        <navigationController storyboardIdentifier="Nav" modalPresentationStyle="formSheet" id="nc" sceneMemberID="viewController">
          <navigationBar key="navigationBar" contentMode="scaleToFill" id="bar">
            <rect key="frame" x="0.0" y="0.0" width="393" height="44"/>
            <autoresizingMask key="autoresizingMask"/>
          </navigationBar>
          <connections>
            <segue destination="vc" kind="relationship" relationship="rootViewController" id="sg"/>
          </connections>
        </navigationController>
      </objects>
    </scene>
    <scene sceneID="s1">
      <objects>
        <viewController id="vc" sceneMemberID="viewController">
          <view key="view" contentMode="scaleToFill" id="root">
            <rect key="frame" x="0.0" y="0.0" width="393" height="852"/>
          </view>
          <navigationItem key="navigationItem" title="Hi" id="ni">
            <barButtonItem key="rightBarButtonItem" systemItem="done" id="bb">
              <connections>
                <action selector="done:" destination="vc" id="ac"/>
              </connections>
            </barButtonItem>
          </navigationItem>
        </viewController>
      </objects>
    </scene>
  </scenes>
</document>"#;
        let c = compile(sb, "App").unwrap();
        assert_eq!(
            c.info["UIStoryboardDesignatedEntryPointIdentifier"].as_string(),
            Some("Nav")
        );
        let names: Vec<&str> = c.nibs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["Nav", "UIViewController-vc", "vc-view-root"]);
        let nav = Archive::parse(&c.nibs[0].1).unwrap();
        assert_eq!(class_count(&nav, "UINavigationBar"), 1);
        assert_eq!(class_count(&nav, "UINavigationItem"), 1);
        assert_eq!(class_count(&nav, "UIRuntimeEventConnection"), 1);
        let item = nav
            .objects
            .iter()
            .find(|o| o.class == "UIBarButtonItem")
            .unwrap();
        assert_eq!(item.get("UISystemItem"), Some(&Value::Int(0)));
    }

    #[test]
    fn reports_unsupported_views() {
        let xml = STORYBOARD
            .replace("<label ", "<pickerView ")
            .replace("</label>", "</pickerView>");
        let e = compile(&xml, "App").err().unwrap();
        assert_eq!(as_unsupported(&e).unwrap().0, "view pickerView");
    }

    const XIB: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<document type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="3.0">
  <objects>
    <placeholder placeholderIdentifier="IBFilesOwner" id="-1"/>
    <placeholder placeholderIdentifier="IBFirstResponder" id="-2"/>
    <tableViewCell indentationWidth="10" reuseIdentifier="Cell" id="cell" customClass="Cell" customModuleProvider="target">
      <rect key="frame" x="0.0" y="0.0" width="320" height="44"/>
      <tableViewCellContentView key="contentView" id="content">
        <rect key="frame" x="0.0" y="0.0" width="320" height="44"/>
        <autoresizingMask key="autoresizingMask"/>
        <subviews>
          <switch on="YES" id="sw"><rect key="frame" x="10" y="6" width="51" height="31"/></switch>
        </subviews>
      </tableViewCellContentView>
      <connections><outlet property="toggle" destination="sw" id="o1"/></connections>
    </tableViewCell>
  </objects>
</document>"#;

    #[test]
    fn target_module_wins_over_the_recorded_one() {
        // IB records the module the class was in when it was set
        // (customModule), but "Inherit Module From Target" means the
        // module the nib is built for.
        let xml = XIB.replace(
            r#"customClass="Cell" customModuleProvider"#,
            r#"customClass="Cell" customModule="Old_Name" customModuleProvider"#,
        );
        let a = Archive::parse(&compile_xib(&xml, "App").unwrap()).unwrap();
        let cell = a
            .objects
            .iter()
            .find(|o| o.get("UIOriginalClassName").is_some())
            .unwrap();
        let Some(Value::Object(name)) = cell.get("UIClassName") else {
            panic!("no class name")
        };
        assert_eq!(
            a.objects[name.0 as usize].get("NS.bytes"),
            Some(&Value::Data(b"_TtC3App4Cell".to_vec()))
        );
    }

    #[test]
    fn compiles_an_iphone_os_3_main_window() {
        // A cut-down conformance corpus/ibtool/Window.xib and Tabs.xib.
        let xib = r#"<?xml version="1.0" encoding="UTF-8"?>
<document type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="3.0">
    <objects>
        <placeholder placeholderIdentifier="IBFilesOwner" id="-1" customClass="UIApplication">
            <connections>
                <outlet property="delegate" destination="CO1" id="O01"/>
            </connections>
        </placeholder>
        <placeholder placeholderIdentifier="IBFirstResponder" id="-2" customClass="UIResponder"/>
        <customObject id="CO1" customClass="AppDelegate">
            <connections>
                <outlet property="window" destination="WN1" id="O02"/>
            </connections>
        </customObject>
        <window opaque="NO" clearsContextBeforeDrawing="NO" contentMode="scaleToFill" id="WN1">
            <rect key="frame" x="0.0" y="0.0" width="320" height="480"/>
        </window>
        <navigationController id="NC1">
            <navigationBar key="navigationBar" contentMode="scaleToFill" barStyle="black" id="NB1">
                <rect key="frame" x="0.0" y="20" width="320" height="44"/>
            </navigationBar>
            <viewControllers>
                <viewController nibName="Root" id="VC1">
                    <navigationItem key="navigationItem" title="Root" id="NI1"/>
                </viewController>
            </viewControllers>
        </navigationController>
        <tabBarController id="TC1">
            <tabBar key="tabBar" contentMode="scaleToFill" id="TB1">
                <rect key="frame" x="0.0" y="431" width="320" height="49"/>
            </tabBar>
            <viewControllers>
                <viewController id="VC2">
                    <tabBarItem key="tabBarItem" systemItem="favorites" id="TI1"/>
                </viewController>
            </viewControllers>
        </tabBarController>
    </objects>
</document>"#;
        let a = Archive::parse(&compile_xib(xib, "").unwrap()).unwrap();
        let delegate = a
            .objects
            .iter()
            .find(|o| o.class == "UIClassSwapper" && o.get("UINibName").is_none())
            .unwrap();
        assert!(delegate.get("UIClassName").is_some());
        let window = a.objects.iter().find(|o| o.class == "UIWindow").unwrap();
        assert!(window.get("UIResizesToFullScreen").is_some());
        let nb = a
            .objects
            .iter()
            .find(|o| o.class == "UINavigationBar")
            .unwrap();
        assert!(matches!(nb.get("UIBarStyle"), Some(Value::Int(1))));
        assert!(nb.get("UIIsLocked").is_some());
        let vc = a
            .objects
            .iter()
            .find(|o| o.class == "UIViewController" && o.get("UINibName").is_some())
            .unwrap();
        assert!(vc.get("UINavigationItem").is_some());
        assert!(vc.get("UIParentViewController").is_some());
        assert_eq!(class_count(&a, "UITabBarController"), 1);
        let item = a
            .objects
            .iter()
            .find(|o| o.class == "UITabBarItem")
            .unwrap();
        assert!(matches!(item.get("UISystemItem"), Some(Value::Int(1))));
        assert_eq!(class_count(&a, "UIRuntimeOutletConnection"), 2);
    }

    #[test]
    fn compiles_navigation_bars_and_page_controls() {
        // A cut-down conformance corpus/ibtool/Pages.xib.
        let xib = r#"<?xml version="1.0" encoding="UTF-8"?>
<document type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="3.0">
    <objects>
        <placeholder placeholderIdentifier="IBFilesOwner" id="-1"/>
        <view contentMode="scaleToFill" id="VW0">
            <rect key="frame" x="0.0" y="0.0" width="320" height="460"/>
            <subviews>
                <navigationBar contentMode="scaleToFill" id="NB1">
                    <rect key="frame" x="0.0" y="0.0" width="320" height="44"/>
                    <items>
                        <navigationItem title="Info" prompt="Prompt" id="NI1">
                            <barButtonItem key="leftBarButtonItem" systemItem="done" id="BI1">
                                <connections>
                                    <action selector="done:" destination="-1" id="A01"/>
                                </connections>
                            </barButtonItem>
                        </navigationItem>
                    </items>
                </navigationBar>
                <pageControl opaque="NO" contentMode="scaleToFill" hidesForSinglePage="YES" numberOfPages="5" currentPage="2" id="PC1">
                    <rect key="frame" x="20" y="250" width="280" height="36"/>
                    <connections>
                        <action selector="pageTurn:" destination="-1" eventType="valueChanged" id="A02"/>
                    </connections>
                </pageControl>
            </subviews>
        </view>
    </objects>
</document>"#;
        let a = Archive::parse(&compile_xib(xib, "").unwrap()).unwrap();
        let nb = a
            .objects
            .iter()
            .find(|o| o.class == "UINavigationBar")
            .unwrap();
        assert!(nb.get("UIOpaque").is_none());
        assert!(matches!(nb.get("UIBarPosition"), Some(Value::Int(2))));
        let ni = a
            .objects
            .iter()
            .find(|o| o.class == "UINavigationItem")
            .unwrap();
        assert!(ni.get("UIPrompt").is_some());
        assert!(ni.get("UINavigationBar").is_some());
        let pc = a
            .objects
            .iter()
            .find(|o| o.class == "UIPageControl")
            .unwrap();
        assert!(matches!(pc.get("UINumberOfPages"), Some(Value::Int(5))));
        assert!(matches!(pc.get("UICurrentPage"), Some(Value::Int(2))));
        assert!(pc.get("UIHideForSinglePage").is_some());
        assert_eq!(class_count(&a, "UIRuntimeEventConnection"), 2);
    }

    #[test]
    fn compiles_map_views_and_system_buttons() {
        // A cut-down conformance corpus/ibtool/Maps.xib.
        let xib = r#"<?xml version="1.0" encoding="UTF-8"?>
<document type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="3.0">
    <objects>
        <placeholder placeholderIdentifier="IBFilesOwner" id="-1"/>
        <view contentMode="scaleToFill" id="VW0">
            <rect key="frame" x="0.0" y="0.0" width="320" height="460"/>
            <subviews>
                <mapView clipsSubviews="YES" multipleTouchEnabled="YES" contentMode="scaleToFill" mapType="hybrid" zoomEnabled="NO" showsUserLocation="YES" id="MV1">
                    <rect key="frame" x="0.0" y="0.0" width="320" height="200"/>
                    <connections>
                        <outlet property="delegate" destination="-1" id="O01"/>
                    </connections>
                </mapView>
                <button opaque="NO" contentMode="scaleToFill" buttonType="contactAdd" showsTouchWhenHighlighted="YES" id="BT1">
                    <rect key="frame" x="20" y="250" width="29" height="29"/>
                    <fontDescription key="fontDescription" name="Helvetica-Bold" family="Helvetica" pointSize="15"/>
                    <state key="normal" title="Add"/>
                </button>
            </subviews>
        </view>
    </objects>
</document>"#;
        let a = Archive::parse(&compile_xib(xib, "").unwrap()).unwrap();
        let mv = a.objects.iter().find(|o| o.class == "MKMapView").unwrap();
        assert!(matches!(mv.get("MKMapType"), Some(Value::Int(2))));
        assert!(matches!(mv.get("MKZoomEnabled"), Some(Value::Bool(false))));
        assert!(matches!(mv.get("MKScrollEnabled"), Some(Value::Bool(true))));
        assert!(matches!(
            mv.get("MKShowsUserLocation"),
            Some(Value::Bool(true))
        ));
        assert!(matches!(mv.get("MKDelegate"), Some(Value::Nil)));
        assert_eq!(class_count(&a, "MKHybridMapConfiguration"), 1);
        assert_eq!(class_count(&a, "UIRuntimeOutletConnection"), 1);
        let bt = a.objects.iter().find(|o| o.class == "UIButton").unwrap();
        assert!(matches!(bt.get("UIButtonType"), Some(Value::Int(5))));
        assert!(matches!(
            bt.get("UIShowsTouchWhenHighlighted"),
            Some(Value::Bool(true))
        ));
        assert!(bt.get("UIViewContentHuggingPriority").is_some());
        assert!(bt.get("UIFont").is_none());
        assert!(bt.get("UIButtonStatefulContent").is_none());
    }

    #[test]
    fn compiles_a_xib_cell() {
        let a = Archive::parse(&compile_xib(XIB, "App").unwrap()).unwrap();
        let cell = a
            .objects
            .iter()
            .find(|o| o.get("UIOriginalClassName").is_some())
            .unwrap();
        assert_eq!(cell.class, "UIClassSwapper");
        assert!(cell.get("UIContentView").is_some());
        assert_eq!(class_count(&a, "_UITableViewCellSeparatorView"), 1);
        assert_eq!(class_count(&a, "UIRuntimeOutletConnection"), 1);
        // A switch's frame comes back as a key-value pair.
        assert_eq!(class_count(&a, "UINibKeyValuePair"), 1);
        let content = a
            .objects
            .iter()
            .find(|o| o.class == "UITableViewCellContentView")
            .unwrap();
        assert!(content.get("UIAutoresizingMask").is_none());
    }

    #[test]
    fn compiles_sliders_and_toolbars() {
        // A cut-down conformance corpus/ibtool/Bars.xib.
        let xib = r#"<?xml version="1.0" encoding="UTF-8"?>
<document type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="3.0" targetRuntime="iOS.CocoaTouch">
    <objects>
        <placeholder placeholderIdentifier="IBFilesOwner" id="-1" userLabel="File's Owner">
            <connections>
                <outlet property="doneItem" destination="BI3" id="O1"/>
            </connections>
        </placeholder>
        <view contentMode="scaleToFill" id="VW0">
            <rect key="frame" x="0.0" y="0.0" width="320" height="416"/>
            <subviews>
                <slider opaque="NO" contentMode="scaleToFill" enabled="NO" contentHorizontalAlignment="center" contentVerticalAlignment="center" value="0.2" minValue="-1" maxValue="2" continuous="NO" id="SL1">
                    <rect key="frame" x="18" y="20" width="284" height="31"/>
                    <connections>
                        <action selector="scrub:" destination="-1" eventType="valueChanged" id="A1"/>
                        <action selector="scrubbingDone:" destination="-1" eventType="touchUpInside" id="A2"/>
                    </connections>
                </slider>
                <toolbar opaque="NO" contentMode="scaleToFill" barStyle="black" id="TB1">
                    <rect key="frame" x="0.0" y="200" width="320" height="44"/>
                    <items>
                        <barButtonItem systemItem="play" id="BI1"/>
                        <barButtonItem style="plain" systemItem="flexibleSpace" id="BI2"/>
                        <barButtonItem style="done" title="Done" id="BI3">
                            <connections>
                                <action selector="done:" destination="-1" id="A3"/>
                            </connections>
                        </barButtonItem>
                        <barButtonItem enabled="NO" title="Off" id="BI4"/>
                        <barButtonItem style="plain" image="TBLeaf.png" id="BI5"/>
                        <barButtonItem tag="7" title="Tagged" id="BI6"/>
                    </items>
                </toolbar>
            </subviews>
        </view>
    </objects>
</document>"#;
        let a = Archive::parse(&compile_xib(xib, "App").unwrap()).unwrap();
        let slider = a.objects.iter().find(|o| o.class == "UISlider").unwrap();
        assert_eq!(slider.get("UIDisabled"), Some(&Value::Bool(true)));
        assert_eq!(slider.get("UIValue"), Some(&Value::Float(0.2)));
        assert_eq!(slider.get("UIMinValue"), Some(&Value::Float(-1.0)));
        assert_eq!(slider.get("UIMaxValue"), Some(&Value::Float(2.0)));
        assert_eq!(slider.get("UIContinuous"), Some(&Value::Bool(false)));
        let toolbar = a.objects.iter().find(|o| o.class == "UIToolbar").unwrap();
        assert_eq!(toolbar.get("UIBarStyle"), Some(&Value::Int(1)));
        assert_eq!(class_count(&a, "UIBarButtonItem"), 6);
        let items: Vec<_> = a
            .objects
            .iter()
            .filter(|o| o.class == "UIBarButtonItem")
            .collect();
        assert_eq!(items[0].get("UISystemItem"), Some(&Value::Int(17)));
        assert_eq!(items[0].get("UIStyle"), Some(&Value::Int(1)));
        assert_eq!(items[1].get("UIStyle"), None);
        assert_eq!(items[1].get("UIHidesSharedBG"), Some(&Value::Bool(true)));
        assert_eq!(items[2].get("UIStyle"), Some(&Value::Int(2)));
        assert!(items[2].get("UITitle").is_some());
        assert_eq!(items[3].get("UIEnabled"), None);
        assert_eq!(items[4].get("UIStyle"), None);
        assert!(items[4].get("UIImage").is_some());
        assert_eq!(items[5].get("UITag"), Some(&Value::Int(7)));
        // Actions: the bar button item's, without an event, then by event.
        let masks: Vec<_> = a
            .objects
            .iter()
            .filter(|o| o.class == "UIRuntimeEventConnection")
            .map(|o| o.get("UIEventMask").cloned())
            .collect();
        assert_eq!(masks, [None, Some(Value::Int(64)), Some(Value::Int(4096))]);
    }

    #[test]
    fn compiles_pre_ios_13_text_colours() {
        // React Native 0.63's launch screen names UIColor's text colours
        // with no value beside them.
        let xib = r#"<?xml version="1.0" encoding="UTF-8"?>
<document type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="3.0">
  <objects>
    <placeholder placeholderIdentifier="IBFilesOwner" id="-1"/>
    <placeholder placeholderIdentifier="IBFirstResponder" id="-2"/>
    <view contentMode="scaleToFill" id="root">
      <rect key="frame" x="0.0" y="0.0" width="320" height="480"/>
      <subviews>
        <label text="Dark" id="dark">
          <rect key="frame" x="20" y="20" width="100" height="20"/>
          <color key="textColor" cocoaTouchSystemColor="darkTextColor"/>
        </label>
        <label text="Light" id="light">
          <rect key="frame" x="20" y="60" width="100" height="20"/>
          <color key="textColor" cocoaTouchSystemColor="lightTextColor"/>
        </label>
      </subviews>
    </view>
  </objects>
</document>"#;
        let a = Archive::parse(&compile_xib(xib, "App").unwrap()).unwrap();
        let named: Vec<_> = a
            .objects
            .iter()
            .filter(|o| o.class == "UIColor" && o.get("UISystemColorName").is_some())
            .collect();
        assert_eq!(named.len(), 2);
        assert!(named
            .iter()
            .any(|o| o.get("UIWhite") == Some(&Value::Float(0.0))));
        assert!(named
            .iter()
            .any(|o| o.get("UIWhite") == Some(&Value::Float(1.0))
                && o.get("UIAlpha") == Some(&Value::Float(0.6))));
    }

    #[test]
    fn moves_a_collection_cells_constraints_to_an_id_less_content_view() {
        let xib = r#"<?xml version="1.0" encoding="UTF-8"?>
<document type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="3.0">
  <objects>
    <placeholder placeholderIdentifier="IBFilesOwner" id="-1"/>
    <placeholder placeholderIdentifier="IBFirstResponder" id="-2"/>
    <collectionViewCell id="cell">
      <rect key="frame" x="0.0" y="0.0" width="100" height="50"/>
      <view key="contentView">
        <rect key="frame" x="0.0" y="0.0" width="100" height="50"/>
        <subviews>
          <label text="A" translatesAutoresizingMaskIntoConstraints="NO" id="lbl">
            <rect key="frame" x="8" y="15" width="40" height="20"/>
          </label>
        </subviews>
      </view>
      <viewLayoutGuide key="safeArea" id="sa"/>
      <constraints>
        <constraint firstItem="lbl" firstAttribute="leading" secondItem="cell" secondAttribute="leading" constant="8" id="c1"/>
        <constraint firstItem="lbl" firstAttribute="top" secondItem="sa" secondAttribute="top" id="c2"/>
      </constraints>
    </collectionViewCell>
  </objects>
</document>"#;
        let a = Archive::parse(&compile_xib(xib, "App").unwrap()).unwrap();
        let content = a.objects.iter().find(|o| o.class == "UIView").unwrap();
        assert!(content
            .get("UIViewDoesNotTranslateAutoresizingMaskIntoConstraints")
            .is_some());
        assert!(content.get("UIViewAutolayoutConstraints").is_some());
        assert!(content.get("UIViewLayoutGuides").is_some());
        // The two moved constraints, the safe area guide's four edges, and
        // four generated ones that pin the cell to its content view.
        assert_eq!(class_count(&a, "NSLayoutConstraint"), 10);
        let cell = a
            .objects
            .iter()
            .find(|o| o.class == "UICollectionViewCell")
            .unwrap();
        assert!(cell.get("UIViewAutolayoutConstraints").is_some());
    }

    #[test]
    fn formats_and_converts_colours() {
        assert_eq!(short(0.2352941), "0.235");
        assert_eq!(short(1.0), "1");
        assert_eq!(short(0.000123871), "0.000124");
        assert_eq!(short(-0.026625667), "-0.0266");
        // Xcode writes P3 (0.961, 0.737, 0.408) as about (1.00237, 0.7258, 0.3399).
        let c = p3_to_srgb([0.9607843137, 0.737254902, 0.4078431373]);
        for (got, want) in c.iter().zip([1.0023733, 0.72579974, 0.3399121]) {
            assert!((got - want).abs() < 2e-4, "{got} vs {want}");
        }
        // Calibrated white is gamma 1.8.
        assert!((srgb_encode((1.0f64 / 3.0).powf(1.8)) - 0.40781933).abs() < 1e-6);
    }
}
