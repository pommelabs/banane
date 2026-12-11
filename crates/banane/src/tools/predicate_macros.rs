//! Foundation's `#Predicate` and `#Expression` macros, for
//! `banane-preview-macros`.
//!
//! The Swift toolchains' FoundationMacros plugin is swift-foundation's
//! open-source build. It names `FoundationEssentials` in its expansions,
//! a module only swift-corelibs-foundation has, and it rejects the
//! functions only Apple's Foundation supports (`localizedStandardContains`
//! and the others). cerise's Foundation declares the macros with
//! `#externalMacro(module: "FoundationMacros", ...)`, as Apple's does, and
//! banane passes swiftc `-load-plugin-executable <this tool>#FoundationMacros`,
//! so this expansion is used instead.
//!
//! It is the expansion swift-foundation's `PredicateMacro.swift` produces
//! for Apple's Foundation (`FOUNDATION_FRAMEWORK`): the closure's body
//! becomes a tree of `PredicateExpressions.build_*` calls, and the
//! predicate is `Foundation.Predicate<Input...>(closure)`. Every expression
//! the rewrite leaves as it is (a closure parameter, a captured value, a
//! literal) becomes `build_Arg(expression)`. Optional chaining, `if`,
//! `switch` and `do` bodies aren't supported here.

use anyhow::{bail, Context, Result};
use serde_json::Value;

pub const MACROS: &[&str] = &["PredicateMacro", "ExpressionMacro"];

pub fn expand(m: &Value) -> Result<String> {
    let type_name = m["macro"]["typeName"].as_str().unwrap_or("");
    let kind = match type_name {
        "PredicateMacro" => "Predicate",
        "ExpressionMacro" => "Expression",
        _ => bail!("unknown macro {type_name}"),
    };
    let source = m["syntax"]["source"].as_str().unwrap_or("");
    expand_source(kind, source)
}

fn expand_source(kind: &str, source: &str) -> Result<String> {
    let toks = tokenize(source)?;
    let mut p = Parser {
        toks: &toks,
        pos: 0,
        src: source,
    };
    // `#Predicate<Generic, Args> { closure }`
    p.expect_punct("#")?;
    p.expect_ident()?;
    let generics = if p.at_op("<") {
        let start = p.toks[p.pos].start;
        let end = p.skip_generic_clause()?;
        source[start..end].to_string()
    } else {
        String::new()
    };
    if p.at_punct("(") {
        bail!("#{kind} macro expansion requires a trailing closure");
    }
    let closure = p.parse_closure().context("parsing the closure")?;
    if p.pos != p.toks.len() {
        bail!("unexpected text after the closure");
    }
    let body = rewrite_closure(&closure, source, kind)?;
    Ok(format!("Foundation.{kind}{generics}({body})"))
}

// MARK: - Tokens

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    /// A number, string or other literal: its text.
    Literal,
    /// An operator: one or more of the operator characters.
    Op(String),
    /// Punctuation: ( ) [ ] { } , : . # \ and `?`/`!` written straight
    /// after an expression (postfix).
    Punct(&'static str),
}

#[derive(Debug, Clone)]
struct Token {
    tok: Tok,
    start: usize,
    end: usize,
    /// Whitespace comes straight before it.
    space_before: bool,
}

const OP_CHARS: &[u8] = b"=-+!*%<>&|^~?/.";

