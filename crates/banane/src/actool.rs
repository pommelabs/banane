//! Asset catalog compilation (`.xcassets` to `Assets.car`), shared by the
//! `actool` tool and `xcodebuild`.

use anyhow::{anyhow, Context, Result};
use assets_car::{CarBuilder, Idiom, Image, ImageVariant};
use serde_json::Value;
use std::path::{Path, PathBuf};

mod icon;
mod symbol;

/// What to compile and for which devices.
#[derive(Debug, Clone)]
pub struct Options {
    pub catalogs: Vec<PathBuf>,
    pub output_dir: PathBuf,
    pub platform: String,
    pub deployment_target: String,
    pub app_icon: Option<String>,
    pub accent_color: Option<String>,
    pub widget_background_color: Option<String>,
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
    /// Names of the colour sets and image sets compiled, for asset symbols.
    pub colors: Vec<String>,
    pub images: Vec<String>,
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
        if cat.extension().and_then(|e| e.to_str()) == Some("icon") {
            // An Icon Composer icon, compiled as an app icon by its name.
            let name = cat
                .file_stem()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            let image =
                icon::render(cat).with_context(|| format!("compiling {}", cat.display()))?;
            icons.push((
                name.clone(),
                vec![IconImage {
                    idiom: Idiom::Universal,
                    size: 1024.0,
                    scale: 1,
                    image,
                    file: format!("{name}1024x1024.png"),
                }],
            ));
            continue;
        }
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
                // An icon set whose slots are all empty (React Native's
                // template ships one) builds without an icon, as in Xcode.
                if !variants.is_empty() {
                    car.add_app_icon(&name, variants);
                }
            }
            None => out.unsupported.push((
                "missing app icon".into(),
                format!(
                    "none of the input asset catalogs contains an app icon set named \"{name}\""
                ),
            )),
        }
    }
    out.colors = colors_found.clone();
    if let Some(name) = &o.accent_color {
        if colors_found.contains(name) {
            out.info_plist
                .insert("NSAccentColorName".into(), name.clone().into());
        }
    }
    if let Some(name) = &o.widget_background_color {
        if colors_found.contains(name) {
            out.info_plist
                .insert("NSWidgetBackgroundColorName".into(), name.clone().into());
        }
    }
    if !car.is_empty() {
        let path = o.output_dir.join("Assets.car");
        std::fs::write(&path, car.build()?)?;
        out.files.push(path);
    }
    Ok(out)
}

/// An asset name as a Swift or Objective-C identifier part: words split on
/// anything that isn't a letter or digit, each word capitalised.
fn symbol_words(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    base.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            let first = c.next().unwrap().to_ascii_uppercase();
            std::iter::once(first).chain(c).collect::<String>()
        })
        .collect()
}

/// Settings for [`swift_symbols`].
#[derive(Debug, Default, Clone)]
pub struct SymbolOptions {
    /// `ASSETCATALOG_COMPILER_GENERATE_SWIFT_ASSET_SYMBOL_EXTENSIONS`: also
    /// `UIColor`, `UIImage`, SwiftUI `Color` and `ShapeStyle` members.
    pub extensions: bool,
    /// Asset names that get no symbol: the global accent colour.
    pub skip: Vec<String>,
    /// `ASSETCATALOG_COMPILER_GENERATE_ASSET_SYMBOL_FRAMEWORKS`: which of
    /// AppKit, UIKit and SwiftUI get extensions. Empty means all three.
    pub frameworks: Vec<String>,
    /// The deployment target is older than the OS that brought
    /// DeveloperToolsSupport's `ColorResource` and `ImageResource` (iOS 17,
    /// macOS 14): the file then declares its own, as Xcode's does.
    pub back_deploy: bool,
}

/// Whether a deployment target on `platform` predates DeveloperToolsSupport's
/// resource types.
pub fn needs_back_deployment(platform: &str, deployment_target: &str) -> bool {
    let major: u32 = deployment_target
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(u32::MAX);
    let first = match platform {
        p if p.starts_with("macos") || p.starts_with("macosx") => 14,
        p if p.starts_with("watch") => 10,
        p if p.starts_with("xr") => 1,
        _ => 17,
    };
    major < first
}

impl SymbolOptions {
    fn wants(&self, framework: &str) -> bool {
        self.extensions
            && (self.frameworks.is_empty() || self.frameworks.iter().any(|f| f == framework))
    }
}

