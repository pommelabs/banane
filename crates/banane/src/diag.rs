//! Turning compiler and linker output into gaps.

use build_gaps::{component_for_header, component_for_symbol, Gap, Kind};

/// Classifies clang diagnostics into gaps. Only errors that point at the SDK
/// surface are classified; ordinary mistakes in the user's code are not gaps,
/// but are still reported as a generic compile failure by the caller.
pub fn gaps_from_clang(stderr: &str, tool: &str, source: &str) -> Vec<Gap> {
    let mut gaps = Vec::new();
    for line in stderr.lines() {
        let Some((loc, msg)) = line
            .split_once(": error: ")
            .or_else(|| line.split_once(": fatal error: "))
        else {
            continue;
        };
        let gap = if let Some(h) = between(msg, "'", "' file not found") {
            Some(Gap::new(
                Kind::MissingHeader,
                tool,
                "compile",
                &component_for_header(&h),
                &h,
                msg,
            ))
        } else if let Some(m) = msg
            .strip_prefix("module '")
            .and_then(|r| r.split('\'').next())
        {
            Some(Gap::new(
                Kind::MissingHeader,
                tool,
                "compile",
                &format!("cerise:{m}"),
                &format!("module {m}"),
                msg,
            ))
        } else if let Some(c) = between(msg, "cannot find interface declaration for '", "'") {
            Some(Gap::new(
                Kind::MissingDeclaration,
                tool,
                "compile",
                &component_for_symbol(&c),
                &format!("class {c}"),
                msg,
            ))
        } else if let Some(t) = between(msg, "unknown type name '", "'") {
            Some(Gap::new(
                Kind::MissingDeclaration,
                tool,
                "compile",
                &component_for_symbol(&t),
                &format!("type {t}"),
                msg,
            ))
        } else if let Some(i) = between(msg, "use of undeclared identifier '", "'") {
            // Only SDK-looking names: user typos are not SDK gaps.
            let comp = component_for_symbol(&i);
            (comp != "cerise").then(|| {
                Gap::new(
                    Kind::MissingDeclaration,
                    tool,
                    "compile",
                    &comp,
                    &format!("identifier {i}"),
                    msg,
                )
            })
        } else if msg.starts_with("no visible @interface for '")
            || msg.starts_with("no known class method for selector")
            || msg.starts_with("property '")
        {
            let class = between(msg, "for '", "'")
                .or_else(|| between(msg, "on object of type '", "'"))
                .unwrap_or_default();
            let sel = between(msg, "selector '", "'")
                .or_else(|| between(msg, "property '", "'"))
                .unwrap_or_default();
            let class = class.trim_end_matches(" *").to_string();
            let comp = component_for_symbol(&class);
            (comp != "cerise").then(|| {
                Gap::new(
                    Kind::MissingDeclaration,
                    tool,
                    "compile",
                    &comp,
                    &format!("{class} {sel}"),
                    msg,
                )
            })
        } else {
            None
        };
        if let Some(g) = gap {
            gaps.push(g.with_location(if loc.is_empty() {
                source.to_string()
            } else {
                loc.to_string()
            }));
        }
    }
    gaps
}

/// Classifies `ld64.lld` output into gaps.
pub fn gaps_from_linker(stderr: &str, tool: &str) -> Vec<Gap> {
    let mut gaps = Vec::new();
    for line in stderr.lines() {
        if let Some(sym) = line.split("undefined symbol: ").nth(1) {
            let sym = sym.trim().to_string();
            gaps.push(Gap::new(
                Kind::MissingSymbol,
                tool,
                "link",
                &component_for_symbol(&sym),
                &sym,
                line.trim(),
            ));
        } else if let Some(lib) = between(line, "unable to locate framework '", "'") {
            gaps.push(Gap::new(
                Kind::MissingSymbol,
                tool,
                "link",
                &format!("cerise:{lib}"),
                &format!("framework {lib}"),
                line.trim(),
            ));
        } else if let Some(lib) = line.split("library not found for -l").nth(1) {
            let lib = lib.trim();
            gaps.push(Gap::new(
                Kind::MissingSymbol,
                tool,
                "link",
                &format!("cerise:lib{lib}"),
                &format!("library {lib}"),
                line.trim(),
            ));
        }
    }
    gaps
}

fn between(s: &str, start: &str, end: &str) -> Option<String> {
    let i = s.find(start)? + start.len();
    if end.is_empty() {
        return None;
    }
    let j = s[i..].find(end)? + i;
    Some(s[i..j].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_clang_errors() {
        let err = "/p/ViewController.m:3:9: fatal error: 'UIKit/UIStackView.h' file not found\n\
                   /p/ViewController.m:9:5: error: use of undeclared identifier 'UIStackView'\n\
                   /p/ViewController.m:10:5: error: use of undeclared identifier 'myTypo'\n\
                   /p/ViewController.m:11:5: error: no visible @interface for 'UILabel' declares the selector 'setAdjustsFontSizeToFitWidth:'";
        let gaps = gaps_from_clang(err, "xcodebuild", "ViewController.m");
        assert_eq!(gaps.len(), 3);
        assert_eq!(gaps[0].subject, "UIKit/UIStackView.h");
        assert_eq!(gaps[0].component, "cerise:UIKit");
        assert_eq!(gaps[1].subject, "identifier UIStackView");
        assert_eq!(gaps[2].subject, "UILabel setAdjustsFontSizeToFitWidth:");
    }

    #[test]
    fn classifies_linker_errors() {
        let err = "ld64.lld: error: undefined symbol: _OBJC_CLASS_$_UIStackView\n>>> referenced by ViewController.o\n";
        let gaps = gaps_from_linker(err, "xcodebuild");
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].component, "cerise:UIKit");
        assert_eq!(gaps[0].subject, "_OBJC_CLASS_$_UIStackView");
    }
}