fn tokenize(s: &str) -> Result<Vec<Token>> {
    let b = s.as_bytes();
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0;
    let mut space = true;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            space = true;
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            space = true;
            continue;
        }
        if b[i..].starts_with(b"/*") {
            let mut depth = 0;
            while i < b.len() {
                if b[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            space = true;
            continue;
        }
        let start = i;
        let prev_is_expr_end = out.last().is_some_and(|t| {
            matches!(
                t.tok,
                Tok::Ident(_) | Tok::Literal | Tok::Punct(")") | Tok::Punct("]") | Tok::Punct("}")
            ) || matches!(t.tok, Tok::Punct("!") | Tok::Punct("?"))
        });
        let tok = if c == b'"' || c == b'#' && b.get(i + 1) == Some(&b'"') {
            i = skip_string(b, i)?;
            Tok::Literal
        } else if c.is_ascii_digit() {
            while i < b.len()
                && (b[i].is_ascii_alphanumeric()
                    || b[i] == b'_'
                    || b[i] == b'.' && b.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
            {
                i += 1;
            }
            Tok::Literal
        } else if c.is_ascii_alphabetic() || c == b'_' || c == b'$' || c >= 0x80 {
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] >= 0x80) {
                i += 1;
            }
            Tok::Ident(s[start..i].to_string())
        } else if c == b'`' {
            i += 1;
            while i < b.len() && b[i] != b'`' {
                i += 1;
            }
            i += 1;
            Tok::Ident(s[start + 1..i - 1].to_string())
        } else if (c == b'?' || c == b'!')
            && !space
            && prev_is_expr_end
            && !b.get(i + 1).is_some_and(|n| *n == b'=' || *n == b'?')
        {
            i += 1;
            Tok::Punct(if c == b'?' { "?" } else { "!" })
        } else if c == b'.' && !b.get(i + 1).is_some_and(|n| *n == b'.') {
            i += 1;
            Tok::Punct(".")
        } else if OP_CHARS.contains(&c) {
            // `.` only continues an operator that starts with one (`...`).
            let dots = c == b'.';
            while i < b.len() && OP_CHARS.contains(&b[i]) && (dots || b[i] != b'.') {
                i += 1;
            }
            Tok::Op(s[start..i].to_string())
        } else {
            i += 1;
            Tok::Punct(match c {
                b'(' => "(",
                b')' => ")",
                b'[' => "[",
                b']' => "]",
                b'{' => "{",
                b'}' => "}",
                b',' => ",",
                b':' => ":",
                b'#' => "#",
                b'\\' => "\\",
                b';' => ";",
                b'@' => "@",
                _ => bail!("unexpected character {:?}", c as char),
            })
        };
        out.push(Token {
            tok,
            start,
            end: i,
            space_before: space,
        });
        space = false;
    }
    Ok(out)
}

/// The end of the string literal at `i` (`"..."`, `"""..."""` or a raw
/// `#"..."#`), past interpolations.
fn skip_string(b: &[u8], mut i: usize) -> Result<usize> {
    let mut hashes = 0;
    while b.get(i) == Some(&b'#') {
        hashes += 1;
        i += 1;
    }
    let multi = b[i..].starts_with(b"\"\"\"");
    i += if multi { 3 } else { 1 };
    let close: Vec<u8> = {
        let mut v = if multi {
            b"\"\"\"".to_vec()
        } else {
            b"\"".to_vec()
        };
        v.extend(std::iter::repeat_n(b'#', hashes));
        v
    };
    while i < b.len() {
        if b[i] == b'\\' && b[i + 1..].starts_with(&vec![b'#'; hashes]) {
            let j = i + 1 + hashes;
            if b.get(j) == Some(&b'(') {
                // An interpolation: skip to its closing parenthesis.
                let mut depth = 0;
                let mut k = j;
                while k < b.len() {
                    match b[k] {
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        b'"' => k = skip_string(b, k)? - 1,
                        _ => {}
                    }
                    k += 1;
                }
                i = k + 1;
            } else {
                i = j + 1;
            }
            continue;
        }
        if b[i..].starts_with(&close) {
            return Ok(i + close.len());
        }
        i += 1;
    }
    bail!("unterminated string literal")
}

// MARK: - Syntax