/// Swift's reserved words, which an identifier must escape with backticks.
const SWIFT_KEYWORDS: &str = "Any Self as associatedtype await break case catch class continue \
     default defer deinit do else enum extension fallthrough false \
     fileprivate for func guard if import in init inout internal is let nil \
     open operator precedencegroup private protocol public repeat rethrows \
     return self static struct subscript super switch throw throws true try \
     typealias var where while";

/// Swift identifiers for asset names, first come first served: an asset
/// whose identifier would start with a digit, or repeat an earlier one,
/// gets none. A reserved word is escaped with backticks.
fn swift_identifiers<'n>(names: &'n [String], skip: &[String]) -> Vec<(String, &'n str)> {
    let mut seen = std::collections::HashSet::new();
    names
        .iter()
        .filter(|n| !skip.contains(n))
        .filter_map(|n| {
            let w = symbol_words(n);
            let mut id = w.chars();
            let first = id.next()?;
            if first.is_ascii_digit() {
                return None;
            }
            let id = std::iter::once(first.to_ascii_lowercase())
                .chain(id)
                .collect::<String>();
            let id = if SWIFT_KEYWORDS.split_whitespace().any(|k| k == id) {
                format!("`{id}`")
            } else {
                id
            };
            seen.insert(id.clone()).then_some((id, n.as_str()))
        })
        .collect()
}

const AVAILABLE: &str = "@available(iOS 17.0, macOS 14.0, tvOS 17.0, watchOS 10.0, *)";

/// An extension of `ty` with one member per symbol, under `guard` (an
/// `#if` condition) when given.
fn symbol_extension(
    guard: Option<&str>,
    attrs: &str,
    ty: &str,
    syms: &[(String, &str)],
    member: impl Fn(&str, &str) -> String,
) -> String {
    let mut s = String::new();
    if let Some(g) = guard {
        s += &format!("#if {g}\n");
    }
    s += &format!("{attrs}\nextension {ty} {{\n\n");
    for (id, name) in syms {
        s += &member(id, name);
        s += "\n";
    }
    s += "}\n";
    if guard.is_some() {
        s += "#endif\n";
    }
    s
}

/// A platform image or colour member: `.init(resource:)` where the type has
/// it, an empty value elsewhere.
fn platform_member<'a>(
    kind: &'a str,
    ty: &'a str,
    unless: &'a str,
) -> impl Fn(&str, &str) -> String + 'a {
    move |id: &str, name: &str| {
        format!(
            "    /// The \"{name}\" asset catalog {kind}.\n    static var {id}: {ty} {{\n#if {unless}\n        .init(resource: .{id})\n#else\n        .init()\n#endif\n    }}\n"
        )
    }
}

const THINNABLE_COLOR: &str = r#"@available(iOS 17.0, macOS 14.0, tvOS 17.0, watchOS 10.0, *)
@available(watchOS, unavailable)
extension DeveloperToolsSupport.ColorResource {

    private init?(thinnableName: Swift.String, bundle: Foundation.Bundle) {
#if canImport(AppKit) && os(macOS)
        if AppKit.NSColor(named: NSColor.Name(thinnableName), bundle: bundle) != nil {
            self.init(name: thinnableName, bundle: bundle)
        } else {
            return nil
        }
#elseif canImport(UIKit) && !os(watchOS)
        if UIKit.UIColor(named: thinnableName, in: bundle, compatibleWith: nil) != nil {
            self.init(name: thinnableName, bundle: bundle)
        } else {
            return nil
        }
#else
        return nil
#endif
    }

}
"#;

const THINNABLE_IMAGE: &str = r#"@available(iOS 17.0, macOS 14.0, tvOS 17.0, watchOS 10.0, *)
@available(watchOS, unavailable)
extension DeveloperToolsSupport.ImageResource {

    private init?(thinnableName: Swift.String, bundle: Foundation.Bundle) {
#if canImport(AppKit) && os(macOS)
        if bundle.image(forResource: NSImage.Name(thinnableName)) != nil {
            self.init(name: thinnableName, bundle: bundle)
        } else {
            return nil
        }
#elseif canImport(UIKit) && !os(watchOS)
        if UIKit.UIImage(named: thinnableName, in: bundle, compatibleWith: nil) != nil {
            self.init(name: thinnableName, bundle: bundle)
        } else {
            return nil
        }
#else
        return nil
#endif
    }

}
"#;

/// A failable `init?(thinnableResource:)` on a platform type.
fn thinnable_platform(guard: &str, attrs: &str, ty: &str, res: &str, unless: &str) -> String {
    format!(
        "#if {guard}\n{attrs}\nextension {ty} {{\n\n    private convenience init?(thinnableResource: DeveloperToolsSupport.{res}?) {{\n#if {unless}\n        if let resource = thinnableResource {{\n            self.init(resource: resource)\n        }} else {{\n            return nil\n        }}\n#else\n        return nil\n#endif\n    }}\n\n}}\n#endif\n"
    )
}

