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
use std::collections::HashMap;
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
        _ => return None,
    })
}

fn round10(v: f64) -> f64 {
    (v * 1e10).round() / 1e10
}

/// `0.2352941` -> `0.235`, `1.0` -> `1`.
fn short(v: f64) -> String {
    let s = format!("{:.3}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".into()
    } else {
        s.into()
    }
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

    fn color(&mut self, c: Node) -> Result<ObjId> {
        let id = self.a.add("UIColor");
        let mut value = c;
        let mut fixed: Option<(f64, f64)> = None;
        if let Some(sys) = c.attribute("systemColor") {
            let s = self.a.string(sys);
            self.a.set(id, "UISystemColorName", Value::Object(s));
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
        let alpha = fixed.map(|f| f.1).or(num(value, "alpha")).unwrap_or(1.0);
        if let Some(w) = fixed.map(|f| f.0).or(num(value, "white")) {
            self.a.set(id, "UIColorComponentCount", Value::Int(2));
            component(&mut self.a, id, "UIWhite", w, false);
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
            match value.attribute("customColorSpace").unwrap_or("sRGB") {
                "sRGB" | "calibratedRGB" | "deviceRGB" => {}
                other => {
                    return Err(unsupported(
                        format!("color space {other}"),
                        format!("colour space {other} is not supported by banane yet"),
                    ))
                }
            }
            self.a.set(id, "UIColorComponentCount", Value::Int(4));
            component(&mut self.a, id, "UIRed", r, false);
            component(&mut self.a, id, "UIGreen", g, false);
            component(&mut self.a, id, "UIBlue", b, false);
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
        let size = num(f, "pointSize").unwrap_or(17.0);
        let bold = match f.attribute("type") {
            Some("system") => false,
            Some("boldSystem") => true,
            other => {
                return Err(unsupported(
                    format!("font type {}", other.unwrap_or("custom")),
                    format!(
                    "fonts other than the system font (type {}) are not supported by banane yet",
                    other.unwrap_or("custom")
                ),
                ))
            }
        };
        if f.attribute("weight").is_some() {
            return Err(unsupported(
                "system font weight",
                "system fonts with an explicit weight are not supported by banane yet",
            ));
        }
        let id = self.a.add("UIFont");
        let name = self
            .a
            .string(if bold { ".SFUI-Bold" } else { ".SFUI-Regular" });
        let desc = self.a.add("UIFontDescriptor");
        let usage_key = self.a.string("NSCTFontUIUsageAttribute");
        let size_key = self.a.string("NSFontSizeAttribute");
        let size_val = self.a.add("NSNumber");
        self.a.set(size_val, "NS.dblval", Value::Double(size));
        let attrs = if bold {
            let usage = self.a.string("CTFontEmphasizedUsage");
            let override_key = self.a.string("NSCTFontUIUsageOverrideAttribute");
            let override_val = self.a.string("CTFontBoldUsage");
            self.a.array(
                "NSMutableDictionary",
                &[
                    usage_key,
                    usage,
                    override_key,
                    override_val,
                    size_key,
                    size_val,
                ],
            )
        } else {
            let usage = self.a.string("CTFontRegularUsage");
            self.a
                .array("NSDictionary", &[usage_key, usage, size_key, size_val])
        };
        self.a
            .set(desc, "UIFontDescriptorAttributes", Value::Object(attrs));
        self.a
            .set(desc, "UIFontDescriptorOptions", Value::Int(2147517444));
        self.a.set(id, "UIFontName", Value::Object(name));
        self.a.set(id, "UIFontDescriptor", Value::Object(desc));
        self.a.set(id, "UIFontPointSize", Value::Double(size));
        self.a.set(id, "UIFontTextStyleForScaling", Value::Nil);
        self.a
            .set(id, "UIFontPointSizeForScaling", Value::Double(0.0));
        self.a
            .set(id, "UIFontMaximumPointSizeAfterScaling", Value::Double(0.0));
        self.a
            .set(id, "UIFontTraits", Value::Int(if bold { 2 } else { 0 }));
        self.a.set(id, "UISystemFont", Value::Bool(true));
        self.a.set(id, "NSName", Value::Object(name));
        self.a.set(id, "NSSize", Value::Double(size));
        Ok(id)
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
    /// The nib objects for this view and its subviews, in UINibObjectsKey order.
    objects: Vec<ObjId>,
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
        let class = match vc.attribute("customClass") {
            Some(c) => match (
                vc.attribute("customModule"),
                vc.attribute("customModuleProvider"),
            ) {
                (Some(m), _) => format!("{m}.{c}"),
                (None, Some("target")) if !module.is_empty() => format!("{module}.{c}"),
                _ => c.to_string(),
            },
            None => "UIViewController".to_string(),
        };
        for c in vc.children().filter(Node::is_element) {
            match c.tag_name().name() {
                "view"
                | "connections"
                | "layoutGuides"
                | "extendedEdge"
                | "simulatedMetricsContainer"
                | "navigationItem"
                | "size"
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
        objects.extend(root.objects.iter().filter(|o| **o != root.id));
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
        finish(&mut b.a, &top, &objects, &connections);
        let view_nib = b.a.to_bytes();

        // The view controller nib.
        let mut a = Builder::new_archive();
        let mut b = Builder {
            a: std::mem::take(&mut a),
            res,
            ids: HashMap::new(),
        };
        let owner = b.proxy("IBFilesOwner");
        let responder = b.proxy("IBFirstResponder");
        let placeholder = b.proxy("UIStoryboardPlaceholder");
        let swapper = b.a.add("UIClassSwapper");
        let table = if upstream.is_some() {
            let k = b.a.string("UpstreamPlaceholder-1");
            b.a.array("NSDictionary", &[k, swapper])
        } else {
            b.a.array("NSDictionary", &[])
        };
        b.a.set(
            swapper,
            "UIExternalObjectsTableForViewLoading",
            Value::Object(table),
        );
        let vn = b.a.string(&view_nib_name);
        b.a.set(swapper, "UINibName", Value::Object(vn));
        if let Some(sid) = vc.attribute("storyboardIdentifier") {
            let s = b.a.string(sid);
            b.a.set(swapper, "UIStoryboardIdentifier", Value::Object(s));
        }
        let cn = b.a.string(&class);
        b.a.set(swapper, "UIClassName", Value::Object(cn));
        let on = if class == "UIViewController" {
            cn
        } else {
            b.a.string("UIViewController")
        };
        b.a.set(swapper, "UIOriginalClassName", Value::Object(on));
        let top = vec![owner, responder, placeholder, swapper];
        let c1 = outlet(&mut b.a, "storyboard", swapper, placeholder);
        let c2 = outlet(&mut b.a, "sceneViewController", owner, swapper);
        finish(&mut b.a, &top, &top, &[c1, c2]);
        Ok(ViewController {
            nib_name,
            vc_nib: b.a.to_bytes(),
            view_nib_name,
            view_nib,
        })
    }
}

fn outlet(a: &mut Archive, label: &str, source: ObjId, dest: ObjId) -> ObjId {
    let c = a.add("UIRuntimeOutletConnection");
    let l = a.string(label);
    a.set(c, "UILabel", Value::Object(l));
    a.set(c, "UISource", Value::Object(source));
    a.set(c, "UIDestination", Value::Object(dest));
    c
}

fn finish(a: &mut Archive, top: &[ObjId], objects: &[ObjId], connections: &[ObjId]) {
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
        "UINibKeyValuePairsKey",
    ] {
        a.set(root, k, Value::Object(empty));
    }
    a.set(root, "IBUINibLNEVersionKey", Value::Int(1));
}

impl Builder<'_, '_, '_> {
    /// Compiles a view element and its subviews. Constraints are compiled
    /// after the whole hierarchy so they can refer to any view.
    fn view(&mut self, n: Node, _parent: Option<ObjId>) -> Result<ViewOut> {
        let tag = n.tag_name().name();
        let class = match tag {
            "view" => "UIView",
            "imageView" => "UIImageView",
            "label" => "UILabel",
            other => {
                return Err(unsupported(
                    format!("view {other}"),
                    format!("<{other}> views are not supported by banane yet"),
                ))
            }
        };
        if n.attribute("customClass").is_some() {
            return Err(unsupported(
                "custom view class",
                "views with a custom class are not supported by banane yet",
            ));
        }
        let id = self.a.add(class);
        if let Some(i) = n.attribute("id") {
            self.ids.insert(i.to_string(), id);
        }
        let mut objects = vec![id];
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
        if yes(n, "opaque") != Some(false) {
            self.a.set(id, "UIOpaque", Value::Bool(true));
        }
        if yes(n, "userInteractionEnabled") == Some(false) {
            self.a
                .set(id, "UIUserInteractionDisabled", Value::Bool(true));
        }
        if yes(n, "hidden") == Some(true) {
            self.a.set(id, "UIHidden", Value::Bool(true));
        }
        if let Some(alpha) = num(n, "alpha") {
            self.a.set(id, "UIAlpha", Value::Double(alpha));
        }
        if yes(n, "autoresizesSubviews") != Some(false) {
            self.a.set(id, "UIAutoresizeSubviews", Value::Bool(true));
        }
        self.a
            .set(id, "UIAutoresizingMask", Value::Int(autoresizing(n)));
        if let Some(m) = n.attribute("contentMode") {
            let m = content_mode(m)?;
            if m != 0 {
                self.a.set(id, "UIContentMode", Value::Int(m));
            }
        }
        if yes(n, "clipsSubviews") == Some(true) {
            self.a.set(id, "UIClipsToBounds", Value::Bool(true));
        }
        if yes(n, "translatesAutoresizingMaskIntoConstraints") == Some(false) {
            self.a.set(
                id,
                "UIViewDoesNotTranslateAutoresizingMaskIntoConstraints",
                Value::Bool(true),
            );
        }
        let hh = n.attribute("horizontalHuggingPriority").unwrap_or("250");
        let vh = n.attribute("verticalHuggingPriority").unwrap_or("250");
        if hh != "250" || vh != "250" {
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
        let safe_area = keyed(n, "viewLayoutGuide", "safeArea").and_then(|g| g.attribute("id"));
        let mut guide: Option<ObjId> = None;
        if let Some(cs) = child(n, "constraints") {
            for c in cs.children().filter(|c| c.has_tag_name("constraint")) {
                let mut item = |name: Option<&str>, b: &mut Builder| -> Result<ObjId> {
                    let name = match name {
                        None => return Ok(id),
                        Some(x) => x,
                    };
                    if Some(name) == safe_area {
                        if guide.is_none() {
                            guide = Some(b.safe_area_guide(id));
                        }
                        return Ok(guide.unwrap());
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
            let arr = self.a.array("NSMutableArray", &constraint_ids);
            self.a
                .set(id, "UIViewAutolayoutConstraints", Value::Object(arr));
        }
        if let Some(g) = guide {
            let arr = self.a.array("NSMutableArray", &[g]);
            self.a.set(id, "UIViewLayoutGuides", Value::Object(arr));
        }
        if yes(n, "insetsLayoutMarginsFromSafeArea") == Some(false) {
            self.a
                .set(id, "UIViewInsetsLayoutMarginsFromSafeArea", Value::Int(0));
        }
        self.a
            .set(id, "UIViewSemanticContentAttribute", Value::Int(0));
        self.a
            .set(id, "UIViewLargeContentStoredProperties", Value::Nil);

        match tag {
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
                if let Some(f) = keyed(n, "fontDescription", "fontDescription") {
                    let f = self.font(f)?;
                    self.a.set(id, "UIFont", Value::Object(f));
                }
                if let Some(c) = keyed(n, "color", "textColor") {
                    let c = self.color(c)?;
                    self.a.set(id, "UITextColor", Value::Object(c));
                }
                self.a.set(id, "UIShadowOffset", geometry(&[0.0, -1.0]));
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
                if align != 0 {
                    self.a.set(id, "UITextAlignment", Value::Int(align));
                }
                self.a.set(
                    id,
                    "UIDisableUpdateTextColorOnTraitCollectionChange",
                    Value::Bool(true),
                );
            }
            _ => {}
        }

        // IB keeps the safe area guide in the objects list even when nothing
        // uses it.
        if safe_area.is_some() {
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
            objects.push(g);
        }
        objects.extend(constraint_ids);
        for s in sub_out {
            objects.extend(s.objects);
        }
        Ok(ViewOut { id, objects })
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
    fn reports_unsupported_views() {
        let xml = STORYBOARD
            .replace("<label ", "<button ")
            .replace("</label>", "</button>");
        let e = compile(&xml, "App").err().unwrap();
        assert_eq!(as_unsupported(&e).unwrap().0, "view button");
    }
}