#[derive(Debug)]
enum Expr {
    /// A name, literal, or anything else the rewrite leaves as it is
    /// (and so wraps in `build_Arg`): its source range.
    Leaf(usize, usize),
    Nil,
    Member(Box<Expr>, String),
    Call {
        base: Option<Box<Expr>>,
        name: String,
        args: Vec<(Option<String>, Expr)>,
        trailing: Option<Closure>,
    },
    Subscript(Box<Expr>, Vec<(Option<String>, Expr)>),
    Prefix(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    ForceUnwrap(Box<Expr>),
    Cast {
        expr: Box<Expr>,
        kind: &'static str,
        ty: String,
    },
    Closure(Closure),
    /// `\.a.b` (only as an argument).
    KeyPath(Vec<String>),
}

#[derive(Debug)]
struct Closure {
    /// The signature, `in` included, as written; empty for `$0` closures.
    signature: String,
    /// Typed parameters: (name, type) for each, when written with types.
    typed_params: Vec<(String, String)>,
    body: Box<Expr>,
}

struct Parser<'a> {
    toks: &'a [Token],
    pos: usize,
    src: &'a str,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|t| &t.tok)
    }
    fn at_punct(&self, p: &str) -> bool {
        matches!(self.peek(), Some(Tok::Punct(q)) if *q == p)
    }
    fn at_op(&self, o: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(q)) if q == o)
    }
    fn at_ident(&self, name: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(q)) if q == name)
    }
    fn expect_punct(&mut self, p: &str) -> Result<()> {
        if !self.at_punct(p) {
            bail!("expected '{p}'");
        }
        self.pos += 1;
        Ok(())
    }
    fn expect_ident(&mut self) -> Result<String> {
        match self.peek() {
            Some(Tok::Ident(s)) => {
                let s = s.clone();
                self.pos += 1;
                Ok(s)
            }
            _ => bail!("expected a name"),
        }
    }
    fn start(&self) -> usize {
        self.toks.get(self.pos).map_or(self.src.len(), |t| t.start)
    }
    fn prev_end(&self) -> usize {
        self.toks[self.pos - 1].end
    }

    /// Skips `<...>` starting at the current `<` (which may be lexed
    /// together with other characters, as in `<E>`), returning the end.
    fn skip_generic_clause(&mut self) -> Result<usize> {
        let mut depth: i32 = 0;
        while let Some(t) = self.toks.get(self.pos) {
            if let Tok::Op(o) = &t.tok {
                for ch in o.chars() {
                    match ch {
                        '<' => depth += 1,
                        '>' => depth -= 1,
                        _ => {}
                    }
                }
            }
            self.pos += 1;
            if depth <= 0 {
                return Ok(t.end);
            }
        }
        bail!("unterminated generic argument clause")
    }

    fn parse_closure(&mut self) -> Result<Closure> {
        self.expect_punct("{")?;
        // A signature is everything up to `in`, if the closure has one.
        let mut signature = String::new();
        let mut typed_params = Vec::new();
        let mut depth = 0;
        let mut k = self.pos;
        let mut has_in = false;
        while let Some(t) = self.toks.get(k) {
            match &t.tok {
                Tok::Punct("(") | Tok::Punct("[") | Tok::Punct("{") => depth += 1,
                Tok::Punct(")") | Tok::Punct("]") => depth -= 1,
                Tok::Punct("}") => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                Tok::Ident(s) if s == "in" && depth == 0 => {
                    has_in = true;
                    break;
                }
                _ => {}
            }
            // Only names, commas, parentheses, colons and types can come
            // before `in`; anything else means there's no signature.
            if depth == 0
                && matches!(t.tok, Tok::Op(_) | Tok::Literal)
                && !matches!(&t.tok, Tok::Op(o) if o == "->" || o == "<" || o == ">")
            {
                break;
            }
            k += 1;
        }
        if has_in {
            let start = self.start();
            let sig_toks = &self.toks[self.pos..k];
            signature = format!("{} in", &self.src[start..self.toks[k - 1].end]);
            // `(a: A, b: B)`: wrap the types in PredicateExpressions.Variable.
            if matches!(sig_toks.first().map(|t| &t.tok), Some(Tok::Punct("("))) {
                let inner = &self.src[sig_toks[0].end..sig_toks.last().unwrap().start];
                for param in split_top_level(inner) {
                    if let Some((name, ty)) = param.split_once(':') {
                        typed_params.push((name.trim().to_string(), ty.trim().to_string()));
                    }
                }
                if !typed_params.is_empty() {
                    signature = format!(
                        "({}) in",
                        typed_params
                            .iter()
                            .map(|(n, t)| format!(
                                "{n}: Foundation.PredicateExpressions.Variable<{t}>"
                            ))
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
            }
            self.pos = k + 1;
        }
        if self.at_ident("return") {
            self.pos += 1;
        }
        let body = self.parse_expr()?;
        if !self.at_punct("}") {
            bail!("a predicate's body may only contain one expression");
        }
        self.pos += 1;
        Ok(Closure {
            signature,
            typed_params,
            body: Box::new(body),
        })
    }

    fn parse_expr(&mut self) -> Result<Expr> {
        let cond = self.parse_binary(0)?;
        if self.at_op("?") {
            self.pos += 1;
            let then = self.parse_expr()?;
            self.expect_punct(":")?;
            let other = self.parse_expr()?;
            return Ok(Expr::Ternary(
                Box::new(cond),
                Box::new(then),
                Box::new(other),
            ));
        }
        Ok(cond)
    }

    fn parse_binary(&mut self, min_prec: u8) -> Result<Expr> {
        let mut lhs = self.parse_prefix()?;
        loop {
            // Casts bind tighter than ?? and comparisons, looser than ranges.
            if (self.at_ident("is") || self.at_ident("as")) && CAST_PREC >= min_prec {
                let is = self.at_ident("is");
                self.pos += 1;
                let kind = if is {
                    "TypeCheck"
                } else if self.at_punct("?") || self.at_op("?") {
                    self.pos += 1;
                    "ConditionalCast"
                } else if self.at_punct("!") || self.at_op("!") {
                    self.pos += 1;
                    "ForceCast"
                } else {
                    "ForceCast"
                };
                let ty = self.parse_type()?;
                lhs = Expr::Cast {
                    expr: Box::new(lhs),
                    kind,
                    ty,
                };
                continue;
            }
            let op = match self.peek() {
                Some(Tok::Op(o)) => o.clone(),
                _ => break,
            };
            let Some(prec) = precedence(&op) else { break };
            if prec < min_prec {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_binary(prec + 1)?;
            lhs = Expr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_type(&mut self) -> Result<String> {
        let start = self.start();
        self.expect_ident()?;
        loop {
            if self.at_punct(".") {
                self.pos += 1;
                self.expect_ident()?;
            } else if matches!(self.peek(), Some(Tok::Op(o)) if o.starts_with('<')) {
                self.skip_generic_clause()?;
            } else if self.at_punct("?") || self.at_punct("!") {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(self.src[start..self.prev_end()].to_string())
    }

    fn parse_prefix(&mut self) -> Result<Expr> {
        if let Some(Tok::Op(o)) = self.peek() {
            if o == "!" || o == "-" {
                let o = o.clone();
                self.pos += 1;
                let e = self.parse_prefix()?;
                return Ok(Expr::Prefix(o, Box::new(e)));
            }
        }
        self.parse_postfix()
    }

    fn parse_args(&mut self, close: &str) -> Result<Vec<(Option<String>, Expr)>> {
        let mut args = Vec::new();
        while !self.at_punct(close) {
            let label = match (self.peek(), self.toks.get(self.pos + 1).map(|t| &t.tok)) {
                (Some(Tok::Ident(l)), Some(Tok::Punct(":"))) => {
                    let l = l.clone();
                    self.pos += 2;
                    Some(l)
                }
                _ => None,
            };
            args.push((label, self.parse_expr()?));
            if self.at_punct(",") {
                self.pos += 1;
            } else if !self.at_punct(close) {
                bail!("expected ',' or '{close}'");
            }
        }
        self.pos += 1;
        Ok(args)
    }

    fn parse_postfix(&mut self) -> Result<Expr> {
        let start = self.start();
        let mut e = self.parse_primary()?;
        loop {
            if self.at_punct(".") {
                self.pos += 1;
                let name = match self.peek() {
                    Some(Tok::Ident(n)) => n.clone(),
                    Some(Tok::Literal) => {
                        self.src[self.toks[self.pos].start..self.toks[self.pos].end].to_string()
                    }
                    _ => bail!("expected a member name"),
                };
                self.pos += 1;
                if self.at_punct("(") && !self.toks[self.pos].space_before {
                    self.pos += 1;
                    let args = self.parse_args(")")?;
                    let trailing = self.trailing_closure()?;
                    e = Expr::Call {
                        base: Some(Box::new(e)),
                        name,
                        args,
                        trailing,
                    };
                } else if let Some(tc) = self.trailing_closure()? {
                    e = Expr::Call {
                        base: Some(Box::new(e)),
                        name,
                        args: vec![],
                        trailing: Some(tc),
                    };
                } else {
                    e = Expr::Member(Box::new(e), name);
                }
            } else if self.at_punct("(") && !self.toks[self.pos].space_before {
                let name = match &e {
                    Expr::Leaf(s, end) => self.src[*s..*end].to_string(),
                    _ => bail!("calling an expression is not supported in this predicate"),
                };
                self.pos += 1;
                let args = self.parse_args(")")?;
                let trailing = self.trailing_closure()?;
                e = Expr::Call {
                    base: None,
                    name,
                    args,
                    trailing,
                };
            } else if self.at_punct("[") && !self.toks[self.pos].space_before {
                self.pos += 1;
                let args = self.parse_args("]")?;
                e = Expr::Subscript(Box::new(e), args);
            } else if self.at_punct("!") {
                self.pos += 1;
                e = Expr::ForceUnwrap(Box::new(e));
            } else if self.at_punct("?") {
                bail!("Optional chaining is not supported here in this predicate. Use the flatMap(_:) function explicitly instead.");
            } else {
                break;
            }
        }
        let _ = start;
        Ok(e)
    }

    fn trailing_closure(&mut self) -> Result<Option<Closure>> {
        if self.at_punct("{") {
            return Ok(Some(self.parse_closure()?));
        }
        Ok(None)
    }

    fn parse_primary(&mut self) -> Result<Expr> {
        let t = self
            .toks
            .get(self.pos)
            .context("expected an expression")?
            .clone();
        match &t.tok {
            Tok::Ident(s) if s == "nil" => {
                self.pos += 1;
                Ok(Expr::Nil)
            }
            Tok::Ident(s)
                if s == "if" || s == "switch" || s == "do" || s == "let" || s == "var" =>
            {
                bail!("'{s}' is not supported in this predicate by banane")
            }
            Tok::Ident(_) | Tok::Literal => {
                self.pos += 1;
                Ok(Expr::Leaf(t.start, t.end))
            }
            Tok::Punct("(") => {
                self.pos += 1;
                let e = self.parse_expr()?;
                if !self.at_punct(")") {
                    bail!("Tuples are not supported in this predicate");
                }
                self.pos += 1;
                Ok(e)
            }
            Tok::Punct("[") => {
                // An array or dictionary literal: left as it is.
                let mut depth = 0;
                while let Some(t) = self.toks.get(self.pos) {
                    match t.tok {
                        Tok::Punct("[") | Tok::Punct("(") | Tok::Punct("{") => depth += 1,
                        Tok::Punct("]") | Tok::Punct(")") | Tok::Punct("}") => depth -= 1,
                        _ => {}
                    }
                    self.pos += 1;
                    if depth == 0 {
                        break;
                    }
                }
                Ok(Expr::Leaf(t.start, self.prev_end()))
            }
            Tok::Punct("{") => Ok(Expr::Closure(self.parse_closure()?)),
            Tok::Punct("\\") => {
                self.pos += 1;
                let mut parts = Vec::new();
                while self.at_punct(".") {
                    self.pos += 1;
                    parts.push(self.expect_ident()?);
                }
                if parts.is_empty() {
                    bail!("This key path is not supported here in this predicate. Use an explicit closure instead.");
                }
                Ok(Expr::KeyPath(parts))
            }
            Tok::Punct(".") => {
                // `.member` with an implicit base: left as it is.
                self.pos += 1;
                self.expect_ident()?;
                Ok(Expr::Leaf(t.start, self.prev_end()))
            }
            _ => bail!("unexpected '{}'", &self.src[t.start..t.end]),
        }
    }
}

fn split_top_level(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' | '[' | '<' => depth += 1,
            ')' | ']' | '>' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

const CAST_PREC: u8 = 5;

/// Swift's precedence groups, lowest first: || && comparison ?? casts
/// ranges + *.
fn precedence(op: &str) -> Option<u8> {
    Some(match op {
        "||" => 1,
        "&&" => 2,
        "==" | "!=" | "<" | "<=" | ">" | ">=" => 3,
        "??" => 4,
        "..." | "..<" => 6,
        "+" | "-" => 7,
        "*" | "/" | "%" => 8,
        _ => return None,
    })
}

// MARK: - Rewriting

const P: &str = "Foundation.PredicateExpressions";

/// The functions Apple's #Predicate supports: (name, argument labels, the
/// arguments that are closures).
fn known_function(name: &str, labels: &[Option<&str>], trailing: bool) -> bool {
    let n = labels.len() + usize::from(trailing);
    match name {
        "contains" => {
            n == 1
                && (labels
                    .first()
                    .copied()
                    .flatten()
                    .is_none_or(|l| l == "where"))
        }
        "allSatisfy" | "flatMap" | "filter" => {
            n == 1 && labels.first().copied().flatten().is_none()
        }
        "starts" => labels == [Some("with")],
        "min" | "max" => n == 0,
        "localizedStandardContains" | "localizedCompare" | "caseInsensitiveCompare" => {
            labels == [None]
        }
        "evaluate" => labels.iter().all(|l| l.is_none()) && !trailing,
        _ => false,
    }
}

fn rewrite_closure(c: &Closure, src: &str, kind: &str) -> Result<String> {
    let body = arg(&c.body, src, kind)?;
    let _ = &c.typed_params;
    if c.signature.is_empty() {
        Ok(format!("{{\n{body}\n}}"))
    } else {
        Ok(format!("{{ {}\n{body}\n}}", c.signature))
    }
}

/// An argument: the rewritten expression, or `build_Arg(expression)` for
/// what the rewrite leaves as it is.
fn arg(e: &Expr, src: &str, kind: &str) -> Result<String> {
    match e {
        Expr::Leaf(s, end) => Ok(format!("{P}.build_Arg({})", &src[*s..*end])),
        _ => rewrite(e, src, kind),
    }
}

fn rewrite(e: &Expr, src: &str, kind: &str) -> Result<String> {
    let a = |e: &Expr| arg(e, src, kind);
    Ok(match e {
        Expr::Leaf(s, end) => src[*s..*end].to_string(),
        Expr::Nil => format!("{P}.build_NilLiteral()"),
        Expr::Member(base, name) => {
            format!("{P}.build_KeyPath(root: {}, keyPath: \\.{name})", a(base)?)
        }
        Expr::Prefix(op, x) => match op.as_str() {
            "!" => format!("{P}.build_Negation({})", a(x)?),
            "-" => format!("{P}.build_UnaryMinus({})", a(x)?),
            _ => bail!(
                "The '{op}' operator is not supported in this {}",
                kind.to_lowercase()
            ),
        },
        Expr::Binary(op, l, r) => {
            let (l, r) = (a(l)?, a(r)?);
            match op.as_str() {
                "==" => format!("{P}.build_Equal(lhs: {l}, rhs: {r})"),
                "!=" => format!("{P}.build_NotEqual(lhs: {l}, rhs: {r})"),
                "<" => format!("{P}.build_Comparison(lhs: {l}, rhs: {r}, op: .lessThan)"),
                "<=" => format!("{P}.build_Comparison(lhs: {l}, rhs: {r}, op: .lessThanOrEqual)"),
                ">" => format!("{P}.build_Comparison(lhs: {l}, rhs: {r}, op: .greaterThan)"),
                ">=" => {
                    format!("{P}.build_Comparison(lhs: {l}, rhs: {r}, op: .greaterThanOrEqual)")
                }
                "||" => format!("{P}.build_Disjunction(lhs: {l}, rhs: {r})"),
                "&&" => format!("{P}.build_Conjunction(lhs: {l}, rhs: {r})"),
                "+" => format!("{P}.build_Arithmetic(lhs: {l}, rhs: {r}, op: .add)"),
                "-" => format!("{P}.build_Arithmetic(lhs: {l}, rhs: {r}, op: .subtract)"),
                "*" => format!("{P}.build_Arithmetic(lhs: {l}, rhs: {r}, op: .multiply)"),
                "/" => format!("{P}.build_Division(lhs: {l}, rhs: {r})"),
                "%" => format!("{P}.build_Remainder(lhs: {l}, rhs: {r})"),
                "??" => format!("{P}.build_NilCoalesce(lhs: {l}, rhs: {r})"),
                "..." => format!("{P}.build_ClosedRange(lower: {l}, upper: {r})"),
                "..<" => format!("{P}.build_Range(lower: {l}, upper: {r})"),
                _ => bail!(
                    "The '{op}' operator is not supported in this {}",
                    kind.to_lowercase()
                ),
            }
        }
        Expr::Ternary(c, t, f) => {
            format!("{P}.build_Conditional({}, {}, {})", a(c)?, a(t)?, a(f)?)
        }
        Expr::ForceUnwrap(x) => format!("{P}.build_ForcedUnwrap({})", a(x)?),
        Expr::Cast { expr, kind: k, ty } => format!("{P}.{k}<_, {ty}>({})", a(expr)?),
        Expr::Closure(c) => rewrite_closure(c, src, kind)?,
        Expr::KeyPath(_) => {
            bail!(
                "This key path is not supported here in this {}. Use an explicit closure instead.",
                kind.to_lowercase()
            )
        }
        Expr::Subscript(base, args) => {
            let labels: Vec<_> = args.iter().map(|(l, _)| l.as_deref()).collect();
            if !(labels == [None] || labels == [None, Some("default")]) {
                bail!(
                    "This subscript is not supported in this {}",
                    kind.to_lowercase()
                );
            }
            let mut parts = vec![a(base)?];
            for (l, x) in args {
                let v = a(x)?;
                parts.push(match l {
                    Some(l) => format!("{l}: {v}"),
                    None => v,
                });
            }
            format!("{P}.build_subscript({})", parts.join(", "))
        }
        Expr::Call {
            base,
            name,
            args,
            trailing,
        } => {
            let Some(base) = base else {
                bail!(
                    "Global functions are not supported in this {}",
                    kind.to_lowercase()
                );
            };
            let labels: Vec<_> = args.iter().map(|(l, _)| l.as_deref()).collect();
            if !known_function(name, &labels, trailing.is_some()) {
                let sig = format!(
                    "{name}({})",
                    labels
                        .iter()
                        .map(|l| format!("{}:", l.unwrap_or("_")))
                        .collect::<String>()
                );
                bail!(
                    "The {sig} function is not supported in this {}",
                    kind.to_lowercase()
                );
            }
            let mut parts = vec![a(base)?];
            for (l, x) in args {
                let v = match x {
                    // `contains(where: \.isOn)` becomes a closure.
                    Expr::KeyPath(path) => format!(
                        "{{\n{}\n}}",
                        path.iter()
                            .fold(format!("{P}.build_Arg($0)"), |acc, p| format!(
                                "{P}.build_KeyPath(root: {acc}, keyPath: \\.{p})"
                            ))
                    ),
                    _ => a(x)?,
                };
                parts.push(match l {
                    Some(l) => format!("{l}: {v}"),
                    None => v,
                });
            }
            let call = format!("{P}.build_{name}({})", parts.join(", "));
            match trailing {
                Some(c) => format!("{call} {}", rewrite_closure(c, src, kind)?),
                None => call,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn squash(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn expands_comparisons_and_logic() {
        let out = expand_source(
            "Predicate",
            "#Predicate<E> { $0.name == s && !$0.on || $0.n > 3 }",
        )
        .unwrap();
        assert_eq!(
            squash(&out),
            squash(
                "Foundation.Predicate<E>({
                Foundation.PredicateExpressions.build_Disjunction(lhs: Foundation.PredicateExpressions.build_Conjunction(lhs: Foundation.PredicateExpressions.build_Equal(lhs: Foundation.PredicateExpressions.build_KeyPath(root: Foundation.PredicateExpressions.build_Arg($0), keyPath: \\.name), rhs: Foundation.PredicateExpressions.build_Arg(s)), rhs: Foundation.PredicateExpressions.build_Negation(Foundation.PredicateExpressions.build_KeyPath(root: Foundation.PredicateExpressions.build_Arg($0), keyPath: \\.on))), rhs: Foundation.PredicateExpressions.build_Comparison(lhs: Foundation.PredicateExpressions.build_KeyPath(root: Foundation.PredicateExpressions.build_Arg($0), keyPath: \\.n), rhs: Foundation.PredicateExpressions.build_Arg(3), op: .greaterThan))
                })"
            )
        );
    }

    #[test]
    fn expands_functions_and_named_parameters() {
        let out = expand_source("Predicate", "#Predicate<UTMVirtualMachineEntity> { vm in vm.name.localizedStandardContains(searchValue) }").unwrap();
        assert_eq!(
            squash(&out),
            squash(
                "Foundation.Predicate<UTMVirtualMachineEntity>({ vm in
                Foundation.PredicateExpressions.build_localizedStandardContains(Foundation.PredicateExpressions.build_KeyPath(root: Foundation.PredicateExpressions.build_Arg(vm), keyPath: \\.name), Foundation.PredicateExpressions.build_Arg(searchValue))
                })"
            )
        );
        let out = expand_source(
            "Predicate",
            "#Predicate<A> { (a: A) in a.tags.contains { $0 == \"x\" } }",
        )
        .unwrap();
        assert!(
            out.contains("(a: Foundation.PredicateExpressions.Variable<A>) in"),
            "{out}"
        );
        assert!(out.contains("build_contains(Foundation.PredicateExpressions.build_KeyPath(root: Foundation.PredicateExpressions.build_Arg(a), keyPath: \\.tags)) {"), "{out}");
    }

    #[test]
    fn rejects_unsupported_functions() {
        let e =
            expand_source("Predicate", "#Predicate<E> { $0.name.hasPrefix(\"a\") }").unwrap_err();
        assert!(
            format!("{e:#}").contains("hasPrefix(_:) function is not supported"),
            "{e:#}"
        );
    }
}