/// The Swift file `--generate-swift-asset-symbols` asks for, laid out as
/// Xcode's: `ColorResource` and `ImageResource` constants for each colour
/// and image and, with extensions on, members of the UIKit, AppKit and
/// SwiftUI types too. Code for other platforms stays behind `#if`s, as in
/// Xcode's file, so the same file builds wherever Xcode's would.
pub fn swift_symbols(out: &Output, o: &SymbolOptions) -> String {
    let colors = swift_identifiers(&out.colors, &o.skip);
    let images = swift_identifiers(&out.images, &o.skip);
    // Back-deployed files name the file's own resource types, unqualified,
    // and make every member as old as the platform API it wraps.
    let (prefix, available, appkit_attrs, uikit_attrs, swiftui_available) = if o.back_deploy {
        (
            "",
            "@available(iOS 11.0, macOS 10.13, tvOS 11.0, *)",
            "@available(macOS 10.13, *)\n@available(macCatalyst, unavailable)",
            "@available(iOS 11.0, tvOS 11.0, *)\n@available(watchOS, unavailable)",
            "@available(iOS 13.0, macOS 10.15, tvOS 13.0, watchOS 6.0, *)",
        )
    } else {
        (
            "DeveloperToolsSupport.",
            AVAILABLE,
            "@available(macOS 14.0, *)\n@available(macCatalyst, unavailable)",
            "@available(iOS 17.0, tvOS 17.0, *)\n@available(watchOS, unavailable)",
            AVAILABLE,
        )
    };
    let mut s = String::from(
        "import Foundation\n#if canImport(AppKit)\nimport AppKit\n#endif\n#if canImport(UIKit)\nimport UIKit\n#endif\n#if canImport(SwiftUI)\nimport SwiftUI\n#endif\n#if canImport(DeveloperToolsSupport)\nimport DeveloperToolsSupport\n#endif\n\n#if SWIFT_PACKAGE\nprivate let resourceBundle = Foundation.Bundle.module\n#else\nprivate class ResourceBundleClass {}\nprivate let resourceBundle = Foundation.Bundle(for: ResourceBundleClass.self)\n#endif\n",
    );
    let resource = |kind: &'static str, ty: &'static str| {
        move |id: &str, name: &str| {
            format!(
                "    /// The \"{name}\" asset catalog {kind} resource.\n    static let {id} = {prefix}{ty}(name: \"{name}\", bundle: resourceBundle)\n"
            )
        }
    };
    let color_ty = format!("{prefix}ColorResource");
    let image_ty = format!("{prefix}ImageResource");
    s += "\n// MARK: - Color Symbols -\n\n";
    if !colors.is_empty() {
        s += &symbol_extension(
            None,
            available,
            &color_ty,
            &colors,
            resource("color", "ColorResource"),
        );
        s += "\n";
    }
    s += "// MARK: - Image Symbols -\n\n";
    if !images.is_empty() {
        s += &symbol_extension(
            None,
            available,
            &image_ty,
            &images,
            resource("image", "ImageResource"),
        );
        s += "\n";
    }
    if !o.extensions {
        if o.back_deploy {
            s += &back_deployment_support(o);
        }
        return s;
    }
    let (appkit, uikit, swiftui) = (o.wants("AppKit"), o.wants("UIKit"), o.wants("SwiftUI"));
    let swiftui_color = |id: &str, name: &str| {
        format!(
            "    /// The \"{name}\" asset catalog color.\n    static var {id}: SwiftUI.Color {{ .init(.{id}) }}\n"
        )
    };
    // Each section is its blocks, a blank line between and after them.
    let section = |s: &mut String, title: &str, blocks: Vec<String>| {
        *s += &format!("// MARK: - {title} -\n\n");
        if !blocks.is_empty() {
            *s += &blocks.join("\n");
            *s += "\n";
        }
    };
    let swiftui_group = |a: String, b: String| format!("#if canImport(SwiftUI)\n{a}\n{b}#endif\n");
    let mut blocks = Vec::new();
    if !colors.is_empty() {
        if appkit {
            blocks.push(symbol_extension(
                Some("canImport(AppKit)"),
                appkit_attrs,
                "AppKit.NSColor",
                &colors,
                platform_member("color", "AppKit.NSColor", "!targetEnvironment(macCatalyst)"),
            ));
        }
        if uikit {
            blocks.push(symbol_extension(
                Some("canImport(UIKit)"),
                uikit_attrs,
                "UIKit.UIColor",
                &colors,
                platform_member("color", "UIKit.UIColor", "!os(watchOS)"),
            ));
        }
        if swiftui {
            blocks.push(swiftui_group(
                symbol_extension(
                    None,
                    swiftui_available,
                    "SwiftUI.Color",
                    &colors,
                    swiftui_color,
                ),
                symbol_extension(
                    None,
                    swiftui_available,
                    "SwiftUI.ShapeStyle where Self == SwiftUI.Color",
                    &colors,
                    swiftui_color,
                ),
            ));
        }
    }
    section(&mut s, "Color Symbol Extensions", blocks);
    let mut blocks = Vec::new();
    if !images.is_empty() {
        if appkit {
            blocks.push(symbol_extension(
                Some("canImport(AppKit)"),
                appkit_attrs,
                "AppKit.NSImage",
                &images,
                platform_member("image", "AppKit.NSImage", "!targetEnvironment(macCatalyst)"),
            ));
        }
        if uikit {
            blocks.push(symbol_extension(
                Some("canImport(UIKit)"),
                uikit_attrs,
                "UIKit.UIImage",
                &images,
                platform_member("image", "UIKit.UIImage", "!os(watchOS)"),
            ));
        }
    }
    section(&mut s, "Image Symbol Extensions", blocks);
    if o.back_deploy {
        // Thinning needs DeveloperToolsSupport's types; back-deployed
        // files carry their own resource types instead.
        s += &back_deployment_support(o);
        return s;
    }
    let swiftui_thinnable = |ty: &str| {
        format!(
            "{AVAILABLE}\nextension {ty} {{\n\n    private init?(thinnableResource: DeveloperToolsSupport.ColorResource?) {{\n        if let resource = thinnableResource {{\n            self.init(resource)\n        }} else {{\n            return nil\n        }}\n    }}\n\n}}\n"
        )
    };
    let mut blocks = vec![THINNABLE_COLOR.to_string()];
    for (kind, image) in [("Color", false), ("Image", true)] {
        if image {
            blocks.push(THINNABLE_IMAGE.to_string());
        }
        let res = format!("{kind}Resource");
        if appkit {
            blocks.push(thinnable_platform(
                "canImport(AppKit)",
                appkit_attrs,
                &format!("AppKit.NS{kind}"),
                &res,
                "!targetEnvironment(macCatalyst)",
            ));
        }
        if uikit {
            blocks.push(thinnable_platform(
                "canImport(UIKit)",
                uikit_attrs,
                &format!("UIKit.UI{kind}"),
                &res,
                "!os(watchOS)",
            ));
        }
        if swiftui && !image {
            blocks.push(swiftui_group(
                swiftui_thinnable("SwiftUI.Color"),
                swiftui_thinnable("SwiftUI.ShapeStyle where Self == SwiftUI.Color"),
            ));
        }
    }
    section(&mut s, "Thinnable Asset Support", blocks);
    s
}

