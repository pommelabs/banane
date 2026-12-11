//! Turns preprocessed Metal source into C++ clang can compile, and reads
//! what the C++ can't carry: entry points, their `[[attributes]]`, and the
//! address spaces of their buffers.
//!
//! The rewrite works on tokens of `clang -E` output and edits the text in
//! place, so line markers survive and clang's diagnostics point into the
//! original files:
//!
//! - `[[attribute]]` groups are read and removed.
//! - `device`, `thread` and (in types) `constant`/`threadgroup` are
//!   removed; program-scope `constant` variables and kernel-scope
//!   `threadgroup` variables become statics in marked sections, which
//!   banane moves to AIR's address spaces 2 and 3.
//! - `vertex`, `fragment` and `kernel` functions become ordinary inline
//!   functions, each called from a generated `extern "C"` wrapper whose
//!   arguments are AIR's: stage-in structs are taken apart into one
//!   argument per member and results are returned through one pointer per
//!   output, which `air` turns into AIR's return struct.
//! - `float4(xy, 0, 1)` and the like become `__metal::make<float4>(...)`.
//! - `1.0h` literals become `(half)1.0`.
//!
//! Attribute arguments (buffer indices are often enum constants) and type
//! sizes are evaluated by clang: they are emitted as `__air_probe_N`
//! globals and read back from the IR.

use anyhow::{bail, Context, Result};

#[derive(Clone, Debug, PartialEq)]
pub enum TokKind {
    Ident,
    Number,
    Str,
    Punct,
}

#[derive(Clone, Debug)]
pub struct Tok {
    pub kind: TokKind,
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub line: u32,
}

