//! Reads Interface Builder 3 xibs: the keyed archive format
//! (`<archive type="com.apple.InterfaceBuilder3.CocoaTouch.XIB">`) that
//! Xcode 3 wrote for iPhone OS 2 and 3 apps, before Xcode 4's document
//! format. Current Xcode no longer opens them; banane translates one into
//! the document format (`<document ...>`) and compiles that, so old apps
//! build as they are.
//!
//! The archive is a tree of `<object class="IB...">` elements with keyed
//! children (`NSFrame`, `NSvFlags`, `IBUIText`, ...), `<reference ref=..>`
//! back-references, and an object table that holds the connections and the
//! File's Owner's custom class. Each view becomes the document element it
//! would be today, with the same frame, autoresizing mask, flags, fonts,
//! colours, tag, outlets and actions; there is no Auto Layout.

use crate::ibtool::unsupported_error as unsupported;
use anyhow::{anyhow, bail, Context, Result};
use roxmltree::{Document, Node};
use std::collections::HashMap;
use std::fmt::Write;

/// True if `xml` is an Interface Builder 3 archive.
pub fn is_legacy(xml: &str) -> bool {
    let head = &xml[..xml.len().min(400)];
    head.contains("<archive") && head.contains("InterfaceBuilder3.CocoaTouch.XIB")
}

/// The document-format xib equivalent to an Interface Builder 3 archive.
pub fn to_document(xml: &str) -> Result<String> {
    let doc = Document::parse(xml).context("parsing xib XML")?;
    let root = doc.root_element();
    if root.tag_name().name() != "archive" {
        bail!("not an Interface Builder 3 archive");
    }
    let data = root
        .children()
        .find(|n| n.has_tag_name("data"))
        .context("archive without data")?;
    let mut ids = HashMap::new();
    for n in root.descendants().filter(Node::is_element) {
        if let Some(id) = n.attribute("id") {
            ids.insert(id.to_string(), n);
        }
    }
    let mut c = Converter {
        ids,
        record_id: HashMap::new(),
        custom: HashMap::new(),
        connections: HashMap::new(),
    };
    c.read_records(data)?;
    c.read_connections(data)?;

    let mut out = Vec::new();
    let roots = c
        .key(data, "IBDocument.RootObjects")
        .context("archive without root objects")?;
    for o in c.items(roots) {
        if o.attribute("class") == Some("IBProxyObject") {
            match c.string(o, "IBProxiedObjectIdentifier").as_deref() {
                Some("IBFilesOwner") => {
                    let cls = c.custom_class(o).unwrap_or_else(|| "NSObject".into());
                    let head = format!(
                        "<placeholder placeholderIdentifier=\"IBFilesOwner\" id=\"-1\" userLabel=\"File's Owner\" customClass=\"{}\"",
                        esc(&cls)
                    );
                    match c.connections.get(&node_id(o)) {
                        Some(conns) => {
                            out.push(format!("{head}>"));
                            out.push("<connections>".into());
                            out.extend(conns.iter().cloned());
                            out.push("</connections>".into());
                            out.push("</placeholder>".into());
                        }
                        None => out.push(format!("{head}/>")),
                    }
                }
                Some("IBFirstResponder") => out.push(
                    "<placeholder placeholderIdentifier=\"IBFirstResponder\" id=\"-2\" customClass=\"UIResponder\"/>"
                        .into(),
                ),
                other => {
                    return Err(unsupported(
                        "legacy xib proxy",
                        format!("Interface Builder 3 proxy {other:?}"),
                    ))
                }
            }
        } else {
            c.top_object(o, &mut out)?;
        }
    }
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<document type=\"com.apple.InterfaceBuilder3.CocoaTouch.XIB\" version=\"3.0\" targetRuntime=\"iOS.CocoaTouch\" propertyAccessControl=\"none\">\n<objects>\n",
    );
    for l in out {
        s.push_str(&l);
        s.push('\n');
    }
    s.push_str("</objects>\n</document>\n");
    Ok(s)
}

struct Converter<'a, 'i> {
    ids: HashMap<String, Node<'a, 'i>>,
    /// The object table's ID for each archive object, keyed by its `id`.
    record_id: HashMap<String, i64>,
    /// Custom classes, keyed by object table ID.
    custom: HashMap<String, String>,
    /// The `<outlet>` and `<action>` elements each object's
    /// `<connections>` holds, keyed by its archive `id`.
    connections: HashMap<String, Vec<String>>,
}