/// The resource types and initialisers a back-deployed symbol file declares
/// for itself, in place of DeveloperToolsSupport's.
fn back_deployment_support(o: &SymbolOptions) -> String {
    let mut s = String::from("// MARK: - Backwards Deployment Support -\n\n");
    for (kind, ty) in [("color", "ColorResource"), ("image", "ImageResource")] {
        s += &format!(
            "/// An asset catalog {kind} resource.\nstruct {ty}: Swift.Hashable, Swift.Sendable {{\n\n    /// An asset catalog {kind} resource name.\n    fileprivate let name: Swift.String\n\n    /// An asset catalog {kind} resource bundle.\n    fileprivate let bundle: Foundation.Bundle\n\n    /// Initialize a `{ty}` with `name` and `bundle`.\n    init(name: Swift.String, bundle: Foundation.Bundle) {{\n        self.name = name\n        self.bundle = bundle\n    }}\n\n}}\n\n"
        );
    }
    if !o.extensions || o.wants("AppKit") {
        s += "#if canImport(AppKit)\n@available(macOS 10.13, *)\n@available(macCatalyst, unavailable)\nextension AppKit.NSColor {\n\n    /// Initialize a `NSColor` with a color resource.\n    convenience init(resource: ColorResource) {\n        self.init(named: NSColor.Name(resource.name), bundle: resource.bundle)!\n    }\n\n}\n\n@available(macOS 10.7, *)\n@available(macCatalyst, unavailable)\nextension AppKit.NSImage {\n\n    /// Initialize a `NSImage` with an image resource.\n    convenience init(resource: ImageResource) {\n        let image = resource.bundle.image(forResource: NSImage.Name(resource.name))!\n        self.init(size: image.size)\n        self.addRepresentations(image.representations)\n    }\n\n}\n#endif\n\n";
    }
    if !o.extensions || o.wants("UIKit") {
        s += "#if canImport(UIKit)\n@available(iOS 11.0, tvOS 11.0, *)\n@available(watchOS, unavailable)\nextension UIKit.UIColor {\n\n    /// Initialize a `UIColor` with a color resource.\n    convenience init(resource: ColorResource) {\n#if !os(watchOS)\n        self.init(named: resource.name, in: resource.bundle, compatibleWith: nil)!\n#else\n        self.init()\n#endif\n    }\n\n}\n\n@available(iOS 11.0, tvOS 11.0, *)\n@available(watchOS, unavailable)\nextension UIKit.UIImage {\n\n    /// Initialize a `UIImage` with an image resource.\n    convenience init(resource: ImageResource) {\n#if !os(watchOS)\n        self.init(named: resource.name, in: resource.bundle, compatibleWith: nil)!\n#else\n        self.init()\n#endif\n    }\n\n}\n#endif\n\n";
    }
    if !o.extensions || o.wants("SwiftUI") {
        s += "#if canImport(SwiftUI)\n@available(iOS 13.0, macOS 10.15, tvOS 13.0, watchOS 6.0, *)\nextension SwiftUI.Color {\n\n    /// Initialize a `Color` with a color resource.\n    init(_ resource: ColorResource) {\n        self.init(resource.name, bundle: resource.bundle)\n    }\n\n}\n\n@available(iOS 13.0, macOS 10.15, tvOS 13.0, watchOS 6.0, *)\nextension SwiftUI.Image {\n\n    /// Initialize an `Image` with an image resource.\n    init(_ resource: ImageResource) {\n        self.init(resource.name, bundle: resource.bundle)\n    }\n\n}\n#endif\n";
    }
    s
}