pub fn lex(src: &str) -> Vec<Tok> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1u32;
    let mut line_start = true;
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            line_start = true;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Preprocessor lines (line markers, #pragma) are left alone.
        if line_start && c == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        line_start = false;
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 2;
            continue;
        }
        let start = i;
        let kind = if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            TokKind::Ident
        } else if c.is_ascii_digit()
            || (c == b'.' && b.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            i += 1;
            while i < b.len() {
                let d = b[i];
                if d.is_ascii_alphanumeric()
                    || d == b'.'
                    || d == b'_'
                    || ((d == b'+' || d == b'-') && matches!(b[i - 1], b'e' | b'E' | b'p' | b'P'))
                {
                    i += 1;
                } else {
                    break;
                }
            }
            TokKind::Number
        } else if c == b'"' || c == b'\'' {
            i += 1;
            while i < b.len() && b[i] != c {
                if b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            i += 1;
            TokKind::Str
        } else {
            i += 1;
            TokKind::Punct
        };
        out.push(Tok {
            kind,
            text: src[start..i.min(b.len())].to_string(),
            start,
            end: i.min(b.len()),
            line,
        });
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attr {
    pub name: String,
    /// The raw text of each argument.
    pub args: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Fragment,
    Kernel,
}

/// One AIR argument of an entry point.
#[derive(Clone, Debug)]
pub enum ArgKind {
    /// `[[buffer(n)]]`: address space 1 (device) or 2 (constant).
    Buffer {
        space: u32,
        writable: bool,
        by_ref: bool,
    },
    /// `[[threadgroup(n)]]`.
    Threadgroup,
    /// `[[texture(n)]]`; `ty` is the AIR spelling (`texture2d<half, sample>`)
    /// and `handle` the AIR struct (`struct._texture_2d_t`).
    Texture {
        ty: String,
        access: String,
        handle: String,
    },
    Sampler,
    /// A built-in input such as `[[vertex_id]]`.
    Builtin {
        attr: Attr,
    },
    /// One member of a `[[stage_in]]` struct.
    StageIn {
        member: String,
        attrs: Vec<Attr>,
    },
}

#[derive(Clone, Debug)]
pub struct Arg {
    pub kind: ArgKind,
    pub name: String,
    /// The type as the source spells it, without qualifiers.
    pub ty: String,
    /// Probe number of the slot index, for buffers, textures, samplers and
    /// threadgroup buffers.
    pub slot_probe: Option<usize>,
    /// Probes of sizeof and alignof the buffer's element type.
    pub size_probe: Option<usize>,
    pub align_probe: Option<usize>,
    /// For a buffer of a struct: each member's name, type, and the probes
    /// of its offset and size (`air.struct_type_info`).
    pub members: Vec<(String, String, usize, usize)>,
}

#[derive(Clone, Debug)]
pub struct Output {
    pub name: String,
    pub ty: String,
    pub attrs: Vec<Attr>,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub stage: Stage,
    pub wrapper: String,
    pub args: Vec<Arg>,
    pub outputs: Vec<Output>,
}

#[derive(Debug)]
pub struct Front {
    pub source: String,
    pub entries: Vec<Entry>,
    /// The expression each probe evaluates, for error messages.
    pub probes: Vec<String>,
}

#[derive(Clone, Debug)]
struct Member {
    name: String,
    ty: String,
    attrs: Vec<Attr>,
}

const SCALARS: &[&str] = &[
    "bool", "char", "uchar", "short", "ushort", "int", "uint", "long", "ulong", "half", "float",
];

fn is_vector_type(s: &str) -> bool {
    let s = s
        .strip_prefix("vector_")
        .or_else(|| s.strip_prefix("simd_"))
        .or_else(|| s.strip_prefix("packed_"))
        .unwrap_or(s);
    let Some(n) = s.chars().last() else {
        return false;
    };
    matches!(n, '2' | '3' | '4') && SCALARS.contains(&&s[..s.len() - 1])
}

/// The AIR spelling of a type name: simd and vector_ aliases to Metal's.
pub fn canonical_type(s: &str) -> String {
    let s = s.trim();
    for p in ["vector_", "simd_", "matrix_"] {
        if let Some(rest) = s.strip_prefix(p) {
            return rest.to_string();
        }
    }
    let s = s.strip_prefix("metal::").unwrap_or(s);
    s.to_string()
}

struct Edits {
    list: Vec<(usize, usize, String)>,
}

impl Edits {
    fn replace(&mut self, start: usize, end: usize, with: impl Into<String>) {
        self.list.push((start, end, with.into()));
    }
    fn apply(mut self, src: &str) -> Result<String> {
        self.list.sort_by_key(|e| (e.0, e.1));
        let mut out = String::with_capacity(src.len() + 1024);
        let mut at = 0;
        for (s, e, w) in self.list {
            if s < at {
                bail!("overlapping source edits at byte {s}");
            }
            out.push_str(&src[at..s]);
            out.push_str(&w);
            // Keep line numbers: clang's diagnostics point into the
            // source through the preprocessor's line markers.
            let lost = src[s..e]
                .matches('\n')
                .count()
                .saturating_sub(w.matches('\n').count());
            out.extend(std::iter::repeat_n('\n', lost));
            at = e;
        }
        out.push_str(&src[at..]);
        Ok(out)
    }
}

fn text(toks: &[Tok]) -> String {
    let mut s = String::new();
    for (i, t) in toks.iter().enumerate() {
        if i > 0 {
            let prev = &toks[i - 1];
            let glue = matches!(
                t.text.as_str(),
                "," | ")" | ">" | ":" | "*" | "&" | "[" | "]" | "("
            ) || matches!(prev.text.as_str(), "(" | "<" | ":" | "[")
                || (t.text == "<" && prev.kind == TokKind::Ident);
            if !glue || t.text == "*" || t.text == "&" {
                s.push(' ');
            }
        }
        s.push_str(&t.text);
    }
    s
}

/// Index of the token matching the opening bracket at `i`.
fn matching(toks: &[Tok], i: usize) -> Option<usize> {
    let open = toks[i].text.as_str();
    let close = match open {
        "(" => ")",
        "[" => "]",
        "{" => "}",
        "<" => ">",
        _ => return None,
    };
    let mut depth = 0i32;
    for (k, t) in toks.iter().enumerate().skip(i) {
        if t.kind != TokKind::Punct {
            continue;
        }
        if t.text == open {
            depth += 1;
        } else if t.text == close {
            depth -= 1;
            if depth == 0 {
                return Some(k);
            }
        } else if open == "<" && (t.text == ";" || t.text == "{" || t.text == ")") {
            return None;
        }
    }
    None
}

/// Parses the inside of `[[ ... ]]` (tokens between the brackets).
fn parse_attrs(toks: &[Tok]) -> Vec<Attr> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if toks[i].kind != TokKind::Ident {
            i += 1;
            continue;
        }
        // Namespaced attributes (clang::xyz) keep only the last part.
        let mut name = toks[i].text.clone();
        while i + 3 < toks.len() + 1
            && toks.get(i + 1).is_some_and(|t| t.text == ":")
            && toks.get(i + 2).is_some_and(|t| t.text == ":")
        {
            i += 3;
            if let Some(t) = toks.get(i) {
                name = t.text.clone();
            }
        }
        let mut args = Vec::new();
        if toks.get(i + 1).is_some_and(|t| t.text == "(") {
            if let Some(close) = matching(toks, i + 1) {
                let mut depth = 0;
                let mut cur = Vec::new();
                for t in &toks[i + 2..close] {
                    match t.text.as_str() {
                        "(" | "[" | "{" => depth += 1,
                        ")" | "]" | "}" => depth -= 1,
                        "," if depth == 0 => {
                            args.push(text(&cur));
                            cur.clear();
                            continue;
                        }
                        _ => {}
                    }
                    cur.push(t.clone());
                }
                if !cur.is_empty() {
                    args.push(text(&cur));
                }
                i = close;
            }
        }
        out.push(Attr { name, args });
        i += 1;
        while i < toks.len() && toks[i].text == "," {
            i += 1;
        }
    }
    out
}