fn node_id(n: Node) -> String {
    n.attribute("id").unwrap_or("").to_string()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// IB's XML coder writes base64 without padding, sometimes with a stray
/// last digit.
fn base64(s: &str) -> Vec<u8> {
    let mut s: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if s.len() % 4 == 1 {
        s.pop();
    }
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s {
        let Some(v) = val(c) else { break };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// `0.5` as `0.5`, `1.0` as `1`.
fn num(x: f64) -> String {
    if x == x.trunc() && x.abs() < 1e15 {
        format!("{}", x as i64)
    } else {
        format!("{x}")
    }
}

fn numbers(s: &str) -> Vec<f64> {
    s.split(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
        .filter_map(|t| t.parse().ok())
        .collect()
}

const CONTENT_MODES: [&str; 13] = [
    "scaleToFill",
    "scaleAspectFit",
    "scaleAspectFill",
    "redraw",
    "center",
    "top",
    "bottom",
    "left",
    "right",
    "topLeft",
    "topRight",
    "bottomLeft",
    "bottomRight",
];
const ALIGN: [&str; 5] = ["left", "center", "right", "justified", "natural"];
const LINE_BREAK: [&str; 6] = [
    "wordWrap",
    "characterWrap",
    "clip",
    "headTruncation",
    "tailTruncation",
    "middleTruncation",
];
const BASELINE: [&str; 3] = ["alignBaselines", "alignCenters", "none"];
const H_ALIGN: [&str; 4] = ["center", "left", "right", "fill"];
const V_ALIGN: [&str; 4] = ["center", "top", "bottom", "fill"];
const BUTTON_TYPES: [&str; 6] = [
    "custom",
    "roundedRect",
    "detailDisclosure",
    "infoLight",
    "infoDark",
    "contactAdd",
];
const BORDER: [&str; 4] = ["none", "line", "bezel", "roundedRect"];
const KEYBOARD: [&str; 8] = [
    "default",
    "alphabet",
    "numbersAndPunctuation",
    "URL",
    "numberPad",
    "phonePad",
    "namePhonePad",
    "emailAddress",
];
const RETURN_KEY: [&str; 11] = [
    "default",
    "go",
    "google",
    "join",
    "next",
    "route",
    "search",
    "send",
    "yahoo",
    "done",
    "emergencyCall",
];
const AUTOCAP: [&str; 4] = ["none", "words", "sentences", "allCharacters"];
const AUTOCORRECT: [&str; 3] = ["default", "no", "yes"];
const ACTIVITY: [&str; 3] = ["whiteLarge", "white", "gray"];
const CELL_SELECTION: [&str; 3] = ["none", "blue", "gray"];
const BAR_STYLE: [&str; 3] = ["default", "black", "blackTranslucent"];
const ITEM_STYLE: [&str; 3] = ["plain", "bordered", "done"];
/// `UIBarButtonSystemItem`, by its name in the document format.
const SYSTEM_ITEM: [&str; 25] = [
    "done",
    "cancel",
    "edit",
    "save",
    "add",
    "flexibleSpace",
    "fixedSpace",
    "compose",
    "reply",
    "action",
    "organize",
    "bookmarks",
    "search",
    "refresh",
    "stop",
    "camera",
    "trash",
    "play",
    "pause",
    "rewind",
    "fastForward",
    "undo",
    "redo",
    "pageCurl",
    "close",
];
/// `UITabBarSystemItem`, by its name in the document format.
const TAB_SYSTEM_ITEM: [&str; 12] = [
    "more",
    "favorites",
    "featured",
    "topRated",
    "recents",
    "contacts",
    "history",
    "bookmarks",
    "search",
    "downloads",
    "mostRecent",
    "mostViewed",
];
const CLEAR_BUTTON: [&str; 4] = ["never", "whileEditing", "unlessEditing", "always"];

fn pick(table: &[&'static str], i: i64, what: &str) -> Result<&'static str> {
    usize::try_from(i)
        .ok()
        .and_then(|i| table.get(i).copied())
        .ok_or_else(|| anyhow!("{what} {i} is out of range"))
}

/// The UIControlEvents bit an IB 3 event type (its bit's index plus one)
/// stands for, by its name in the document format.
fn event_name(t: i64) -> Option<&'static str> {
    Some(match t {
        1 => "touchDown",
        2 => "touchDownRepeat",
        3 => "touchDragInside",
        4 => "touchDragOutside",
        5 => "touchDragEnter",
        6 => "touchDragExit",
        7 => "touchUpInside",
        8 => "touchUpOutside",
        9 => "touchCancel",
        13 => "valueChanged",
        17 => "editingDidBegin",
        18 => "editingChanged",
        19 => "editingDidEnd",
        20 => "editingDidEndOnExit",
        _ => return None,
    })
}

impl<'a, 'i> Converter<'a, 'i> {
    /// Follows `<reference ref=...>` to the object it names.
    fn deref(&self, n: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
        let mut n = n;
        for _ in 0..16 {
            if n.has_tag_name("reference") {
                n = *self.ids.get(n.attribute("ref")?)?;
            } else {
                return Some(n);
            }
        }
        None
    }

    fn key(&self, o: Node<'a, 'i>, k: &str) -> Option<Node<'a, 'i>> {
        o.children()
            .filter(Node::is_element)
            .find(|c| c.attribute("key") == Some(k))
            .and_then(|c| self.deref(c))
    }

    /// The elements of an `NSArray` or `NSMutableArray` object.
    fn items(&self, o: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
        o.children()
            .filter(|c| {
                c.is_element()
                    && c.attribute("key") != Some("EncodedWithXMLCoder")
                    && !c.has_tag_name("bool")
            })
            .filter_map(|c| self.deref(c))
            .collect()
    }

    fn bool(&self, o: Node, k: &str) -> Option<bool> {
        self.key(o, k)
            .filter(|c| c.has_tag_name("bool"))
            .map(|c| c.text() == Some("YES"))
    }

    fn int(&self, o: Node, k: &str) -> Option<i64> {
        self.key(o, k)
            .filter(|c| c.has_tag_name("int") || c.has_tag_name("integer"))
            .and_then(|c| c.text()?.trim().parse().ok())
    }

    fn float(&self, o: Node, k: &str) -> Option<f64> {
        self.key(o, k)
            .filter(|c| matches!(c.tag_name().name(), "float" | "double" | "real" | "int"))
            .and_then(|c| c.text()?.trim().parse().ok())
    }

    fn string(&self, o: Node, k: &str) -> Option<String> {
        let c = self.key(o, k).filter(|c| c.has_tag_name("string"))?;
        let t = c.text().unwrap_or("");
        Some(if c.attribute("type") == Some("base64-UTF8") {
            String::from_utf8_lossy(&base64(t)).into_owned()
        } else {
            t.to_string()
        })
    }

    fn read_records(&mut self, data: Node<'a, 'i>) -> Result<()> {
        let objects = self
            .key(data, "IBDocument.Objects")
            .context("archive without an object table")?;
        if let Some(records) = self
            .key(objects, "objectRecords")
            .and_then(|r| self.key(r, "orderedObjects"))
        {
            for rec in self.items(records) {
                if let (Some(obj), Some(id)) = (self.key(rec, "object"), self.int(rec, "objectID"))
                {
                    if let Some(a) = obj.attribute("id") {
                        self.record_id.insert(a.to_string(), id);
                    }
                }
            }
        }
        if let Some(props) = self.key(objects, "flattenedProperties") {
            let keys = self
                .key(props, "dict.sortedKeys")
                .map(|k| self.items(k))
                .unwrap_or_default();
            let values = self
                .key(props, "dict.values")
                .map(|v| self.items(v))
                .unwrap_or_default();
            for (k, v) in keys.iter().zip(values.iter()) {
                if let (Some(k), true) = (k.text(), v.has_tag_name("string")) {
                    if let Some(id) = k.strip_suffix(".CustomClassName") {
                        self.custom
                            .insert(id.to_string(), v.text().unwrap_or("").to_string());
                    }
                }
            }
        }
        Ok(())
    }

    fn custom_class(&self, o: Node) -> Option<String> {
        let rid = self.record_id.get(o.attribute("id")?)?;
        self.custom.get(&rid.to_string()).cloned()
    }

    /// The document-format id: the object table ID, or the placeholders'
    /// own.
    fn new_id(&self, o: Node) -> String {
        if o.attribute("class") == Some("IBProxyObject") {
            match self.string(o, "IBProxiedObjectIdentifier").as_deref() {
                Some("IBFilesOwner") => return "-1".into(),
                Some("IBFirstResponder") => return "-2".into(),
                _ => {}
            }
        }
        let id = o.attribute("id").unwrap_or("");
        match self.record_id.get(id) {
            Some(r) => format!("ib3-{r}"),
            None => format!("ib3-{id}"),
        }
    }

    fn read_connections(&mut self, data: Node<'a, 'i>) -> Result<()> {
        let Some(records) = self
            .key(data, "IBDocument.Objects")
            .and_then(|o| self.key(o, "connectionRecords"))
        else {
            return Ok(());
        };
        for (n, rec) in self.items(records).into_iter().enumerate() {
            let c = self
                .key(rec, "connection")
                .context("connection record without a connection")?;
            let (Some(s), Some(d)) = (self.key(c, "source"), self.key(c, "destination")) else {
                continue;
            };
            let label = self.string(c, "label").unwrap_or_default();
            let id = format!("ib3-c{}", n + 1);
            let xml = match c.attribute("class") {
                Some("IBCocoaTouchOutletConnection") => format!(
                    "<outlet property=\"{}\" destination=\"{}\" id=\"{id}\"/>",
                    esc(&label),
                    self.new_id(d)
                ),
                // A bar button item sends its action without an event.
                Some("IBCocoaTouchEventConnection")
                    if s.attribute("class") == Some("IBUIBarButtonItem") =>
                {
                    format!(
                        "<action selector=\"{}\" destination=\"{}\" id=\"{id}\"/>",
                        esc(&label),
                        self.new_id(d)
                    )
                }
                Some("IBCocoaTouchEventConnection") => {
                    let t = self.int(c, "IBEventType").unwrap_or(7);
                    let ev = event_name(t).ok_or_else(|| {
                        unsupported(
                            "legacy xib event type",
                            format!("Interface Builder 3 event type {t}"),
                        )
                    })?;
                    format!(
                        "<action selector=\"{}\" destination=\"{}\" eventType=\"{ev}\" id=\"{id}\"/>",
                        esc(&label),
                        self.new_id(d)
                    )
                }
                other => {
                    return Err(unsupported(
                        "legacy xib connection",
                        format!("Interface Builder 3 connection {other:?}"),
                    ))
                }
            };
            self.connections.entry(node_id(s)).or_default().push(xml);
        }
        Ok(())
    }

    fn color(&self, c: Option<Node>, key: &str) -> Result<Option<String>> {
        let Some(c) = c.filter(|c| !c.has_tag_name("nil")) else {
            return Ok(None);
        };
        let components = |k: &str| -> Vec<f64> {
            let raw = self
                .key(c, k)
                .and_then(|b| b.text())
                .map(base64)
                .unwrap_or_default();
            let text: Vec<u8> = raw.into_iter().take_while(|&b| b != 0).collect();
            numbers(&String::from_utf8_lossy(&text))
        };
        Ok(Some(match self.int(c, "NSColorSpace") {
            Some(space @ (1 | 2)) => {
                let p = components("NSRGB");
                if p.len() < 3 {
                    bail!("colour without three components");
                }
                format!(
                    "<color key=\"{key}\" red=\"{}\" green=\"{}\" blue=\"{}\" alpha=\"{}\" colorSpace=\"{}\"/>",
                    num(p[0]),
                    num(p[1]),
                    num(p[2]),
                    num(p.get(3).copied().unwrap_or(1.0)),
                    if space == 1 { "calibratedRGB" } else { "deviceRGB" }
                )
            }
            Some(space @ (3 | 4)) => {
                let p = components("NSWhite");
                format!(
                    "<color key=\"{key}\" white=\"{}\" alpha=\"{}\" colorSpace=\"{}\"/>",
                    num(p.first().copied().unwrap_or(0.0)),
                    num(p.get(1).copied().unwrap_or(1.0)),
                    if space == 3 {
                        "calibratedWhite"
                    } else {
                        "deviceWhite"
                    }
                )
            }
            Some(6) => {
                // A catalog colour, with the colour it stands for.
                if self.string(c, "NSColorName").as_deref() == Some("clearColor") {
                    format!("<color key=\"{key}\" white=\"0.0\" alpha=\"0.0\" colorSpace=\"calibratedWhite\"/>")
                } else {
                    return self.color(self.key(c, "NSColor"), key);
                }
            }
            other => {
                return Err(unsupported(
                    "legacy xib colour space",
                    format!("Interface Builder 3 colour space {other:?}"),
                ))
            }
        }))
    }

    fn font(&self, f: Option<Node>) -> Option<String> {
        let f = f?;
        let name = self.string(f, "NSName")?;
        let size = num(self.float(f, "NSSize").unwrap_or(17.0));
        let base = name.split('-').next().unwrap_or(&name);
        let family = match base {
            "TimesNewRomanPS" => "Times New Roman",
            "CourierNewPS" => "Courier New",
            "AmericanTypewriter" => "American Typewriter",
            "MarkerFelt" => "Marker Felt",
            "ArialMT" | "Arial" => "Arial",
            "TrebuchetMS" => "Trebuchet MS",
            other => other,
        };
        Some(format!(
            "<fontDescription key=\"fontDescription\" name=\"{}\" family=\"{}\" pointSize=\"{size}\"/>",
            esc(&name),
            esc(family)
        ))
    }

    fn frame(&self, o: Node) -> String {
        let (x, y, w, h) = if let Some(f) = self.string(o, "NSFrame") {
            let v = numbers(&f);
            (
                v.first().copied().unwrap_or(0.0),
                v.get(1).copied().unwrap_or(0.0),
                v.get(2).copied().unwrap_or(0.0),
                v.get(3).copied().unwrap_or(0.0),
            )
        } else {
            let v = numbers(&self.string(o, "NSFrameSize").unwrap_or_default());
            (
                0.0,
                0.0,
                v.first().copied().unwrap_or(0.0),
                v.get(1).copied().unwrap_or(0.0),
            )
        };
        format!(
            "<rect key=\"frame\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/>",
            num(x),
            num(y),
            num(w),
            num(h)
        )
    }

    /// A root object: a view or window, or one of the objects an iPhone
    /// OS 3 MainWindow.xib holds beside them.
    fn top_object(&self, o: Node<'a, 'i>, out: &mut Vec<String>) -> Result<()> {
        match o.attribute("class").unwrap_or("") {
            "IBUICustomObject" => {
                let mut head = String::from("<customObject");
                write!(head, " id=\"{}\"", self.new_id(o))?;
                if let Some(c) = self.custom_class(o) {
                    write!(head, " customClass=\"{}\"", esc(&c))?;
                }
                self.close(head, "customObject", o, Vec::new(), out);
                Ok(())
            }
            "IBUIViewController" => self.view_controller(o, out),
            "IBUINavigationController" => self.navigation_controller(o, out),
            "IBUITabBarController" => self.tab_bar_controller(o, out),
            _ => self.view(o, out),
        }
    }

    /// Writes `head` as an element with `body` and the object's
    /// connections, or as an empty element.
    fn close(&self, head: String, tag: &str, o: Node, body: Vec<String>, out: &mut Vec<String>) {
        let conns = self.connections.get(&node_id(o));
        if body.is_empty() && conns.is_none() {
            out.push(format!("{head}/>"));
            return;
        }
        out.push(format!("{head}>"));
        out.extend(body);
        if let Some(conns) = conns {
            out.push("<connections>".into());
            out.extend(conns.iter().cloned());
            out.push("</connections>".into());
        }
        out.push(format!("</{tag}>"));
    }

    /// A navigation bar's or view controller's `IBUINavigationItem`.
    fn navigation_item(
        &self,
        o: Node<'a, 'i>,
        key: Option<&str>,
        out: &mut Vec<String>,
    ) -> Result<()> {
        if o.attribute("class") != Some("IBUINavigationItem") {
            return Err(unsupported(
                "legacy xib navigation item",
                format!(
                    "Interface Builder 3 navigation item {}",
                    o.attribute("class").unwrap_or("")
                ),
            ));
        }
        if self.key(o, "IBUIBackBarButtonItem").is_some() || self.key(o, "IBUITitleView").is_some()
        {
            return Err(unsupported(
                "legacy xib navigation item detail",
                "Interface Builder 3 navigation items with a back item or title view",
            ));
        }
        let mut head = String::from("<navigationItem");
        if let Some(k) = key {
            write!(head, " key=\"{k}\"")?;
        }
        if let Some(t) = self.string(o, "IBUITitle") {
            write!(head, " title=\"{}\"", esc(&t))?;
        }
        if let Some(p) = self.string(o, "IBUIPrompt") {
            write!(head, " prompt=\"{}\"", esc(&p))?;
        }
        write!(head, " id=\"{}\"", self.new_id(o))?;
        let mut body = Vec::new();
        for (k, doc) in [
            ("IBUILeftBarButtonItem", "leftBarButtonItem"),
            ("IBUIRightBarButtonItem", "rightBarButtonItem"),
        ] {
            if let Some(item) = self.key(o, k) {
                self.bar_button_item(item, Some(doc), &mut body)?;
            }
        }
        self.close(head, "navigationItem", o, body, out);
        Ok(())
    }

    /// A view controller's `IBUITabBarItem`.
    fn tab_bar_item(&self, o: Node<'a, 'i>, out: &mut Vec<String>) -> Result<()> {
        let mut head = String::from("<tabBarItem key=\"tabBarItem\"");
        match self.int(o, "IBUISystemItemIdentifier") {
            Some(i) => {
                let name = pick(&TAB_SYSTEM_ITEM, i, "tab bar system item")?;
                write!(head, " systemItem=\"{name}\"")?;
            }
            None => {
                if let Some(t) = self.string(o, "IBUITitle") {
                    write!(head, " title=\"{}\"", esc(&t))?;
                }
                if let Some(name) = self
                    .key(o, "IBUIImage")
                    .and_then(|i| self.string(i, "NSResourceName"))
                {
                    write!(head, " image=\"{}\"", esc(&name))?;
                }
            }
        }
        if let Some(t) = self.int(o, "IBUITag").filter(|&t| t != 0) {
            write!(head, " tag=\"{t}\"")?;
        }
        if self.bool(o, "IBUIEnabled") == Some(false) {
            head.push_str(" enabled=\"NO\"");
        }
        if self.string(o, "IBUIBadgeValue").is_some() {
            return Err(unsupported(
                "legacy xib tab bar item badge",
                "Interface Builder 3 tab bar items with a badge",
            ));
        }
        write!(head, " id=\"{}\"", self.new_id(o))?;
        out.push(format!("{head}/>"));
        Ok(())
    }

    /// An `IBUIViewController`: its view, or the nib it loads it from, and
    /// its navigation and tab bar items. Its title is left out; the
    /// document format has none for a view controller in a xib.
    fn view_controller(&self, o: Node<'a, 'i>, out: &mut Vec<String>) -> Result<()> {
        if o.attribute("class") != Some("IBUIViewController") {
            return Err(unsupported(
                format!(
                    "legacy xib controller {}",
                    o.attribute("class").unwrap_or("")
                ),
                format!(
                    "Interface Builder 3 child controller {}",
                    o.attribute("class").unwrap_or("")
                ),
            ));
        }
        if self
            .key(o, "IBUIToolbarItems")
            .is_some_and(|t| !self.items(t).is_empty())
        {
            return Err(unsupported(
                "legacy xib view controller toolbar items",
                "Interface Builder 3 view controllers with toolbar items",
            ));
        }
        let mut head = String::from("<viewController");
        if let Some(n) = self.string(o, "IBUINibName") {
            write!(head, " nibName=\"{}\"", esc(&n))?;
        }
        write!(head, " id=\"{}\"", self.new_id(o))?;
        if let Some(c) = self.custom_class(o) {
            write!(head, " customClass=\"{}\"", esc(&c))?;
        }
        let mut body = Vec::new();
        if let Some(v) = self.key(o, "IBUIView") {
            self.view_as(v, &mut body, Some("view"))?;
        }
        if let Some(ni) = self.key(o, "IBUINavigationItem") {
            self.navigation_item(ni, Some("navigationItem"), &mut body)?;
        }
        if let Some(t) = self.key(o, "IBUITabBarItem") {
            self.tab_bar_item(t, &mut body)?;
        }
        self.close(head, "viewController", o, body, out);
        Ok(())
    }

    fn child_controllers(&self, o: Node<'a, 'i>, body: &mut Vec<String>) -> Result<()> {
        let vcs = self
            .key(o, "IBUIViewControllers")
            .map(|v| self.items(v))
            .unwrap_or_default();
        body.push("<viewControllers>".into());
        for vc in vcs {
            self.view_controller(vc, body)?;
        }
        body.push("</viewControllers>".into());
        Ok(())
    }

    /// An `IBUINavigationController` (C04's IB Converter walkthrough).
    /// Its bar gets the frame IB gives it today, below the status bar.
    fn navigation_controller(&self, o: Node<'a, 'i>, out: &mut Vec<String>) -> Result<()> {
        let bar = self
            .key(o, "IBUINavigationBar")
            .context("navigation controller without a bar")?;
        let mut head = String::from("<navigationController");
        write!(head, " id=\"{}\"", self.new_id(o))?;
        if let Some(c) = self.custom_class(o) {
            write!(head, " customClass=\"{}\"", esc(&c))?;
        }
        let mut body = Vec::new();
        let mut b =
            String::from("<navigationBar key=\"navigationBar\" contentMode=\"scaleToFill\"");
        let style = self.int(bar, "IBUIBarStyle").unwrap_or(0);
        if style != 0 {
            write!(b, " barStyle=\"{}\"", pick(&BAR_STYLE, style, "bar style")?)?;
        }
        write!(b, " id=\"{}\">", self.new_id(bar))?;
        body.push(b);
        body.push("<rect key=\"frame\" x=\"0.0\" y=\"20\" width=\"320\" height=\"44\"/>".into());
        body.push("<autoresizingMask key=\"autoresizingMask\"/>".into());
        if let Some(c) = self.color(self.key(bar, "IBUITintColor"), "tintColor")? {
            body.push(c);
        }
        body.push("</navigationBar>".into());
        self.child_controllers(o, &mut body)?;
        self.close(head, "navigationController", o, body, out);
        Ok(())
    }

    /// An `IBUITabBarController` (C05's IB Tab Bar). Its bar gets the
    /// frame IB gives it today, at the bottom of the screen.
    fn tab_bar_controller(&self, o: Node<'a, 'i>, out: &mut Vec<String>) -> Result<()> {
        let bar = self
            .key(o, "IBUITabBar")
            .context("tab bar controller without a bar")?;
        let mut head = String::from("<tabBarController");
        write!(head, " id=\"{}\"", self.new_id(o))?;
        if let Some(c) = self.custom_class(o) {
            write!(head, " customClass=\"{}\"", esc(&c))?;
        }
        let mut body = Vec::new();
        body.push(format!(
            "<tabBar key=\"tabBar\" contentMode=\"scaleToFill\" id=\"{}\">",
            self.new_id(bar)
        ));
        body.push("<rect key=\"frame\" x=\"0.0\" y=\"431\" width=\"320\" height=\"49\"/>".into());
        body.push(
            "<autoresizingMask key=\"autoresizingMask\" widthSizable=\"YES\" flexibleMinY=\"YES\"/>"
                .into(),
        );
        if let Some(c) = self.color(self.key(bar, "IBUIBackgroundColor"), "backgroundColor")? {
            body.push(c);
        }
        body.push("</tabBar>".into());
        self.child_controllers(o, &mut body)?;
        self.close(head, "tabBarController", o, body, out);
        Ok(())
    }

    fn traits(&self, o: Node) -> Result<String> {
        let mut s = String::from("<textInputTraits key=\"textInputTraits\"");
        if let Some(t) = self.key(o, "IBUITextInputTraits") {
            let fields: [(&str, &str, &[&'static str]); 4] = [
                (
                    "IBUIAutocapitalizationType",
                    "autocapitalizationType",
                    &AUTOCAP,
                ),
                ("IBUIAutocorrectionType", "autocorrectionType", &AUTOCORRECT),
                ("IBUIKeyboardType", "keyboardType", &KEYBOARD),
                ("IBUIReturnKeyType", "returnKeyType", &RETURN_KEY),
            ];
            for (k, attr, table) in fields {
                if let Some(v) = self.int(t, k) {
                    write!(s, " {attr}=\"{}\"", pick(table, v, attr)?)?;
                }
            }
            if self.bool(t, "IBUISecureTextEntry") == Some(true) {
                s.push_str(" secureTextEntry=\"YES\"");
            }
        }
        s.push_str("/>");
        Ok(s)
    }

    /// A toolbar's `IBUIBarButtonItem`: a system item, or a title or image
    /// with a style.
    fn bar_button_item(
        &self,
        o: Node<'a, 'i>,
        key: Option<&str>,
        out: &mut Vec<String>,
    ) -> Result<()> {
        if o.attribute("class") != Some("IBUIBarButtonItem") {
            return Err(unsupported(
                "legacy xib toolbar item",
                format!(
                    "Interface Builder 3 toolbar item {}",
                    o.attribute("class").unwrap_or("")
                ),
            ));
        }
        let mut a: Vec<(&str, String)> = Vec::new();
        if let Some(k) = key {
            a.push(("key", k.into()));
        }
        if let Some(c) = self.custom_class(o) {
            a.push(("customClass", c));
        }
        if self.bool(o, "IBUIEnabled") == Some(false) {
            a.push(("enabled", "NO".into()));
        }
        if let Some(w) = self.float(o, "IBUIWidth").filter(|&w| w != 0.0) {
            a.push(("width", num(w)));
        }
        if let Some(t) = self.int(o, "IBUITag").filter(|&t| t != 0) {
            a.push(("tag", t.to_string()));
        }
        // IB 3's style 0 is plain (it leaves that out), 1 bordered and 2
        // done; the document format's default is bordered.
        let style = self.int(o, "IBUIStyle").unwrap_or(0);
        if style != 1 {
            a.push((
                "style",
                pick(&ITEM_STYLE, style, "bar button item style")?.into(),
            ));
        }
        match self.int(o, "IBUISystemItemIdentifier") {
            Some(i) => a.push(("systemItem", pick(&SYSTEM_ITEM, i, "system item")?.into())),
            None => {
                if let Some(t) = self.string(o, "IBUITitle") {
                    a.push(("title", t));
                }
                if let Some(name) = self
                    .key(o, "IBUIImage")
                    .and_then(|i| self.string(i, "NSResourceName"))
                {
                    a.push(("image", name));
                }
            }
        }
        a.push(("id", self.new_id(o)));
        let mut head = String::from("<barButtonItem");
        for (k, v) in &a {
            write!(head, " {k}=\"{}\"", esc(v))?;
        }
        match self.connections.get(&node_id(o)) {
            Some(conns) => {
                out.push(format!("{head}>"));
                out.push("<connections>".into());
                out.extend(conns.iter().cloned());
                out.push("</connections>".into());
                out.push("</barButtonItem>".into());
            }
            None => out.push(format!("{head}/>")),
        }
        Ok(())
    }

    fn view(&self, o: Node<'a, 'i>, out: &mut Vec<String>) -> Result<()> {
        self.view_as(o, out, None)
    }

    /// A view with an optional `key`: a table view cell's `contentView`
    /// becomes its content view element, a view controller's `view` stays a
    /// view.
    fn view_as(&self, o: Node<'a, 'i>, out: &mut Vec<String>, content: Option<&str>) -> Result<()> {
        let cls = o.attribute("class").unwrap_or("");
        let tag = match cls {
            _ if content == Some("contentView") => "tableViewCellContentView",
            "IBUITableViewCell" => "tableViewCell",
            "IBUIView" => "view",
            "IBUIImageView" => "imageView",
            "IBUILabel" => "label",
            "IBUISwitch" => "switch",
            "IBUIButton" => "button",
            "IBUITextField" => "textField",
            "IBUITextView" => "textView",
            "IBUIActivityIndicatorView" => "activityIndicatorView",
            "IBUIProgressView" => "progressView",
            "IBUIScrollView" => "scrollView",
            "IBUISlider" => "slider",
            "IBUIToolbar" => "toolbar",
            "IBUINavigationBar" => "navigationBar",
            "IBUIPageControl" => "pageControl",
            "IBUIWindow" => "window",
            "IBMKMapView" => "mapView",
            other => {
                return Err(unsupported(
                    format!("legacy xib object {other}"),
                    format!("Interface Builder 3 object {other}"),
                ))
            }
        };
        let flags = self.int(o, "NSvFlags").unwrap_or(0);
        let mut a: Vec<(&str, String)> = Vec::new();
        if let Some(c) = self.custom_class(o) {
            a.push(("customClass", c));
        }
        let flag =
            |a: &mut Vec<(&str, String)>, attr: &'static str, v: Option<bool>, when: bool| {
                if v == Some(when) {
                    a.push((attr, if when { "YES" } else { "NO" }.into()));
                }
            };
        flag(&mut a, "opaque", self.bool(o, "IBUIOpaque"), false);
        flag(
            &mut a,
            "clipsSubviews",
            self.bool(o, "IBUIClipsSubviews"),
            true,
        );
        flag(
            &mut a,
            "multipleTouchEnabled",
            self.bool(o, "IBUIMultipleTouchEnabled"),
            true,
        );
        flag(
            &mut a,
            "userInteractionEnabled",
            self.bool(o, "IBUIUserInteractionEnabled"),
            false,
        );
        if let Some(alpha) = self.float(o, "IBUIAlpha") {
            a.push(("alpha", num(alpha)));
        }
        // NSvFlags: the autoresizing mask in its low six bits, bit 8 for
        // autoresizesSubviews, and the sign bit for hidden.
        if flags & 0x8000_0000 != 0 || flags < 0 {
            a.push(("hidden", "YES".into()));
        }
        if flags & 0x100 == 0 {
            a.push(("autoresizesSubviews", "NO".into()));
        }
        flag(
            &mut a,
            "clearsContextBeforeDrawing",
            self.bool(o, "IBUIClearsContextBeforeDrawing"),
            false,
        );
        a.push((
            "contentMode",
            pick(
                &CONTENT_MODES,
                self.int(o, "IBUIContentMode").unwrap_or(0),
                "content mode",
            )?
            .into(),
        ));
        if let Some(t) = self.int(o, "IBUITag").filter(|&t| t != 0) {
            a.push(("tag", t.to_string()));
        }
        if matches!(
            cls,
            "IBUISwitch" | "IBUIButton" | "IBUITextField" | "IBUISlider" | "IBUIPageControl"
        ) {
            a.push((
                "contentHorizontalAlignment",
                pick(
                    &H_ALIGN,
                    self.int(o, "IBUIContentHorizontalAlignment").unwrap_or(0),
                    "alignment",
                )?
                .into(),
            ));
            a.push((
                "contentVerticalAlignment",
                pick(
                    &V_ALIGN,
                    self.int(o, "IBUIContentVerticalAlignment").unwrap_or(0),
                    "alignment",
                )?
                .into(),
            ));
            flag(&mut a, "enabled", self.bool(o, "IBUIEnabled"), false);
        }
        let mut body: Vec<String> = Vec::new();
        let default_font = |size: u32| {
            format!("<fontDescription key=\"fontDescription\" name=\"Helvetica\" family=\"Helvetica\" pointSize=\"{size}\"/>")
        };
        match cls {
            "IBUIImageView" => {
                if let Some(img) = self.key(o, "IBUIImage") {
                    if let Some(name) = self.string(img, "NSResourceName") {
                        a.push(("image", name));
                    }
                }
            }
            "IBUILabel" => {
                a.push(("text", self.string(o, "IBUIText").unwrap_or_default()));
                a.push((
                    "textAlignment",
                    pick(
                        &ALIGN,
                        self.int(o, "IBUITextAlignment").unwrap_or(0),
                        "alignment",
                    )?
                    .into(),
                ));
                a.push((
                    "lineBreakMode",
                    pick(
                        &LINE_BREAK,
                        self.int(o, "IBUILineBreakMode").unwrap_or(4),
                        "line break mode",
                    )?
                    .into(),
                ));
                a.push((
                    "baselineAdjustment",
                    pick(
                        &BASELINE,
                        self.int(o, "IBUIBaselineAdjustment").unwrap_or(0),
                        "baseline adjustment",
                    )?
                    .into(),
                ));
                if let Some(n) = self.int(o, "IBUINumberOfLines") {
                    a.push(("numberOfLines", n.to_string()));
                }
                let fit = self.bool(o, "IBUIAdjustsFontSizeToFit").unwrap_or(true);
                a.push((
                    "adjustsFontSizeToFit",
                    if fit { "YES" } else { "NO" }.into(),
                ));
                a.push((
                    "minimumFontSize",
                    num(self.float(o, "IBUIMinimumFontSize").unwrap_or(10.0)),
                ));
                body.push(
                    self.font(self.key(o, "IBUIFont"))
                        .unwrap_or_else(|| default_font(17)),
                );
                body.push(
                    self.color(self.key(o, "IBUITextColor"), "textColor")?
                        .unwrap_or_else(|| "<nil key=\"textColor\"/>".into()),
                );
                body.push(
                    self.color(self.key(o, "IBUIHighlightedColor"), "highlightedColor")?
                        .unwrap_or_else(|| "<nil key=\"highlightedColor\"/>".into()),
                );
            }
            "IBUISwitch" => {
                let on = self.bool(o, "IBUIOn").unwrap_or(false);
                a.push(("on", if on { "YES" } else { "NO" }.into()));
            }
            "IBUIButton" => {
                a.push((
                    "buttonType",
                    pick(
                        &BUTTON_TYPES,
                        self.int(o, "IBUIButtonType").unwrap_or(0),
                        "button type",
                    )?
                    .into(),
                ));
                if let Some(f) = self.font(self.key(o, "IBUIFont")) {
                    body.push(f);
                }
                let mut state = String::from("<state key=\"normal\"");
                if let Some(t) = self.string(o, "IBUINormalTitle").filter(|t| !t.is_empty()) {
                    write!(state, " title=\"{}\"", esc(&t))?;
                }
                if let Some(name) = self
                    .key(o, "IBUINormalImage")
                    .and_then(|i| self.string(i, "NSResourceName"))
                {
                    write!(state, " image=\"{}\"", esc(&name))?;
                }
                match self.color(self.key(o, "IBUINormalTitleColor"), "titleColor")? {
                    Some(c) => write!(state, ">{c}</state>")?,
                    None => state.push_str("/>"),
                }
                body.push(state);
                if let Some(t) = self
                    .string(o, "IBUIHighlightedTitle")
                    .filter(|t| !t.is_empty())
                {
                    body.push(format!(
                        "<state key=\"highlighted\" title=\"{}\"/>",
                        esc(&t)
                    ));
                }
            }
            "IBUITextField" => {
                a.push(("text", self.string(o, "IBUIText").unwrap_or_default()));
                if let Some(p) = self.string(o, "IBUIPlaceholder") {
                    a.push(("placeholder", p));
                }
                a.push((
                    "borderStyle",
                    pick(
                        &BORDER,
                        self.int(o, "IBUIBorderStyle").unwrap_or(0),
                        "border style",
                    )?
                    .into(),
                ));
                a.push((
                    "textAlignment",
                    pick(
                        &ALIGN,
                        self.int(o, "IBUITextAlignment").unwrap_or(0),
                        "alignment",
                    )?
                    .into(),
                ));
                a.push((
                    "minimumFontSize",
                    num(self.float(o, "IBUIMinimumFontSize").unwrap_or(17.0)),
                ));
                a.push((
                    "clearButtonMode",
                    pick(
                        &CLEAR_BUTTON,
                        self.int(o, "IBUIClearButtonMode").unwrap_or(0),
                        "clear button mode",
                    )?
                    .into(),
                ));
                body.push(
                    self.font(self.key(o, "IBUIFont"))
                        .unwrap_or_else(|| default_font(12)),
                );
                body.push(
                    self.color(self.key(o, "IBUITextColor"), "textColor")?
                        .unwrap_or_else(|| "<nil key=\"textColor\"/>".into()),
                );
                body.push(self.traits(o)?);
            }
            "IBUITextView" => {
                a.push(("text", self.string(o, "IBUIText").unwrap_or_default()));
                flag(&mut a, "editable", self.bool(o, "IBUIEditable"), false);
                a.push((
                    "textAlignment",
                    pick(
                        &ALIGN,
                        self.int(o, "IBUITextAlignment").unwrap_or(0),
                        "alignment",
                    )?
                    .into(),
                ));
                body.push(
                    self.font(self.key(o, "IBUIFont"))
                        .unwrap_or_else(|| default_font(12)),
                );
                body.push(
                    self.color(self.key(o, "IBUITextColor"), "textColor")?
                        .unwrap_or_else(|| "<nil key=\"textColor\"/>".into()),
                );
                body.push(self.traits(o)?);
            }
            "IBUIActivityIndicatorView" => {
                a.push((
                    "style",
                    pick(
                        &ACTIVITY,
                        self.int(o, "IBUIActivityIndicatorViewStyle").unwrap_or(0),
                        "style",
                    )?
                    .into(),
                ));
                flag(&mut a, "animating", self.bool(o, "IBUIAnimating"), true);
                // Today's xibs write hidesWhenStopped only when it is on,
                // which was IB 3's default.
                if self.bool(o, "IBUIHidesWhenStopped") != Some(false) {
                    a.push(("hidesWhenStopped", "YES".into()));
                }
            }
            "IBUIProgressView" => {
                if self.int(o, "IBUIProgressViewStyle").unwrap_or(0) != 0 {
                    a.push(("progressViewStyle", "bar".into()));
                }
                a.push((
                    "progress",
                    num(self.float(o, "IBUIProgress").unwrap_or(0.5)),
                ));
            }
            "IBUISlider" => {
                // IB 3 leaves out a value of 0, a minimum of 0 and a
                // maximum of 1 (Play Audio's scrubber has none of them).
                a.push(("value", num(self.float(o, "IBUIValue").unwrap_or(0.0))));
                a.push((
                    "minValue",
                    num(self.float(o, "IBUIMinValue").unwrap_or(0.0)),
                ));
                a.push((
                    "maxValue",
                    num(self.float(o, "IBUIMaxValue").unwrap_or(1.0)),
                ));
                flag(&mut a, "continuous", self.bool(o, "IBUIContinuous"), false);
            }
            "IBUIToolbar" => {
                let style = self.int(o, "IBUIBarStyle").unwrap_or(0);
                if style != 0 {
                    a.push(("barStyle", pick(&BAR_STYLE, style, "bar style")?.into()));
                }
                let items = self
                    .key(o, "IBUIItems")
                    .map(|i| self.items(i))
                    .unwrap_or_default();
                if items.is_empty() {
                    body.push("<items/>".into());
                } else {
                    body.push("<items>".into());
                    for item in items {
                        self.bar_button_item(item, None, &mut body)?;
                    }
                    body.push("</items>".into());
                }
            }
            "IBUINavigationBar" => {
                let style = self.int(o, "IBUIBarStyle").unwrap_or(0);
                if style != 0 {
                    a.push(("barStyle", pick(&BAR_STYLE, style, "bar style")?.into()));
                }
                if let Some(c) = self.color(self.key(o, "IBUITintColor"), "tintColor")? {
                    body.push(c);
                }
                let items = self
                    .key(o, "IBUIItems")
                    .map(|i| self.items(i))
                    .unwrap_or_default();
                if !items.is_empty() {
                    body.push("<items>".into());
                    for item in items {
                        self.navigation_item(item, None, &mut body)?;
                    }
                    body.push("</items>".into());
                }
            }
            "IBUIPageControl" => {
                a.push((
                    "numberOfPages",
                    self.int(o, "IBUINumberOfPages").unwrap_or(0).to_string(),
                ));
                if let Some(p) = self.int(o, "IBUICurrentPage").filter(|&p| p != 0) {
                    a.push(("currentPage", p.to_string()));
                }
                flag(
                    &mut a,
                    "hidesForSinglePage",
                    self.bool(o, "IBUIHidesForSinglePage"),
                    true,
                );
                flag(
                    &mut a,
                    "defersCurrentPageDisplay",
                    self.bool(o, "IBUIDefersCurrentPageDisplay"),
                    true,
                );
            }
            "IBMKMapView" => {
                // The cookbook's map views keep IB's defaults (a standard,
                // scrollable, zoomable map); map settings are made in code.
                // Any MapKit setting stored in the xib isn't observed yet.
                if let Some(k) = o
                    .children()
                    .filter_map(|c| c.attribute("key"))
                    .find(|k| k.starts_with("IBMK"))
                {
                    return Err(unsupported(
                        format!("legacy map view {k}"),
                        format!("Interface Builder 3 map view setting {k}"),
                    ));
                }
            }
            "IBUIWindow" => {
                // "Visible at Launch" is left out: the app delegate of an
                // iPhone OS 3 app makes its window key and visible itself,
                // and on today's iOS it belongs to a scene.
                flag(
                    &mut a,
                    "resizesToFullScreen",
                    self.bool(o, "IBUIResizesToFullScreen"),
                    false,
                );
            }
            "IBUITableViewCell" => {
                if let Some(r) = self.string(o, "IBUIReuseIdentifier") {
                    a.push(("reuseIdentifier", r));
                }
                // IB 3 leaves out the default, blue.
                a.push((
                    "selectionStyle",
                    pick(
                        &CELL_SELECTION,
                        self.int(o, "IBUISelectionStyle").unwrap_or(1),
                        "selection style",
                    )?
                    .into(),
                ));
                a.push(("indentationWidth", "10".into()));
            }
            _ => {}
        }
        if let Some(k) = content {
            a.push(("key", k.into()));
        }
        a.push(("id", self.new_id(o)));

        let mut head = format!("<{tag}");
        for (k, v) in &a {
            write!(head, " {k}=\"{}\"", esc(v))?;
        }
        head.push('>');
        out.push(head);
        out.push(self.frame(o));
        let mask = [
            (1, "flexibleMinX"),
            (2, "widthSizable"),
            (4, "flexibleMaxX"),
            (8, "flexibleMinY"),
            (16, "heightSizable"),
            (32, "flexibleMaxY"),
        ];
        let mut m = String::from("<autoresizingMask key=\"autoresizingMask\"");
        for (bit, name) in mask {
            if flags & bit != 0 {
                write!(m, " {name}=\"YES\"")?;
            }
        }
        m.push_str("/>");
        out.push(m);
        // A cell's content view is its own element; IB 3 lists it with the
        // cell's subviews.
        let content_view = (cls == "IBUITableViewCell")
            .then(|| self.key(o, "IBUIContentView"))
            .flatten();
        if let Some(c) = content_view {
            self.view_as(c, out, Some("contentView"))?;
        } else if cls == "IBUITableViewCell" {
            return Err(unsupported(
                "legacy xib cell without content view",
                "an Interface Builder 3 table view cell without a content view",
            ));
        }
        if let Some(subs) = self.key(o, "NSSubviews") {
            let subs: Vec<_> = self
                .items(subs)
                .into_iter()
                .filter(|s| content_view.is_none_or(|c| node_id(*s) != node_id(c)))
                .collect();
            if !subs.is_empty() {
                out.push("<subviews>".into());
                for s in subs {
                    self.view(s, out)?;
                }
                out.push("</subviews>".into());
            }
        }
        if let Some(bg) = self.color(self.key(o, "IBUIBackgroundColor"), "backgroundColor")? {
            out.push(bg);
        }
        out.extend(body);
        if let Some(conns) = self.connections.get(&node_id(o)) {
            out.push("<connections>".into());
            out.extend(conns.iter().cloned());
            out.push("</connections>".into());
        }
        out.push(format!("</{tag}>"));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XIB: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<archive type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="7.03">
	<data>
		<object class="NSMutableArray" key="IBDocument.RootObjects" id="1000">
			<bool key="EncodedWithXMLCoder">YES</bool>
			<object class="IBProxyObject" id="372490531">
				<string key="IBProxiedObjectIdentifier">IBFilesOwner</string>
			</object>
			<object class="IBProxyObject" id="843779117">
				<string key="IBProxiedObjectIdentifier">IBFirstResponder</string>
			</object>
			<object class="IBUIView" id="440620744">
				<int key="NSvFlags">292</int>
				<object class="NSMutableArray" key="NSSubviews">
					<bool key="EncodedWithXMLCoder">YES</bool>
					<object class="IBUILabel" id="183675439">
						<int key="NSvFlags">292</int>
						<string key="NSFrame">{{8, 20}, {304, 21}}</string>
						<bool key="IBUIOpaque">NO</bool>
						<int key="IBUITag">101</int>
						<string key="IBUIText">Time</string>
						<object class="NSFont" key="IBUIFont">
							<string key="NSName">Georgia-Bold</string>
							<double key="NSSize">2.800000e+01</double>
						</object>
						<object class="NSColor" key="IBUITextColor">
							<int key="NSColorSpace">1</int>
							<bytes key="NSRGB">MCAwIDAAA</bytes>
						</object>
						<nil key="IBUIHighlightedColor"/>
						<int key="IBUITextAlignment">1</int>
					</object>
					<object class="IBUISwitch" id="284198085">
						<int key="NSvFlags">-2147483356</int>
						<string key="NSFrame">{{113, 152}, {94, 27}}</string>
						<bool key="IBUIOn">YES</bool>
					</object>
				</object>
				<string key="NSFrameSize">{320, 416}</string>
				<object class="NSColor" key="IBUIBackgroundColor">
					<int key="NSColorSpace">3</int>
					<bytes key="NSWhite">MQA</bytes>
				</object>
			</object>
		</object>
		<object class="IBObjectContainer" key="IBDocument.Objects">
			<object class="NSMutableArray" key="connectionRecords">
				<bool key="EncodedWithXMLCoder">YES</bool>
				<object class="IBConnectionRecord">
					<object class="IBCocoaTouchOutletConnection" key="connection">
						<string key="label">view</string>
						<reference key="source" ref="372490531"/>
						<reference key="destination" ref="440620744"/>
					</object>
				</object>
				<object class="IBConnectionRecord">
					<object class="IBCocoaTouchEventConnection" key="connection">
						<string key="label">flip:</string>
						<reference key="source" ref="284198085"/>
						<reference key="destination" ref="372490531"/>
						<int key="IBEventType">13</int>
					</object>
				</object>
			</object>
			<object class="IBMutableOrderedSet" key="objectRecords">
				<object class="NSArray" key="orderedObjects">
					<bool key="EncodedWithXMLCoder">YES</bool>
					<object class="IBObjectRecord">
						<int key="objectID">-1</int>
						<reference key="object" ref="372490531"/>
					</object>
					<object class="IBObjectRecord">
						<int key="objectID">32</int>
						<reference key="object" ref="440620744"/>
					</object>
					<object class="IBObjectRecord">
						<int key="objectID">35</int>
						<reference key="object" ref="183675439"/>
					</object>
					<object class="IBObjectRecord">
						<int key="objectID">36</int>
						<reference key="object" ref="284198085"/>
					</object>
				</object>
			</object>
			<object class="NSMutableDictionary" key="flattenedProperties">
				<bool key="EncodedWithXMLCoder">YES</bool>
				<object class="NSMutableArray" key="dict.sortedKeys">
					<bool key="EncodedWithXMLCoder">YES</bool>
					<string>-1.CustomClassName</string>
				</object>
				<object class="NSMutableArray" key="dict.values">
					<bool key="EncodedWithXMLCoder">YES</bool>
					<string>TestBedViewController</string>
				</object>
			</object>
		</object>
	</data>
</archive>
"#;

    #[test]
    fn translates_views_and_connections() {
        assert!(is_legacy(XIB));
        let doc = to_document(XIB).unwrap();
        assert!(
            doc.contains("customClass=\"TestBedViewController\""),
            "{doc}"
        );
        assert!(
            doc.contains("<outlet property=\"view\" destination=\"ib3-32\""),
            "{doc}"
        );
        assert!(
            doc.contains(
                "<action selector=\"flip:\" destination=\"-1\" eventType=\"valueChanged\""
            ),
            "{doc}"
        );
        assert!(
            doc.contains("<rect key=\"frame\" x=\"8\" y=\"20\" width=\"304\" height=\"21\"/>"),
            "{doc}"
        );
        assert!(
            doc.contains("name=\"Georgia-Bold\" family=\"Georgia\" pointSize=\"28\""),
            "{doc}"
        );
        assert!(doc.contains("<color key=\"textColor\" red=\"0\" green=\"0\" blue=\"0\" alpha=\"1\" colorSpace=\"calibratedRGB\"/>"), "{doc}");
        assert!(doc.contains("<color key=\"backgroundColor\" white=\"1\" alpha=\"1\" colorSpace=\"calibratedWhite\"/>"), "{doc}");
        assert!(doc.contains("<switch hidden=\"YES\""), "{doc}");
        assert!(doc.contains("tag=\"101\""), "{doc}");
        // The translation is a document banane compiles.
        crate::ibtool::compile_xib(&doc, "App").unwrap();
    }

    #[test]
    fn translates_sliders_and_toolbars() {
        // Cut down from the cookbook's Play Audio and Toolbars recipes.
        let xib = r#"<?xml version="1.0" encoding="UTF-8"?>
<archive type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="7.03">
	<data>
		<object class="NSMutableArray" key="IBDocument.RootObjects" id="1000">
			<object class="IBProxyObject" id="1">
				<string key="IBProxiedObjectIdentifier">IBFilesOwner</string>
			</object>
			<object class="IBUIView" id="2">
				<int key="NSvFlags">292</int>
				<object class="NSMutableArray" key="NSSubviews">
					<object class="IBUISlider" id="3">
						<int key="NSvFlags">292</int>
						<string key="NSFrame">{{18, 139}, {284, 23}}</string>
						<bool key="IBUIOpaque">NO</bool>
						<bool key="IBUIEnabled">NO</bool>
						<int key="IBUIContentHorizontalAlignment">0</int>
						<int key="IBUIContentVerticalAlignment">0</int>
						<float key="IBUIMinValue">2.500000e-01</float>
					</object>
					<object class="IBUIToolbar" id="4">
						<int key="NSvFlags">266</int>
						<string key="NSFrame">{{0, 71}, {320, 44}}</string>
						<int key="IBUIBarStyle">1</int>
						<object class="NSMutableArray" key="IBUIItems">
							<object class="IBUIBarButtonItem" id="5">
								<reference key="IBUIToolbar" ref="4"/>
								<int key="IBUISystemItemIdentifier">5</int>
							</object>
							<object class="IBUIBarButtonItem" id="6">
								<string key="IBUITitle">Done</string>
								<int key="IBUIStyle">2</int>
								<reference key="IBUIToolbar" ref="4"/>
							</object>
						</object>
					</object>
				</object>
				<string key="NSFrameSize">{320, 416}</string>
			</object>
		</object>
		<object class="IBObjectContainer" key="IBDocument.Objects">
			<object class="NSMutableArray" key="connectionRecords">
				<object class="IBConnectionRecord">
					<object class="IBCocoaTouchEventConnection" key="connection">
						<string key="label">scrub:</string>
						<reference key="source" ref="3"/>
						<reference key="destination" ref="1"/>
						<int key="IBEventType">13</int>
					</object>
				</object>
				<object class="IBConnectionRecord">
					<object class="IBCocoaTouchEventConnection" key="connection">
						<string key="label">done:</string>
						<reference key="source" ref="6"/>
						<reference key="destination" ref="1"/>
					</object>
				</object>
			</object>
		</object>
	</data>
</archive>"#;
        let doc = to_document(xib).unwrap();
        assert!(doc.contains("<slider opaque=\"NO\""), "{doc}");
        assert!(doc.contains("enabled=\"NO\""), "{doc}");
        assert!(
            doc.contains("value=\"0\" minValue=\"0.25\" maxValue=\"1\""),
            "{doc}"
        );
        assert!(doc.contains("<toolbar"), "{doc}");
        assert!(doc.contains("barStyle=\"black\""), "{doc}");
        assert!(
            doc.contains("<barButtonItem style=\"plain\" systemItem=\"flexibleSpace\""),
            "{doc}"
        );
        assert!(
            doc.contains("<barButtonItem style=\"done\" title=\"Done\""),
            "{doc}"
        );
        assert!(
            doc.contains("<action selector=\"done:\" destination=\"-1\" id="),
            "{doc}"
        );
        let a =
            nib_archive::Archive::parse(&crate::ibtool::compile_xib(&doc, "App").unwrap()).unwrap();
        assert_eq!(
            a.objects
                .iter()
                .filter(|o| o.class == "UIBarButtonItem")
                .count(),
            2
        );
        assert!(a.objects.iter().any(|o| o.class == "UISlider"));
    }

    #[test]
    fn translates_table_view_cells() {
        // Cut down from the cookbook's Basic IB Cell recipe.
        let xib = r#"<?xml version="1.0" encoding="UTF-8"?>
<archive type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="7.03">
	<data>
		<object class="NSMutableArray" key="IBDocument.RootObjects" id="1000">
			<object class="IBProxyObject" id="1">
				<string key="IBProxiedObjectIdentifier">IBFilesOwner</string>
			</object>
			<object class="IBUITableViewCell" id="2">
				<int key="NSvFlags">292</int>
				<object class="NSMutableArray" key="NSSubviews">
					<object class="IBUIView" id="3">
						<int key="NSvFlags">256</int>
						<object class="NSMutableArray" key="NSSubviews">
							<object class="IBUILabel" id="4">
								<int key="NSvFlags">292</int>
								<string key="NSFrame">{{15, 12}, {280, 21}}</string>
								<int key="IBUITag">101</int>
								<string key="IBUIText">Text Label</string>
							</object>
						</object>
						<string key="NSFrameSize">{320, 47}</string>
					</object>
				</object>
				<string key="NSFrameSize">{320, 48}</string>
				<int key="IBUISeparatorStyle">1</int>
				<reference key="IBUIContentView" ref="3"/>
				<string key="IBUIReuseIdentifier">BaseCell</string>
			</object>
		</object>
		<object class="IBObjectContainer" key="IBDocument.Objects">
			<object class="NSMutableArray" key="connectionRecords"/>
		</object>
	</data>
</archive>"#;
        let doc = to_document(xib).unwrap();
        assert!(
            doc.contains("reuseIdentifier=\"BaseCell\" selectionStyle=\"blue\""),
            "{doc}"
        );
        assert!(
            doc.contains(
                "<tableViewCellContentView contentMode=\"scaleToFill\" key=\"contentView\""
            ),
            "{doc}"
        );
        assert!(
            !doc.contains("<subviews>\n<tableViewCellContentView"),
            "{doc}"
        );
        let a =
            nib_archive::Archive::parse(&crate::ibtool::compile_xib(&doc, "App").unwrap()).unwrap();
        assert!(a.objects.iter().any(|o| o.class == "UITableViewCell"));
        assert!(a
            .objects
            .iter()
            .any(|o| o.class == "UITableViewCellContentView"));
        assert!(a.objects.iter().any(|o| o.class == "UILabel"));
    }

    #[test]
    fn translates_a_main_window_and_navigation_bars() {
        let xib = r#"<?xml version="1.0" encoding="UTF-8"?>
<archive type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="7.03">
	<data>
		<object class="NSMutableArray" key="IBDocument.RootObjects" id="1000">
			<object class="IBProxyObject" id="1">
				<string key="IBProxiedObjectIdentifier">IBFilesOwner</string>
			</object>
			<object class="IBUICustomObject" id="2"/>
			<object class="IBUIWindow" id="3">
				<int key="NSvFlags">1316</int>
				<string key="NSFrameSize">{320, 480}</string>
				<bool key="IBUIVisibleAtLaunch">YES</bool>
			</object>
			<object class="IBUITabBarController" id="4">
				<object class="NSMutableArray" key="IBUIViewControllers">
					<object class="IBUIViewController" id="5">
						<object class="IBUITabBarItem" key="IBUITabBarItem" id="6">
							<string key="IBUITitle">B</string>
						</object>
						<reference key="IBUIParentViewController" ref="4"/>
						<string key="IBUINibName">SecondView</string>
					</object>
				</object>
				<object class="IBUITabBar" key="IBUITabBar" id="7">
					<int key="NSvFlags">266</int>
				</object>
			</object>
			<object class="IBUIView" id="8">
				<int key="NSvFlags">292</int>
				<object class="NSMutableArray" key="NSSubviews">
					<object class="IBUINavigationBar" id="9">
						<int key="NSvFlags">290</int>
						<string key="NSFrame">{{0, 0}, {320, 44}}</string>
						<object class="NSArray" key="IBUIItems">
							<object class="IBUINavigationItem" id="10">
								<string key="IBUITitle">Converter</string>
								<object class="IBUIBarButtonItem" key="IBUIRightBarButtonItem" id="11">
									<string key="IBUITitle">Convert</string>
									<int key="IBUIStyle">1</int>
								</object>
							</object>
						</object>
					</object>
					<object class="IBUIPageControl" id="12">
						<int key="NSvFlags">1316</int>
						<string key="NSFrame">{{141, 275}, {38, 36}}</string>
						<bool key="IBUIOpaque">NO</bool>
						<int key="IBUINumberOfPages">3</int>
					</object>
				</object>
			</object>
		</object>
		<object class="IBObjectContainer" key="IBDocument.Objects">
			<object class="NSMutableArray" key="connectionRecords"/>
		</object>
	</data>
</archive>"#;
        let doc = to_document(xib).unwrap();
        assert!(doc.contains("<customObject id="), "{doc}");
        assert!(doc.contains("<window "), "{doc}");
        assert!(!doc.contains("visibleAtLaunch"), "{doc}");
        assert!(
            doc.contains("<tabBarItem key=\"tabBarItem\" title=\"B\""),
            "{doc}"
        );
        assert!(
            doc.contains("<viewController nibName=\"SecondView\""),
            "{doc}"
        );
        assert!(
            doc.contains("<barButtonItem key=\"rightBarButtonItem\" title=\"Convert\""),
            "{doc}"
        );
        assert!(doc.contains("<pageControl "), "{doc}");
        assert!(doc.contains("numberOfPages=\"3\""), "{doc}");
        let nib = crate::ibtool::compile_xib(&doc, "").unwrap();
        assert!(!nib.is_empty());
    }

    #[test]
    fn translates_map_views_and_system_buttons() {
        let xib = r#"<?xml version="1.0" encoding="UTF-8"?>
<archive type="com.apple.InterfaceBuilder3.CocoaTouch.XIB" version="7.03">
	<data>
		<object class="NSMutableArray" key="IBDocument.RootObjects" id="1000">
			<object class="IBProxyObject" id="1">
				<string key="IBProxiedObjectIdentifier">IBFilesOwner</string>
			</object>
			<object class="IBUIView" id="2">
				<int key="NSvFlags">292</int>
				<object class="NSMutableArray" key="NSSubviews">
					<object class="IBMKMapView" id="3">
						<int key="NSvFlags">268</int>
						<string key="NSFrameSize">{320, 283}</string>
						<bool key="IBUIClipsSubviews">YES</bool>
						<bool key="IBUIMultipleTouchEnabled">YES</bool>
					</object>
					<object class="IBUIButton" id="4">
						<int key="NSvFlags">292</int>
						<string key="NSFrame">{{17, 300}, {29, 29}}</string>
						<bool key="IBUIOpaque">NO</bool>
						<int key="IBUIContentHorizontalAlignment">0</int>
						<int key="IBUIContentVerticalAlignment">0</int>
						<int key="IBUIButtonType">5</int>
						<bool key="IBUIShowsTouchWhenHighlighted">YES</bool>
					</object>
				</object>
				<string key="NSFrameSize">{320, 416}</string>
			</object>
		</object>
		<object class="IBObjectContainer" key="IBDocument.Objects">
			<object class="NSMutableArray" key="connectionRecords"/>
		</object>
	</data>
</archive>"#;
        let doc = to_document(xib).unwrap();
        assert!(doc.contains("<mapView "), "{doc}");
        assert!(doc.contains("buttonType=\"contactAdd\""), "{doc}");
        let a =
            nib_archive::Archive::parse(&crate::ibtool::compile_xib(&doc, "").unwrap()).unwrap();
        assert!(a.objects.iter().any(|o| o.class == "MKMapView"));
        assert!(to_document(&xib.replace(
            "<bool key=\"IBUIClipsSubviews\">YES</bool>",
            "<int key=\"IBMKMapType\">1</int>"
        ))
        .is_err());
    }

    #[test]
    fn base64_without_padding() {
        assert_eq!(base64("MCAwIDAAA"), b"0 0 0\0");
        assert_eq!(base64("MQA"), b"1\0");
    }
}