/// The Objective-C header `--generate-objc-asset-symbols` asks for: a name
/// constant for each colour and image.
pub fn objc_symbols(out: &Output) -> String {
    let mut s = String::from("#import <Foundation/Foundation.h>\n\n");
    for (prefix, names) in [("ACColorName", &out.colors), ("ACImageName", &out.images)] {
        let mut seen = std::collections::HashSet::new();
        for n in names {
            let id = format!("{prefix}{}", symbol_words(n));
            if seen.insert(id.clone()) {
                s += &format!("static NSString * const {id} = @\"{n}\";\n");
            }
        }
    }
    s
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
            // An iMessage app icon. Its Messages slots are wider than
            // tall; the square ones (Settings, App Store) make the bundle's
            // icon like an app icon set's.
            "stickersiconset" => {
                let mut images = icon_set(&p)?;
                images.retain(|i| i.image.width == i.image.height);
                icons.push((name, images));
            }
            "stickerpack" => sticker_pack(&p, &name, car, out)?,
            "symbolset" => symbol_set(&p, &name, car)?,
            // visionOS app icons; banane builds for iOS, where they don't
            // apply.
            "solidimagestack" => {}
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
    let bytes = std::fs::read(path).with_context(|| format!("reading image {}", path.display()))?;
    // Xcode reads any format ImageIO does, whatever the extension; VLC
    // ships a Photoshop file named .png.
    if bytes.starts_with(b"8BPS") {
        return psd(&bytes).with_context(|| format!("reading image {}", path.display()));
    }
    let img = image::load_from_memory(&bytes)
        .with_context(|| format!("reading image {}", path.display()))?
        .into_rgba8();
    Ok(Image {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    })
}

/// Premultiplied RGBA to straight RGBA.
fn unpremultiply(mut rgba: Vec<u8>) -> Vec<u8> {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = px[3] as u32;
        if a != 0 && a != 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    rgba
}

/// The first page of a PDF, rendered with hayro at `scale` pixels per point.
fn render_pdf(data: &[u8], scale: f32) -> Result<Image> {
    use hayro::hayro_interpret::InterpreterSettings;
    use hayro::hayro_syntax::Pdf;
    let pdf = Pdf::new(data.to_vec()).map_err(|e| anyhow!("not a readable PDF: {e:?}"))?;
    let page = pdf
        .pages()
        .first()
        .ok_or_else(|| anyhow!("the PDF has no pages"))?;
    let cache = hayro::RenderCache::new();
    let pixmap = hayro::render(
        page,
        &cache,
        &InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        &hayro::PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            ..Default::default()
        },
    );
    Ok(Image {
        width: pixmap.width() as u32,
        height: pixmap.height() as u32,
        rgba: unpremultiply(pixmap.data_as_u8_slice().to_vec()),
    })
}