/// A declaration's tokens with `[[...]]` groups taken out, and the
/// attributes those groups held.
fn strip_attrs(toks: &[Tok]) -> (Vec<Tok>, Vec<Attr>) {
    let mut out = Vec::new();
    let mut attrs = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if toks[i].text == "[" && toks.get(i + 1).is_some_and(|t| t.text == "[") {
            if let Some(close) = matching(toks, i) {
                attrs.extend(parse_attrs(&toks[i + 2..close.saturating_sub(1)]));
                i = close + 1;
                continue;
            }
        }
        out.push(toks[i].clone());
        i += 1;
    }
    (out, attrs)
}

/// Splits tokens at top-level commas.
fn split_commas(toks: &[Tok]) -> Vec<Vec<Tok>> {
    let mut out = vec![Vec::new()];
    let mut depth = 0;
    for t in toks {
        match t.text.as_str() {
            "(" | "[" | "{" | "<" => depth += 1,
            ")" | "]" | "}" | ">" => depth -= 1,
            "," if depth == 0 => {
                out.push(Vec::new());
                continue;
            }
            _ => {}
        }
        out.last_mut().unwrap().push(t.clone());
    }
    if out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}

const QUALIFIERS: &[&str] = &[
    "device",
    "constant",
    "thread",
    "threadgroup",
    "const",
    "volatile",
    "restrict",
    "__restrict",
];

/// Reads struct definitions: `struct N { ... };` and
/// `typedef struct [N] { ... } M;`.
fn structs(toks: &[Tok]) -> Vec<(String, Vec<Member>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        if toks[i].text != "struct" || toks[i].kind != TokKind::Ident {
            i += 1;
            continue;
        }
        let typedef = i > 0 && toks[i - 1].text == "typedef";
        let mut j = i + 1;
        let mut name = None;
        if toks.get(j).is_some_and(|t| t.kind == TokKind::Ident) {
            name = Some(toks[j].text.clone());
            j += 1;
        }
        // Skip attributes between the name and the body.
        while toks.get(j).is_some_and(|t| t.text == "[") {
            match matching(toks, j) {
                Some(c) => j = c + 1,
                None => break,
            }
        }
        if !toks.get(j).is_some_and(|t| t.text == "{") {
            i += 1;
            continue;
        }
        let Some(close) = matching(toks, j) else {
            i += 1;
            continue;
        };
        let members = struct_members(&toks[j + 1..close]);
        if typedef {
            if let Some(t) = toks.get(close + 1).filter(|t| t.kind == TokKind::Ident) {
                out.push((t.text.clone(), members.clone()));
            }
        }
        if let Some(n) = name {
            out.push((n, members));
        }
        i = close + 1;
    }
    out
}

fn struct_members(body: &[Tok]) -> Vec<Member> {
    let mut out = Vec::new();
    let mut decl: Vec<Tok> = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let t = &body[i];
        if t.text == "{" {
            // A member function body or nested struct: skip it and the
            // declaration it belongs to.
            if let Some(c) = matching(body, i) {
                i = c + 1;
                if body.get(i).is_some_and(|t| t.text == ";") {
                    i += 1;
                }
                decl.clear();
                continue;
            }
        }
        if t.text == "[" && body.get(i + 1).is_some_and(|t| t.text == "[") {
            if let Some(c) = matching(body, i) {
                decl.extend_from_slice(&body[i..=c]);
                i = c + 1;
                continue;
            }
        }
        if t.text == ";" {
            members_of(&decl, &mut out);
            decl.clear();
        } else {
            decl.push(t.clone());
        }
        i += 1;
    }
    out
}

