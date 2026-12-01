//! Structured build-failure records ("gaps").
//!
//! Each failure banane hits is reported as one JSON object per line. The
//! `fingerprint` is stable across runs and machines: it hashes the tool, the
//! kind of failure and a normalised subject (a header path, a symbol name, a
//! feature name), never file paths from the build machine or line numbers. Two
//! apps that hit the same missing UIKit class get the same fingerprint, so
//! gaps can be deduplicated and tracked to a fix.
//!
//! Records are appended to the file named by `BANANE_GAPS_FILE` when it is set.
//! The schema version is in every record so consumers can evolve with it.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;

pub const SCHEMA: &str = "banane.gap/1";

/// What kind of failure this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// A header the SDK does not provide.
    MissingHeader,
    /// An identifier, type, class or method the SDK headers do not declare.
    MissingDeclaration,
    /// A symbol the SDK link stubs do not export.
    MissingSymbol,
    /// Something banane itself does not support yet.
    UnsupportedFeature,
    /// A project or input file banane could not understand.
    UnreadableInput,
    /// A tool failed in a way not classified above.
    ToolFailure,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::MissingHeader => "missing-header",
            Kind::MissingDeclaration => "missing-declaration",
            Kind::MissingSymbol => "missing-symbol",
            Kind::UnsupportedFeature => "unsupported-feature",
            Kind::UnreadableInput => "unreadable-input",
            Kind::ToolFailure => "tool-failure",
        }
    }
}

/// One gap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    pub schema: String,
    pub fingerprint: String,
    pub kind: Kind,
    /// The banane tool that hit it, e.g. `xcodebuild`, `actool`.
    pub tool: String,
    /// The build step, e.g. `compile`, `link`, `process-info-plist`.
    pub phase: String,
    /// Where the fix most likely belongs, e.g. `cerise:UIKit`, `banane:actool`.
    pub component: String,
    /// The normalised thing that is missing or unsupported.
    pub subject: String,
    /// The original diagnostic, for humans.
    pub message: String,
    /// Optional location in the user's project (not part of the fingerprint).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

impl Gap {
    pub fn new(
        kind: Kind,
        tool: &str,
        phase: &str,
        component: &str,
        subject: &str,
        message: &str,
    ) -> Gap {
        Gap {
            schema: SCHEMA.to_string(),
            fingerprint: fingerprint(kind, tool, component, subject),
            kind,
            tool: tool.to_string(),
            phase: phase.to_string(),
            component: component.to_string(),
            subject: subject.to_string(),
            message: message.to_string(),
            location: None,
        }
    }

    pub fn with_location(mut self, location: impl Into<String>) -> Gap {
        self.location = Some(location.into());
        self
    }

    pub fn to_json_line(&self) -> String {
        serde_json::to_string(self).expect("gap serialises")
    }
}

/// The stable fingerprint: first 16 hex digits of SHA-256 over the identity fields.
pub fn fingerprint(kind: Kind, tool: &str, component: &str, subject: &str) -> String {
    let mut h = Sha256::new();
    for part in [SCHEMA, kind.as_str(), tool, component, subject] {
        h.update(part.as_bytes());
        h.update([0u8]);
    }
    let d = h.finalize();
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Guesses the cerise framework an Objective-C class or C symbol belongs to
/// from its prefix. Returns `cerise` when it cannot tell.
pub fn component_for_symbol(symbol: &str) -> String {
    let name = symbol
        .trim_start_matches("_OBJC_CLASS_$_")
        .trim_start_matches("_OBJC_METACLASS_$_")
        .trim_start_matches('_');
    let fw = if name.starts_with("UI") {
        "UIKit"
    } else if name.starts_with("NS") {
        "Foundation"
    } else if name.starts_with("CG") {
        "CoreGraphics"
    } else if name.starts_with("CF") || name.starts_with("_CF") {
        "CoreFoundation"
    } else if name.starts_with("CA") {
        "QuartzCore"
    } else if name.starts_with("objc_") || name.starts_with("sel_") || name.starts_with("class_") {
        "libobjc"
    } else if name.starts_with("dispatch_") {
        "libdispatch"
    } else {
        return "cerise".into();
    };
    format!("cerise:{fw}")
}

/// Guesses the component for a header path like `UIKit/UIStackView.h`.
pub fn component_for_header(header: &str) -> String {
    match header.split_once('/') {
        Some((fw, _)) if fw.chars().next().is_some_and(|c| c.is_ascii_uppercase()) => {
            format!("cerise:{fw}")
        }
        _ => "cerise:libc".into(),
    }
}

/// Appends gaps to `BANANE_GAPS_FILE` if it is set. Errors writing are ignored:
/// gap reporting must never be the reason a build fails.
pub fn record(gaps: &[Gap]) {
    let Ok(path) = std::env::var("BANANE_GAPS_FILE") else {
        return;
    };
    if gaps.is_empty() || path.is_empty() {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        for g in gaps {
            let _ = writeln!(f, "{}", g.to_json_line());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_and_ignores_message_and_location() {
        let a = Gap::new(
            Kind::MissingSymbol,
            "xcodebuild",
            "link",
            "cerise:UIKit",
            "_OBJC_CLASS_$_UIStackView",
            "x",
        )
        .with_location("/home/a/App.m");
        let b = Gap::new(
            Kind::MissingSymbol,
            "xcodebuild",
            "link",
            "cerise:UIKit",
            "_OBJC_CLASS_$_UIStackView",
            "y",
        );
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.fingerprint.len(), 16);
        let c = Gap::new(
            Kind::MissingSymbol,
            "xcodebuild",
            "link",
            "cerise:UIKit",
            "_OBJC_CLASS_$_UIImageView",
            "x",
        );
        assert_ne!(a.fingerprint, c.fingerprint);
    }

    #[test]
    fn guesses_components() {
        assert_eq!(
            component_for_symbol("_OBJC_CLASS_$_UIStackView"),
            "cerise:UIKit"
        );
        assert_eq!(component_for_symbol("_NSLog"), "cerise:Foundation");
        assert_eq!(
            component_for_symbol("_CGRectGetMaxX"),
            "cerise:CoreGraphics"
        );
        assert_eq!(component_for_header("UIKit/UIStackView.h"), "cerise:UIKit");
        assert_eq!(component_for_header("pthread.h"), "cerise:libc");
    }

    #[test]
    fn serialises_kind_in_kebab_case() {
        let g = Gap::new(
            Kind::MissingHeader,
            "xcodebuild",
            "compile",
            "cerise:UIKit",
            "UIKit/UIStackView.h",
            "m",
        );
        assert!(g.to_json_line().contains("\"kind\":\"missing-header\""));
    }
}