/// An SVG rendered with resvg at `scale` pixels per point.
fn render_svg(data: &[u8], scale: f32) -> Result<Image> {
    let tree = resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default())
        .map_err(|e| anyhow!("not a readable SVG: {e}"))?;
    let size = tree.size();
    let (w, h) = (
        (size.width() * scale).round().max(1.0) as u32,
        (size.height() * scale).round().max(1.0) as u32,
    );
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(w, h).ok_or_else(|| anyhow!("SVG size {w}x{h}"))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Ok(Image {
        width: w,
        height: h,
        rgba: unpremultiply(pixmap.take()),
    })
}

/// The merged (flattened) image of an 8-bit RGB Photoshop file, from
/// Adobe's published file format specification: a 26-byte header, three
/// length-prefixed sections, then the image data, one plane per channel,
/// raw or PackBits-compressed.
fn psd(b: &[u8]) -> Result<Image> {
    let be16 = |i: usize| -> Result<usize> {
        b.get(i..i + 2)
            .map(|x| u16::from_be_bytes([x[0], x[1]]) as usize)
            .ok_or_else(|| anyhow!("truncated Photoshop file"))
    };
    let be32 = |i: usize| -> Result<usize> {
        b.get(i..i + 4)
            .map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]) as usize)
            .ok_or_else(|| anyhow!("truncated Photoshop file"))
    };
    let (channels, height, width, depth, mode) =
        (be16(12)?, be32(14)?, be32(18)?, be16(22)?, be16(24)?);
    if be16(4)? != 1 || depth != 8 || mode != 3 || channels < 3 {
        return Err(anyhow!(
            "only 8-bit RGB Photoshop files are supported (depth {depth}, mode {mode})"
        ));
    }
    let mut i = 26;
    for _ in 0..3 {
        i += 4 + be32(i)?;
    }
    let compression = be16(i)?;
    i += 2;
    let plane = width * height;
    let mut planes = vec![0u8; plane * channels];
    match compression {
        0 => {
            let data = b
                .get(i..i + planes.len())
                .ok_or_else(|| anyhow!("truncated Photoshop file"))?;
            planes.copy_from_slice(data);
        }
        1 => {
            let rows = height * channels;
            let mut src = i + 2 * rows;
            for r in 0..rows {
                let end = src + be16(i + 2 * r)?;
                let row = &mut planes[r * width..(r + 1) * width];
                let mut o = 0;
                while src < end && o < width {
                    let n = *b
                        .get(src)
                        .ok_or_else(|| anyhow!("truncated Photoshop file"))?
                        as i8;
                    src += 1;
                    if n >= 0 {
                        let len = (n as usize + 1).min(width - o);
                        let data = b
                            .get(src..src + len)
                            .ok_or_else(|| anyhow!("truncated Photoshop file"))?;
                        row[o..o + len].copy_from_slice(data);
                        src += n as usize + 1;
                        o += len;
                    } else if n != -128 {
                        let len = ((1 - n as isize) as usize).min(width - o);
                        let v = *b
                            .get(src)
                            .ok_or_else(|| anyhow!("truncated Photoshop file"))?;
                        row[o..o + len].fill(v);
                        src += 1;
                        o += len;
                    }
                }
                src = end;
            }
        }
        c => return Err(anyhow!("Photoshop compression {c} is not supported")),
    }
    let mut rgba = Vec::with_capacity(plane * 4);
    for p in 0..plane {
        for c in 0..4 {
            rgba.push(if c < channels {
                planes[c * plane + p]
            } else {
                255
            });
        }
    }
    Ok(Image {
        width: width as u32,
        height: height as u32,
        rgba,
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
        if lower.ends_with(".pdf") || lower.ends_with(".svg") {
            // Vector images are rasterised at each scale the idiom uses.
            // Xcode does the same; with preserves-vector-representation it
            // also keeps the vector data, which banane doesn't yet.
            let scales: &[u16] = match idiom {
                Idiom::Phone => &[2, 3],
                Idiom::Pad => &[1, 2],
                _ => &[1, 2, 3],
            };
            let data = std::fs::read(dir.join(file))?;
            for &scale in scales {
                let image = if lower.ends_with(".pdf") {
                    render_pdf(&data, scale as f32)
                } else {
                    render_svg(&data, scale as f32)
                }
                .with_context(|| format!("rendering {}", dir.join(file).display()))?;
                variants.push(ImageVariant {
                    scale,
                    idiom,
                    file_name: file.to_string(),
                    image,
                });
            }
            continue;
        }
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
        out.images.push(name.to_string());
    }
    Ok(())
}