fn members_of(decl: &[Tok], out: &mut Vec<Member>) {
    if decl.is_empty() {
        return;
    }
    let first = &decl[0].text;
    if matches!(
        first.as_str(),
        "using" | "typedef" | "static" | "friend" | "template" | "public" | "private" | "protected"
    ) {
        return;
    }
    // A member function declaration: an identifier followed by '(' at the
    // top level, outside attributes.
    let (plain, _) = strip_attrs(decl);
    let mut depth = 0;
    for (k, t) in plain.iter().enumerate() {
        match t.text.as_str() {
            "<" => depth += 1,
            ">" => depth -= 1,
            "(" if depth == 0 && k > 0 && plain[k - 1].kind == TokKind::Ident => return,
            _ => {}
        }
    }
    let parts = split_commas(decl);
    let mut ty: Option<String> = None;
    for (n, part) in parts.iter().enumerate() {
        let (toks, attrs) = strip_attrs(part);
        // Drop an initialiser, bit-field width and array suffix.
        let end = toks
            .iter()
            .position(|t| {
                t.text == "="
                    || t.text == "["
                    || t.text == ":" && !toks.iter().any(|x| x.text == "::")
            })
            .unwrap_or(toks.len());
        let toks = &toks[..end];
        let Some(name_at) = toks.iter().rposition(|t| t.kind == TokKind::Ident) else {
            continue;
        };
        if n == 0 {
            let ty_toks: Vec<Tok> = toks[..name_at]
                .iter()
                .filter(|t| !QUALIFIERS.contains(&t.text.as_str()))
                .cloned()
                .collect();
            ty = Some(text(&ty_toks));
        }
        out.push(Member {
            name: toks[name_at].text.clone(),
            ty: ty.clone().unwrap_or_default(),
            attrs,
        });
    }
}

struct Probes {
    list: Vec<String>,
}
impl Probes {
    fn add(&mut self, expr: String) -> usize {
        self.list.push(expr);
        self.list.len() - 1
    }
}

/// The AIR struct for a texture type's handle, and the AIR spelling of the
/// type (`texture2d<half, sample>`), from the source's spelling.
fn texture_info(ty: &str) -> Result<(String, String, String)> {
    let ty = ty.replace("metal::", "");
    let (base, args) = match ty.find('<') {
        Some(p) => (
            ty[..p].trim().to_string(),
            ty[p + 1..ty.rfind('>').unwrap_or(ty.len())].to_string(),
        ),
        None => (ty.trim().to_string(), String::new()),
    };
    let handle = match base.as_str() {
        "texture1d" => "struct._texture_1d_t",
        "texture2d" => "struct._texture_2d_t",
        "texture2d_array" => "struct._texture_2d_array_t",
        "texture3d" => "struct._texture_3d_t",
        "texturecube" => "struct._texture_cube_t",
        "depth2d" => "struct._depth_2d_t",
        _ => bail!("textures of type {base} aren't supported yet"),
    };
    if base != "texture2d" {
        bail!("{base} textures aren't supported yet (only texture2d)");
    }
    let mut parts = args.split(',').map(|s| s.trim().to_string());
    let elem = parts
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "float".into());
    let access = parts
        .next()
        .map(|a| a.trim_start_matches("access::").to_string())
        .unwrap_or_else(|| "sample".into());
    Ok((
        format!("{base}<{elem}, {access}>"),
        access,
        handle.to_string(),
    ))
}