/// A sticker pack: each `.sticker` is stored as a 1x image named
/// `<pack>/<sticker>`. Animated stickers (`.stickersequence`) are not
/// supported yet.
fn sticker_pack(dir: &Path, name: &str, car: &mut CarBuilder, out: &mut Output) -> Result<()> {
    let c = contents(dir)?;
    for e in c["stickers"].as_array().into_iter().flatten() {
        let Some(sticker) = e["filename"].as_str() else {
            continue;
        };
        let sdir = dir.join(sticker);
        let Some((stem, ext)) = sticker.rsplit_once('.') else {
            continue;
        };
        if ext != "sticker" {
            out.unsupported.push((
                format!("asset type .{ext}"),
                format!(
                    "{} (.{ext} assets are not supported by banane yet)",
                    sdir.display()
                ),
            ));
            continue;
        }
        let Some(file) = contents(&sdir)?["properties"]["filename"]
            .as_str()
            .map(str::to_string)
        else {
            continue;
        };
        let image_name = format!("{name}/{stem}");
        car.add_image(
            &image_name,
            vec![ImageVariant {
                scale: 1,
                idiom: Idiom::Universal,
                file_name: file.clone(),
                image: load_image(&sdir.join(&file))?,
            }],
        );
        out.images.push(image_name);
    }
    Ok(())
}