pub fn rewrite(src: &str) -> Result<Front> {
    let toks = lex(src);
    let mut edits = Edits { list: Vec::new() };
    let mut probes = Probes { list: Vec::new() };
    let struct_defs = structs(&toks);
    let find_struct = |name: &str| -> Option<Vec<Member>> {
        let name = name.trim().rsplit("::").next().unwrap_or(name);
        struct_defs
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, m)| m.clone())
    };

    let mut entries = Vec::new();
    let mut generated = String::new();
    // Namespace path at each token, to call entry points by full name.
    let mut ns: Vec<(String, i32)> = Vec::new();
    let mut brace_depth = 0i32;
    let mut paren_depth = 0i32;
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        match t.text.as_str() {
            "{" => brace_depth += 1,
            "}" => {
                brace_depth -= 1;
                if ns.last().is_some_and(|(_, d)| *d == brace_depth) {
                    ns.pop();
                }
            }
            "(" => paren_depth += 1,
            ")" => paren_depth -= 1,
            "namespace" if t.kind == TokKind::Ident => {
                if let (Some(n), Some(b)) = (toks.get(i + 1), toks.get(i + 2)) {
                    if n.kind == TokKind::Ident && b.text == "{" {
                        ns.push((n.text.clone(), brace_depth));
                    }
                }
            }
            _ => {}
        }
        // Entry points.
        let qualifier = match t.text.as_str() {
            "vertex" => Some(Stage::Vertex),
            "fragment" => Some(Stage::Fragment),
            "kernel" => Some(Stage::Kernel),
            _ => None,
        };
        let attr_stage = if t.text == "["
            && toks.get(i + 1).is_some_and(|t| t.text == "[")
            && paren_depth == 0
        {
            match toks.get(i + 2).map(|t| t.text.as_str()) {
                Some("vertex") if toks.get(i + 3).is_some_and(|t| t.text == "]") => {
                    Some(Stage::Vertex)
                }
                Some("fragment") if toks.get(i + 3).is_some_and(|t| t.text == "]") => {
                    Some(Stage::Fragment)
                }
                Some("kernel") if toks.get(i + 3).is_some_and(|t| t.text == "]") => {
                    Some(Stage::Kernel)
                }
                _ => None,
            }
        } else {
            None
        };
        if t.kind == TokKind::Ident && qualifier.is_some() && paren_depth == 0
            || attr_stage.is_some()
        {
            let stage = qualifier.or(attr_stage).unwrap();
            let qual_end = if attr_stage.is_some() { i + 5 } else { i + 1 };
            let entry = parse_entry(&toks, i, qual_end, stage, &find_struct, &mut probes)
                .with_context(|| format!("line {}: reading the entry point", t.line))?;
            if let Some((mut e, name_tok, params_close)) = entry {
                let full =
                    ns.iter().map(|(n, _)| format!("{n}::")).collect::<String>() + &e.user_name;
                edits.replace(
                    t.start,
                    toks[qual_end - 1].end,
                    "static __attribute__((always_inline, nodebug)) inline",
                );
                let _ = name_tok;
                generated.push_str(&e.wrapper_code.replace("@CALL@", &full));
                e.entry.wrapper = format!("__air_entry_{}", e.entry.name);
                entries.push(e.entry);
                // Attributes inside the parameter list are removed below
                // with all others; continue after the name.
                let _ = params_close;
                i = qual_end;
                continue;
            }
        }
        i += 1;
    }

    // Remove every [[...]] group, rewrite address spaces, vector
    // constructors and half literals.
    let mut depth_paren = 0i32;
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        if t.text == "[" && toks.get(i + 1).is_some_and(|x| x.text == "[") {
            if let Some(close) = matching(&toks, i) {
                let inner = parse_attrs(&toks[i + 2..close.saturating_sub(1)]);
                if inner.iter().any(|a| a.name == "function_constant") {
                    bail!("line {}: function constants aren't supported yet", t.line);
                }
                edits.replace(t.start, toks[close].end, " ");
                i = close + 1;
                continue;
            }
        }
        match t.text.as_str() {
            "(" => depth_paren += 1,
            ")" => depth_paren -= 1,
            _ => {}
        }
        if t.kind == TokKind::Ident {
            match t.text.as_str() {
                "device" | "thread" | "threadgroup_imageblock" => edits.replace(t.start, t.end, ""),
                "constant" | "threadgroup" => {
                    let decl = depth_paren == 0 && is_variable_decl(&toks, i);
                    if !decl {
                        edits.replace(t.start, t.end, "");
                    } else {
                        let section = if t.text == "constant" {
                            "__air_constant"
                        } else {
                            "__air_threadgroup"
                        };
                        let stat = if i > 0 && toks[i - 1].text == "static" {
                            ""
                        } else {
                            "static "
                        };
                        let cnst = if t.text == "constant" { "const " } else { "" };
                        edits.replace(
                            t.start,
                            t.end,
                            format!("{stat}{cnst}__attribute__((section(\"{section}\"), used))"),
                        );
                    }
                }
                name if is_vector_type(name) => {
                    let prev = i.checked_sub(1).map(|p| toks[p].text.as_str());
                    let next = toks.get(i + 1).map(|t| t.text.as_str());
                    let qualified = i >= 3
                        && toks[i - 1].text == ":"
                        && toks[i - 2].text == ":"
                        && toks[i - 3].text == "metal";
                    let start = if qualified {
                        toks[i - 3].start
                    } else {
                        t.start
                    };
                    let prev_ok = !matches!(
                        prev,
                        Some("operator") | Some(".") | Some(">") | Some("struct") | Some("typedef")
                    ) && !(prev == Some(":") && !qualified);
                    if prev_ok && next == Some("(") {
                        edits.replace(start, t.end, format!("__metal::make<{name}>"));
                    } else if prev_ok && next == Some("{") {
                        if let Some(c) = matching(&toks, i + 1) {
                            edits.replace(
                                start,
                                toks[i + 1].end,
                                format!("__metal::make<{name}>("),
                            );
                            edits.replace(toks[c].start, toks[c].end, ")");
                        }
                    }
                }
                "vec" if toks.get(i + 1).is_some_and(|x| x.text == "<") => {
                    if let Some(c) = matching(&toks, i + 1) {
                        if toks.get(c + 1).is_some_and(|x| x.text == "(") {
                            let inner = &src[toks[i + 1].end..toks[c].start];
                            edits.replace(
                                t.start,
                                toks[c].end,
                                format!("__metal::make<metal::vec<{inner}>>"),
                            );
                            i = c + 1;
                            continue;
                        }
                    }
                }
                _ => {}
            }
        }
        if t.kind == TokKind::Number {
            let s = &t.text;
            if (s.ends_with('h') || s.ends_with('H'))
                && !s.starts_with("0x")
                && !s.starts_with("0X")
            {
                edits.replace(t.start, t.end, format!("((half){})", &s[..s.len() - 1]));
            }
        }
        i += 1;
    }

    let mut source = edits.apply(src)?;
    source.push_str("\n# 1 \"<banane metal entry points>\"\n");
    source.push_str(&generated);
    for (n, p) in probes.list.iter().enumerate() {
        source.push_str(&format!(
            "extern \"C\" __attribute__((used)) const long __air_probe_{n} = (long)({p});\n"
        ));
    }
    Ok(Front {
        source,
        entries,
        probes: probes.list,
    })
}