/// A symbol set, stored as raster images at 1x to 3x (see `symbol`).
fn symbol_set(dir: &Path, name: &str, car: &mut CarBuilder) -> Result<()> {
    let c = contents(dir)?;
    let Some(file) = c["symbols"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|e| e["filename"].as_str())
    else {
        return Ok(());
    };
    let path = dir.join(file);
    let svg =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let mut variants = Vec::new();
    for scale in [1u16, 2, 3] {
        variants.push(ImageVariant {
            scale,
            idiom: Idiom::Universal,
            file_name: file.to_string(),
            image: symbol::render(&svg, scale as f32)
                .with_context(|| format!("drawing {}", path.display()))?,
        });
    }
    car.add_image(name, variants);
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

    if variants.is_empty() {
        return Ok(variants);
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
    Ok(variants)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_vector_images() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="#ff0000"/></svg>"##;
        let img = render_svg(svg, 2.0).unwrap();
        assert_eq!((img.width, img.height), (20, 40));
        assert_eq!(&img.rgba[..4], &[255, 0, 0, 255]);
        assert_eq!(unpremultiply(vec![64, 0, 0, 128]), vec![128, 0, 0, 128]);
    }

    #[test]
    fn asset_symbols() {
        let out = Output {
            colors: vec!["AccentColor".into(), "brand-blue".into()],
            images: vec!["Icons/home_icon".into(), "1x".into(), "repeat".into()],
            ..Default::default()
        };
        let swift = swift_symbols(&out, &SymbolOptions::default());
        assert!(swift.contains(
            "static let accentColor = DeveloperToolsSupport.ColorResource(name: \"AccentColor\""
        ));
        assert!(swift.contains(
            "static let brandBlue = DeveloperToolsSupport.ColorResource(name: \"brand-blue\""
        ));
        assert!(swift.contains(
            "static let homeIcon = DeveloperToolsSupport.ImageResource(name: \"Icons/home_icon\""
        ));
        assert!(!swift.contains("\"1x\""));
        assert!(swift.contains("static let `repeat` = DeveloperToolsSupport.ImageResource"));
        let objc = objc_symbols(&out);
        assert!(objc.contains("static NSString * const ACColorNameBrandBlue = @\"brand-blue\";"));
        assert!(
            objc.contains("static NSString * const ACImageNameHomeIcon = @\"Icons/home_icon\";")
        );
        assert_eq!(
            swift_symbols(&Output::default(), &SymbolOptions::default())
                .matches("extension")
                .count(),
            0
        );
    }

    #[test]
    fn asset_symbol_extensions() {
        let out = Output {
            colors: vec!["AccentColor".into(), "Brand".into()],
            images: vec!["Logo".into()],
            ..Default::default()
        };
        let all = swift_symbols(
            &out,
            &SymbolOptions {
                extensions: true,
                skip: vec!["AccentColor".into()],
                frameworks: Vec::new(),
                back_deploy: false,
            },
        );
        assert!(!all.contains("accentColor"));
        for member in [
            "static var brand: UIKit.UIColor {",
            "static var brand: AppKit.NSColor {",
            "static var brand: SwiftUI.Color { .init(.brand) }",
            "extension SwiftUI.ShapeStyle where Self == SwiftUI.Color {",
            "static var logo: UIKit.UIImage {",
            "private convenience init?(thinnableResource: DeveloperToolsSupport.ImageResource?) {",
        ] {
            assert!(all.contains(member), "{member}");
        }
        let swiftui_only = swift_symbols(
            &out,
            &SymbolOptions {
                extensions: true,
                skip: Vec::new(),
                frameworks: vec!["SwiftUI".into()],
                back_deploy: false,
            },
        );
        assert!(swiftui_only.contains("static var brand: SwiftUI.Color"));
        assert!(!swiftui_only.contains("UIKit.UIColor {"));
        assert!(!swiftui_only.contains("AppKit.NSImage {"));
    }

    #[test]
    fn back_deployed_asset_symbols_declare_their_own_types() {
        assert!(needs_back_deployment("iphoneos", "15.0"));
        assert!(!needs_back_deployment("iphoneos", "17.0"));
        assert!(!needs_back_deployment("iphonesimulator", "18.2"));
        assert!(needs_back_deployment("macosx", "13.5"));
        let out = Output {
            colors: vec!["Brand".into()],
            images: vec!["faviconFox".into()],
            ..Default::default()
        };
        let all = swift_symbols(
            &out,
            &SymbolOptions {
                extensions: true,
                skip: Vec::new(),
                frameworks: Vec::new(),
                back_deploy: true,
            },
        );
        for text in [
            "@available(iOS 11.0, macOS 10.13, tvOS 11.0, *)\nextension ImageResource {",
            "static let faviconFox = ImageResource(name: \"faviconFox\", bundle: resourceBundle)",
            "struct ImageResource: Swift.Hashable, Swift.Sendable {",
            "struct ColorResource: Swift.Hashable, Swift.Sendable {",
            "@available(iOS 11.0, tvOS 11.0, *)\n@available(watchOS, unavailable)\nextension UIKit.UIImage {",
            "convenience init(resource: ImageResource) {",
        ] {
            assert!(all.contains(text), "{text}");
        }
        assert!(!all.contains("DeveloperToolsSupport.ImageResource("));
        assert!(!all.contains("thinnableResource"));
    }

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
            widget_background_color: None,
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

    #[test]
    fn compiles_a_sticker_catalog() {
        let dir = std::env::temp_dir().join(format!("banane-stickers-{}", std::process::id()));
        let cat = dir.join("Stickers.xcstickers");
        let sticker = cat.join("Pack.stickerpack/1.sticker");
        std::fs::create_dir_all(&sticker).unwrap();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
            .save(sticker.join("1.png"))
            .unwrap();
        std::fs::write(
            sticker.join("Contents.json"),
            r#"{"properties":{"filename":"1.png"}}"#,
        )
        .unwrap();
        std::fs::write(
            cat.join("Pack.stickerpack/Contents.json"),
            r#"{"stickers":[{"filename":"1.sticker"}]}"#,
        )
        .unwrap();
        let icon = cat.join("Icon.stickersiconset");
        std::fs::create_dir_all(&icon).unwrap();
        image::RgbaImage::from_pixel(58, 58, image::Rgba([1, 2, 3, 255]))
            .save(icon.join("s.png"))
            .unwrap();
        image::RgbaImage::from_pixel(120, 90, image::Rgba([1, 2, 3, 255]))
            .save(icon.join("m.png"))
            .unwrap();
        std::fs::write(
            icon.join("Contents.json"),
            r#"{"images":[{"filename":"s.png","idiom":"iphone","scale":"2x","size":"29x29"},{"filename":"m.png","idiom":"iphone","scale":"2x","size":"60x45"}]}"#,
        )
        .unwrap();
        let out = compile(&Options {
            catalogs: vec![cat],
            output_dir: dir.join("out"),
            platform: "iphoneos".into(),
            deployment_target: "15.0".into(),
            app_icon: Some("Icon".into()),
            accent_color: None,
            widget_background_color: None,
            target_devices: vec!["iphone".into()],
        })
        .unwrap();
        assert!(out.unsupported.is_empty(), "{:?}", out.unsupported);
        assert_eq!(out.images, vec!["Pack/1".to_string()]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