/// Whether the `constant`/`threadgroup` token at `i` starts a variable
/// declaration (rather than qualifying a pointer or reference type).
fn is_variable_decl(toks: &[Tok], i: usize) -> bool {
    let prev = i.checked_sub(1).map(|p| toks[p].text.as_str());
    let at_start = matches!(
        prev,
        None | Some(";")
            | Some("{")
            | Some("}")
            | Some("static")
            | Some(">")
            | Some("constexpr")
            | Some(":")
    );
    if !at_start {
        return false;
    }
    let mut depth = 0;
    for t in &toks[i + 1..] {
        match t.text.as_str() {
            "<" => depth += 1,
            ">" => depth -= 1,
            "*" | "&" if depth == 0 => return false,
            "=" | ";" | "[" | "(" | "{" | "," if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

struct ParsedEntry {
    entry: Entry,
    user_name: String,
    wrapper_code: String,
}

#[allow(clippy::type_complexity)]
fn parse_entry(
    toks: &[Tok],
    qual: usize,
    after_qual: usize,
    stage: Stage,
    find_struct: &dyn Fn(&str) -> Option<Vec<Member>>,
    probes: &mut Probes,
) -> Result<Option<(ParsedEntry, usize, usize)>> {
    // The function name is the identifier before the first '(' at depth 0.
    let mut j = after_qual;
    let mut angle = 0;
    let open = loop {
        let Some(t) = toks.get(j) else {
            return Ok(None);
        };
        match t.text.as_str() {
            "<" => angle += 1,
            ">" => angle -= 1,
            "(" if angle == 0 => break j,
            ";" | "{" | "}" => return Ok(None),
            _ => {}
        }
        j += 1;
    };
    if open == 0 || toks[open - 1].kind != TokKind::Ident {
        return Ok(None);
    }
    let name_at = open - 1;
    let user_name = toks[name_at].text.clone();
    let (ret_toks, fn_attrs) = strip_attrs(&toks[after_qual..name_at]);
    let ret_ty = text(
        &ret_toks
            .iter()
            .filter(|t| !QUALIFIERS.contains(&t.text.as_str()))
            .cloned()
            .collect::<Vec<_>>(),
    );
    let Some(close) = matching(toks, open) else {
        bail!("unbalanced parentheses in {user_name}");
    };
    // Only definitions (a body follows) are entry points.
    let mut k = close + 1;
    while k < toks.len() && toks[k].text != "{" && toks[k].text != ";" {
        k += 1;
    }
    if toks.get(k).map(|t| t.text.as_str()) != Some("{") {
        return Ok(None);
    }
    let _ = qual;
    let mut name = user_name.clone();
    for a in &fn_attrs {
        if a.name == "host_name" {
            if let Some(n) = a.args.first() {
                name = n.trim_matches('"').to_string();
            }
        }
    }

    let mut args = Vec::new();
    // Wrapper parameters and how the call passes each user parameter.
    let mut wparams: Vec<String> = Vec::new();
    let mut call_args: Vec<String> = Vec::new();
    let mut prelude = String::new();
    let params = split_commas(&toks[open + 1..close]);
    let params: Vec<Vec<Tok>> =
        if params.len() == 1 && params[0].len() == 1 && params[0][0].text == "void" {
            Vec::new()
        } else {
            params
        };
    for (pi, p) in params.iter().enumerate() {
        let (ptoks, attrs) = strip_attrs(p);
        // Drop a default argument.
        let end = ptoks
            .iter()
            .position(|t| t.text == "=")
            .unwrap_or(ptoks.len());
        let ptoks = &ptoks[..end];
        let (pname, ty_toks) = match ptoks.last() {
            Some(t) if t.kind == TokKind::Ident && ptoks.len() > 1 => {
                (t.text.clone(), &ptoks[..ptoks.len() - 1])
            }
            _ => (format!("__arg{pi}"), ptoks),
        };
        let has = |q: &str| ty_toks.iter().any(|t| t.text == q);
        let space = if has("device") {
            Some(1)
        } else if has("constant") {
            Some(2)
        } else if has("threadgroup") {
            Some(3)
        } else {
            None
        };
        let is_ptr = has("*");
        let is_ref = has("&");
        let base: Vec<Tok> = ty_toks
            .iter()
            .filter(|t| !QUALIFIERS.contains(&t.text.as_str()) && t.text != "*" && t.text != "&")
            .cloned()
            .collect();
        let base_ty = text(&base);
        let attr = attrs.first().cloned();
        let wname = format!("__a{pi}");
        let Some(attr) = attr else {
            bail!("parameter {pname} of {user_name} has no attribute such as [[buffer(n)]]");
        };
        let slot = |probes: &mut Probes| -> Result<usize> {
            let e = attr
                .args
                .first()
                .with_context(|| format!("[[{}]] needs an index", attr.name))?;
            Ok(probes.add(e.clone()))
        };
        match attr.name.as_str() {
            "buffer" | "threadgroup" => {
                let space = if attr.name == "threadgroup" {
                    3
                } else {
                    space.unwrap_or(1)
                };
                if !is_ptr && !is_ref {
                    bail!("buffer parameter {pname} of {user_name} must be a pointer or reference");
                }
                let writable = space != 2 && !has("const");
                let slot_probe = slot(probes)?;
                let size = probes.add(format!("sizeof({base_ty})"));
                let align = probes.add(format!("alignof({base_ty})"));
                let mut members = Vec::new();
                let atomic_of = canonical_type(&base_ty)
                    .strip_prefix("atomic_")
                    .map(str::to_string)
                    .or_else(|| {
                        canonical_type(&base_ty)
                            .strip_prefix("atomic<")
                            .and_then(|t| t.strip_suffix('>'))
                            .map(|t| t.trim().to_string())
                    });
                let mut arg_ty = canonical_type(&base_ty);
                if let Some(t) = atomic_of {
                    let off = probes.add("0".to_string());
                    let sz = probes.add(format!("sizeof({base_ty})"));
                    members.push(("__s".to_string(), t, off, sz));
                    arg_ty = "metal::_atomic".to_string();
                } else if let Some(ms) = find_struct(&base_ty) {
                    for m in ms {
                        let (mn, mt) = (m.name.clone(), canonical_type(&m.ty));
                        let off = probes.add(format!("__builtin_offsetof({base_ty}, {mn})"));
                        let sz = probes.add(format!("sizeof((({base_ty} *)0)->{mn})"));
                        members.push((mn, mt, off, sz));
                    }
                }
                wparams.push(format!("{base_ty} *{wname}"));
                call_args.push(if is_ref {
                    format!("*{wname}")
                } else {
                    wname.clone()
                });
                args.push(Arg {
                    kind: if attr.name == "threadgroup" {
                        ArgKind::Threadgroup
                    } else {
                        ArgKind::Buffer {
                            space,
                            writable,
                            by_ref: is_ref,
                        }
                    },
                    name: pname,
                    ty: arg_ty,
                    slot_probe: Some(slot_probe),
                    size_probe: Some(size),
                    align_probe: Some(align),
                    members,
                });
            }
            "texture" => {
                let (air_ty, access, handle) = texture_info(&base_ty)?;
                let slot_probe = slot(probes)?;
                wparams.push(format!("decltype({base_ty}::h) {wname}"));
                call_args.push(format!("{base_ty}{{{wname}}}"));
                args.push(Arg {
                    kind: ArgKind::Texture {
                        ty: air_ty.clone(),
                        access,
                        handle,
                    },
                    name: pname,
                    ty: air_ty,
                    slot_probe: Some(slot_probe),
                    size_probe: None,
                    align_probe: None,
                    members: vec![],
                });
            }
            "sampler" => {
                let slot_probe = slot(probes)?;
                wparams.push(format!("decltype(metal::sampler::h) {wname}"));
                call_args.push(format!("metal::sampler{{{wname}}}"));
                args.push(Arg {
                    kind: ArgKind::Sampler,
                    name: pname,
                    ty: "sampler".into(),
                    slot_probe: Some(slot_probe),
                    size_probe: None,
                    align_probe: None,
                    members: vec![],
                });
            }
            "stage_in" => {
                let members = find_struct(&base_ty)
                    .with_context(|| format!("can't find the definition of struct {base_ty} ([[stage_in]] of {user_name})"))?;
                let var = format!("__si{pi}");
                prelude.push_str(&format!("  {base_ty} {var};\n"));
                for (mi, m) in members.iter().enumerate() {
                    // Vertex-only outputs aren't fragment inputs.
                    if stage == Stage::Fragment
                        && m.attrs.iter().any(|a| {
                            matches!(
                                a.name.as_str(),
                                "point_size"
                                    | "clip_distance"
                                    | "render_target_array_index"
                                    | "viewport_array_index"
                            )
                        })
                    {
                        continue;
                    }
                    let w = format!("{wname}_{mi}");
                    wparams.push(format!("decltype({base_ty}::{}) {w}", m.name));
                    prelude.push_str(&format!("  {var}.{} = {w};\n", m.name));
                    args.push(Arg {
                        kind: ArgKind::StageIn {
                            member: m.name.clone(),
                            attrs: m.attrs.clone(),
                        },
                        name: m.name.clone(),
                        ty: canonical_type(&m.ty),
                        slot_probe: None,
                        size_probe: None,
                        align_probe: None,
                        members: vec![],
                    });
                }
                call_args.push(var);
            }
            _ => {
                if is_ptr || is_ref {
                    bail!(
                        "parameter {pname} of {user_name}: [[{}]] on a pointer",
                        attr.name
                    );
                }
                wparams.push(format!("{base_ty} {wname}"));
                call_args.push(wname.clone());
                args.push(Arg {
                    kind: ArgKind::Builtin { attr: attr.clone() },
                    name: pname,
                    ty: canonical_type(&base_ty),
                    slot_probe: None,
                    size_probe: None,
                    align_probe: None,
                    members: vec![],
                });
            }
        }
    }

    // Outputs.
    let mut outputs = Vec::new();
    let mut out_params = Vec::new();
    let mut epilogue = String::new();
    let call = format!("@CALL@({})", call_args.join(", "));
    let body = if ret_ty == "void" {
        if stage != Stage::Kernel {
            // A vertex function may return nothing (rasterisation off).
        }
        format!("  {call};\n")
    } else if let Some(members) = find_struct(&ret_ty) {
        for (mi, m) in members.iter().enumerate() {
            let w = format!("__o{mi}");
            out_params.push(format!("decltype({ret_ty}::{}) *{w}", m.name));
            epilogue.push_str(&format!("  *{w} = __r.{};\n", m.name));
            outputs.push(Output {
                name: m.name.clone(),
                ty: canonical_type(&m.ty),
                attrs: m.attrs.clone(),
            });
        }
        format!("  {ret_ty} __r = {call};\n{epilogue}")
    } else {
        out_params.push(format!("{ret_ty} *__o0"));
        let attr = match stage {
            Stage::Vertex => Attr {
                name: "position".into(),
                args: vec![],
            },
            _ => Attr {
                name: "color".into(),
                args: vec!["0".into()],
            },
        };
        let mut attrs: Vec<Attr> = fn_attrs
            .iter()
            .filter(|a| a.name != "host_name")
            .cloned()
            .collect();
        if attrs.is_empty() {
            attrs.push(attr);
        }
        outputs.push(Output {
            name: String::new(),
            ty: canonical_type(&ret_ty),
            attrs,
        });
        format!("  *__o0 = {call};\n")
    };
    let mut all_params = out_params;
    all_params.extend(wparams);
    let wrapper_code = format!(
        "extern \"C\" void __air_entry_{name}({}) {{\n{prelude}{body}}}\n",
        all_params.join(", ")
    );
    Ok(Some((
        ParsedEntry {
            entry: Entry {
                name,
                stage,
                wrapper: String::new(),
                args,
                outputs,
            },
            user_name,
            wrapper_code,
        },
        name_at,
        close,
    )))
}
