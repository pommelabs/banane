//! Reads the LLVM assembly clang writes (`-S -emit-llvm`) into [`ir`].
//!
//! Only what shader code compiled at -O2 contains is understood:
//! attributes, metadata attachments, comdats and the like are skipped, and
//! named metadata is dropped (banane writes AIR's own).

use crate::ir::*;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    /// `%name` or `%3`.
    Local(String),
    /// `@name`.
    Global(String),
    /// `!name` or `!3` (metadata).
    Meta(String),
    /// `#3` (attribute group).
    Attr,
    Word(String),
    Int(String),
    Str(String),
    Punct(char),
    /// `...`
    Dots,
}

fn lex(src: &str) -> Result<Vec<(Tok, u32)>> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut line = 1u32;
    let mut out = Vec::new();
    let ident = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'$' | b'-');
    let read_name = |i: &mut usize| -> String {
        if b.get(*i) == Some(&b'"') {
            let s = *i + 1;
            *i += 1;
            while *i < b.len() && b[*i] != b'"' {
                *i += 1;
            }
            *i += 1;
            unescape(&src[s..*i - 1])
        } else {
            let s = *i;
            while *i < b.len() && ident(b[*i]) {
                *i += 1;
            }
            src[s..*i].to_string()
        }
    };
    let read_raw = |i: &mut usize| -> String {
        let s = *i + 1;
        *i += 1;
        while *i < b.len() && b[*i] != b'"' {
            *i += 1;
        }
        *i += 1;
        src[s..*i - 1].to_string()
    };
    while i < b.len() {
        let c = b[i];
        match c {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b' ' | b'\t' | b'\r' => i += 1,
            b';' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'%' => {
                i += 1;
                out.push((Tok::Local(read_name(&mut i)), line));
            }
            b'@' => {
                i += 1;
                out.push((Tok::Global(read_name(&mut i)), line));
            }
            b'!' => {
                i += 1;
                if b.get(i) == Some(&b'"') {
                    out.push((Tok::Str(read_raw(&mut i)), line));
                } else {
                    out.push((Tok::Meta(read_name(&mut i)), line));
                }
            }
            b'#' => {
                i += 1;
                read_name(&mut i);
                out.push((Tok::Attr, line));
            }
            b'"' => {
                out.push((Tok::Str(read_raw(&mut i)), line));
            }
            b'.' if src[i..].starts_with("...") => {
                i += 3;
                out.push((Tok::Dots, line));
            }
            b'-' | b'0'..=b'9' => {
                let s = i;
                i += 1;
                while i < b.len()
                    && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'.' | b'+' | b'-' | b'_'))
                {
                    // Stop a label like `5:` at the colon; '-' only follows 'e'.
                    if b[i] == b'-' || b[i] == b'+' {
                        if !matches!(b[i - 1], b'e' | b'E') || src[s..i].starts_with("0x") {
                            break;
                        }
                    }
                    i += 1;
                }
                out.push((Tok::Int(src[s..i].to_string()), line));
            }
            _ if c.is_ascii_alphabetic() || c == b'_' => {
                let s = i;
                while i < b.len() && ident(b[i]) {
                    i += 1;
                }
                let w = &src[s..i];
                // c"..." string constants.
                if w == "c" && b.get(i) == Some(&b'"') {
                    out.push((Tok::Word("c".into()), line));
                    continue;
                }
                out.push((Tok::Word(w.to_string()), line));
            }
            _ => {
                out.push((Tok::Punct(c as char), line));
                i += 1;
            }
        }
    }
    Ok(out)
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        if b[i] == b'\\' && b.get(i + 1) == Some(&b'\\') {
            out.push(b'\\');
            i += 2;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unescape_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 2 < b.len() + 1 {
            if let Some(h) = s.get(i + 1..i + 3) {
                if let Ok(v) = u8::from_str_radix(h, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            if b.get(i + 1) == Some(&b'\\') {
                out.push(b'\\');
                i += 2;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

struct P<'a> {
    toks: &'a [(Tok, u32)],
    at: usize,
    m: Module,
    /// Function names to indices, including ones referenced before they
    /// are declared.
    funcs: HashMap<String, u32>,
    globals: HashMap<String, u32>,
    /// Named struct types seen so far.
    named: HashMap<String, TyId>,
}

/// Per-function name tables while parsing a body.
#[derive(Default)]
struct FnCtx {
    locals: HashMap<String, u32>,
    args: HashMap<String, u32>,
    blocks: HashMap<String, u32>,
    next_block: u32,
    /// Local values used before their definition: name -> placeholder id.
    next_local: u32,
}

impl FnCtx {
    fn local(&mut self, name: &str) -> V {
        if let Some(&a) = self.args.get(name) {
            return V::Arg(a);
        }
        if let Some(&l) = self.locals.get(name) {
            return V::Local(l);
        }
        let id = self.next_local;
        self.next_local += 1;
        self.locals.insert(name.to_string(), id);
        V::Local(id)
    }
    fn block(&mut self, name: &str) -> u32 {
        if let Some(&b) = self.blocks.get(name) {
            return b;
        }
        let id = self.next_block;
        self.next_block += 1;
        self.blocks.insert(name.to_string(), id);
        id
    }
}

pub fn parse(src: &str) -> Result<Module> {
    let toks = lex(src)?;
    let mut p = P {
        toks: &toks,
        at: 0,
        m: Module::default(),
        funcs: HashMap::new(),
        globals: HashMap::new(),
        named: HashMap::new(),
    };
    p.module().map_err(|e| {
        let line = toks.get(p.at).map(|t| t.1).unwrap_or(0);
        e.context(format!("reading clang's LLVM IR, line {line}"))
    })?;
    // Every referenced function must have been declared.
    for f in &p.m.functions {
        if f.ty == u32::MAX {
            bail!("function @{} is used but never declared", f.name);
        }
    }
    Ok(p.m)
}

impl<'a> P<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at).map(|t| &t.0)
    }
    fn peek_at(&self, n: usize) -> Option<&Tok> {
        self.toks.get(self.at + n).map(|t| &t.0)
    }
    fn next(&mut self) -> Result<Tok> {
        let t = self
            .toks
            .get(self.at)
            .map(|t| t.0.clone())
            .ok_or_else(|| anyhow!("unexpected end of input"))?;
        self.at += 1;
        Ok(t)
    }
    fn is_word(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Tok::Word(x)) if x == w)
    }
    fn is_punct(&self, c: char) -> bool {
        matches!(self.peek(), Some(Tok::Punct(x)) if *x == c)
    }
    fn eat_word(&mut self, w: &str) -> bool {
        if self.is_word(w) {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn eat(&mut self, c: char) -> bool {
        if self.is_punct(c) {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, c: char) -> Result<()> {
        if self.eat(c) {
            Ok(())
        } else {
            bail!("expected '{c}', found {:?}", self.peek())
        }
    }
    fn word(&mut self) -> Result<String> {
        match self.next()? {
            Tok::Word(w) => Ok(w),
            t => bail!("expected a keyword, found {t:?}"),
        }
    }
    fn int(&mut self) -> Result<i128> {
        match self.next()? {
            Tok::Int(s) => parse_int(&s),
            t => bail!("expected an integer, found {t:?}"),
        }
    }
    /// Skips a balanced (...) group if one follows.
    fn skip_parens(&mut self) -> Result<()> {
        if !self.is_punct('(') {
            return Ok(());
        }
        let mut depth = 0;
        loop {
            match self.next()? {
                Tok::Punct('(') => depth += 1,
                Tok::Punct(')') => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
    }
    fn skip_line(&mut self) {
        let line = self.toks.get(self.at).map(|t| t.1);
        while let Some(t) = self.toks.get(self.at) {
            if Some(t.1) != line {
                break;
            }
            self.at += 1;
        }
    }

    fn func_id(&mut self, name: &str) -> u32 {
        if let Some(&f) = self.funcs.get(name) {
            return f;
        }
        let id = self.m.functions.len() as u32;
        self.m.functions.push(Function {
            name: name.to_string(),
            ty: u32::MAX,
            ret: 0,
            params: Vec::new(),
            blocks: Vec::new(),
            internal: false,
            next_local: 0,
        });
        self.funcs.insert(name.to_string(), id);
        id
    }

    fn module(&mut self) -> Result<()> {
        while let Some(t) = self.peek().cloned() {
            match t {
                Tok::Word(w) if w == "define" || w == "declare" => self.function()?,
                Tok::Word(w) if w == "attributes" || w == "source_filename" || w == "target" => {
                    // attributes #0 = { ... } may span one line.
                    self.skip_line()
                }
                Tok::Local(name) if matches!(self.peek_at(2), Some(Tok::Word(w)) if w == "type") => {
                    self.at += 3;
                    self.type_def(&name)?;
                }
                Tok::Global(name) => {
                    self.at += 1;
                    self.global(&name)?;
                }
                Tok::Meta(_) => self.skip_line(),
                Tok::Dots => self.skip_line(),
                Tok::Word(w) if w == "$" || w.starts_with('$') => self.skip_line(),
                Tok::Punct('$') => self.skip_line(),
                _ => bail!("unexpected {t:?} at module level"),
            }
        }
        Ok(())
    }

    fn named_struct(&mut self, name: &str) -> TyId {
        if let Some(&t) = self.named.get(name) {
            return t;
        }
        let t = self.m.types.get(Ty::Named(name.to_string()));
        self.named.insert(name.to_string(), t);
        self.m.types.bodies.entry(name.to_string()).or_insert(None);
        t
    }

    fn type_def(&mut self, name: &str) -> Result<()> {
        self.named_struct(name);
        if self.eat_word("opaque") {
            return Ok(());
        }
        let packed = self.eat('<');
        self.expect('{')?;
        let mut fields = Vec::new();
        if !self.eat('}') {
            loop {
                fields.push(self.ty()?);
                if self.eat('}') {
                    break;
                }
                self.expect(',')?;
            }
        }
        if packed {
            self.expect('>')?;
        }
        self.m
            .types
            .bodies
            .insert(name.to_string(), Some((packed, fields)));
        Ok(())
    }

    fn ty(&mut self) -> Result<TyId> {
        let base = match self.next()? {
            Tok::Word(w) => match w.as_str() {
                "void" => self.m.types.void(),
                "half" => self.m.types.get(Ty::Half),
                "float" => self.m.types.get(Ty::Float),
                "double" => self.m.types.get(Ty::Double),
                "label" => self.m.types.get(Ty::Label),
                "metadata" => self.m.types.get(Ty::Metadata),
                "ptr" => {
                    let space = self.addrspace()?;
                    self.m.types.ptr(space)
                }
                w if w.starts_with('i') && w[1..].chars().all(|c| c.is_ascii_digit()) => {
                    self.m.types.int(w[1..].parse()?)
                }
                _ => bail!("unknown type {w}"),
            },
            Tok::Local(name) => self.named_struct(&name),
            Tok::Punct('<') => {
                if self.is_punct('{') {
                    let t = self.struct_body(true)?;
                    self.expect('>')?;
                    t
                } else {
                    let n = self.int()? as u32;
                    self.eat_word("x");
                    let e = self.ty()?;
                    self.expect('>')?;
                    self.m.types.get(Ty::Vector(n, e))
                }
            }
            Tok::Punct('[') => {
                let n = self.int()? as u64;
                self.eat_word("x");
                let e = self.ty()?;
                self.expect(']')?;
                self.m.types.get(Ty::Array(n, e))
            }
            Tok::Punct('{') => {
                self.at -= 1;
                self.struct_body(false)?
            }
            t => bail!("expected a type, found {t:?}"),
        };
        // Function types: ret (params).
        if self.is_punct('(') {
            self.at += 1;
            let mut params = Vec::new();
            let mut vararg = false;
            if !self.eat(')') {
                loop {
                    if self.peek() == Some(&Tok::Dots) {
                        self.at += 1;
                        vararg = true;
                    } else {
                        params.push(self.ty()?);
                    }
                    if self.eat(')') {
                        break;
                    }
                    self.expect(',')?;
                }
            }
            let f = self.m.types.get(Ty::Func {
                ret: base,
                params,
                vararg,
            });
            // `ptr` after a function type is not valid in opaque IR.
            return Ok(f);
        }
        Ok(base)
    }

    fn struct_body(&mut self, packed: bool) -> Result<TyId> {
        self.expect('{')?;
        let mut fields = Vec::new();
        if !self.eat('}') {
            loop {
                fields.push(self.ty()?);
                if self.eat('}') {
                    break;
                }
                self.expect(',')?;
            }
        }
        Ok(self.m.types.get(Ty::Struct { packed, fields }))
    }

    fn addrspace(&mut self) -> Result<u32> {
        if self.eat_word("addrspace") {
            self.expect('(')?;
            let n = self.int()? as u32;
            self.expect(')')?;
            Ok(n)
        } else {
            Ok(0)
        }
    }

    /// Linkage and other keywords before a global's or function's type.
    fn skip_global_keywords(&mut self) -> (bool, u32) {
        let mut internal = false;
        let mut space = 0;
        loop {
            match self.peek() {
                Some(Tok::Word(w)) => match w.as_str() {
                    "internal" | "private" => {
                        internal = true;
                        self.at += 1;
                    }
                    "external"
                    | "dso_local"
                    | "dso_preemptable"
                    | "local_unnamed_addr"
                    | "unnamed_addr"
                    | "hidden"
                    | "protected"
                    | "default"
                    | "linkonce_odr"
                    | "linkonce"
                    | "weak_odr"
                    | "weak"
                    | "available_externally"
                    | "common"
                    | "extern_weak"
                    | "appending"
                    | "thread_local"
                    | "externally_initialized"
                    | "dllimport"
                    | "dllexport"
                    | "fastcc"
                    | "ccc"
                    | "coldcc"
                    | "spir_func"
                    | "spir_kernel"
                    | "noundef"
                    | "zeroext"
                    | "signext"
                    | "inreg"
                    | "noalias"
                    | "nonnull" => {
                        if w == "linkonce_odr" || w == "linkonce" || w == "weak_odr" || w == "weak"
                        {
                            internal = true;
                        }
                        self.at += 1;
                    }
                    "addrspace" => {
                        space = self.addrspace().unwrap_or(0);
                    }
                    _ => break,
                },
                _ => break,
            }
        }
        (internal, space)
    }

    fn global(&mut self, name: &str) -> Result<()> {
        self.expect('=')?;
        let (internal, space) = self.skip_global_keywords();
        let constant = match self.word()?.as_str() {
            "constant" => true,
            "global" => false,
            w => bail!("unsupported global @{name}: {w}"),
        };
        let ty = self.ty()?;
        let mut init = None;
        // Declarations (external) have no initialiser.
        if !self.is_punct(',')
            && !matches!(
                self.peek(),
                Some(Tok::Word(_))
                    | None
                    | Some(Tok::Global(_))
                    | Some(Tok::Local(_))
                    | Some(Tok::Meta(_))
            )
            || self.is_word("zeroinitializer")
            || self.is_word("undef")
            || self.is_word("poison")
            || self.is_word("true")
            || self.is_word("false")
            || self.is_word("null")
            || self.is_word("c")
            || self.is_word("getelementptr")
        {
            init = Some(self.value(ty, None)?);
        }
        let mut align = 0;
        let mut section = None;
        while self.eat(',') {
            match self.next()? {
                Tok::Word(w) if w == "align" => align = self.int()? as u64,
                Tok::Word(w) if w == "section" => {
                    if let Tok::Str(s) = self.next()? {
                        section = Some(unescape(&s));
                    }
                }
                Tok::Meta(_) => {
                    // !dbg !3 and the like.
                    if matches!(self.peek(), Some(Tok::Meta(_))) {
                        self.at += 1;
                    }
                }
                _ => {}
            }
        }
        let id = self.m.globals.len() as u32;
        self.globals.insert(name.to_string(), id);
        self.m.globals.push(Global {
            name: name.to_string(),
            ty,
            space,
            constant,
            init,
            internal,
            align,
            section,
        });
        Ok(())
    }

    /// Skips parameter or return attributes: words, `align N`, `attr(...)`.
    fn skip_attrs(&mut self) -> Result<()> {
        loop {
            match self.peek() {
                Some(Tok::Word(w)) => {
                    let w = w.clone();
                    if matches!(
                        w.as_str(),
                        "true"
                            | "false"
                            | "null"
                            | "undef"
                            | "poison"
                            | "zeroinitializer"
                            | "getelementptr"
                            | "bitcast"
                            | "addrspacecast"
                            | "inttoptr"
                            | "ptrtoint"
                            | "c"
                            | "splat"
                            | "void"
                            | "half"
                            | "bfloat"
                            | "float"
                            | "double"
                            | "ptr"
                            | "label"
                            | "metadata"
                    ) || (w.starts_with('i') && w[1..].parse::<u32>().is_ok())
                    {
                        return Ok(());
                    }
                    self.at += 1;
                    if w == "align" || w == "alignstack" {
                        if matches!(self.peek(), Some(Tok::Int(_))) {
                            self.at += 1;
                        }
                    }
                    self.skip_parens()?;
                }
                Some(Tok::Attr) => self.at += 1,
                _ => return Ok(()),
            }
        }
    }

    fn function(&mut self) -> Result<()> {
        let define = self.word()? == "define";
        let (internal, _) = self.skip_global_keywords();
        self.skip_attrs()?;
        let ret = self.ty()?;
        let name = match self.next()? {
            Tok::Global(n) => n,
            t => bail!("expected a function name, found {t:?}"),
        };
        self.expect('(')?;
        let mut params = Vec::new();
        let mut ctx = FnCtx::default();
        let mut vararg = false;
        if !self.eat(')') {
            loop {
                if self.peek() == Some(&Tok::Dots) {
                    self.at += 1;
                    vararg = true;
                } else {
                    let t = self.ty()?;
                    self.skip_attrs()?;
                    if let Some(Tok::Local(n)) = self.peek().cloned() {
                        self.at += 1;
                        ctx.args.insert(n, params.len() as u32);
                    }
                    params.push(t);
                }
                if self.eat(')') {
                    break;
                }
                self.expect(',')?;
            }
        }
        // Unnamed arguments are numbered %0, %1, ...
        if ctx.args.is_empty() {
            for i in 0..params.len() {
                ctx.args.insert(i.to_string(), i as u32);
            }
        }
        let ty = self.m.types.get(Ty::Func {
            ret,
            params: params.clone(),
            vararg,
        });
        let id = self.func_id(&name);
        {
            let f = &mut self.m.functions[id as usize];
            f.ty = ty;
            f.ret = ret;
            f.params = params.clone();
            f.internal = internal;
        }
        // Function attributes, section, comdat, etc. up to '{' or the
        // next top-level item.
        loop {
            match self.peek() {
                Some(Tok::Punct('{')) if define => break,
                None => break,
                Some(Tok::Word(w)) if (w == "define" || w == "declare" || w == "attributes") => {
                    break
                }
                Some(Tok::Global(_)) | Some(Tok::Meta(_)) if !define => {
                    // a following global or named metadata
                    if matches!(self.peek_at(1), Some(Tok::Punct('='))) {
                        break;
                    }
                    self.at += 1;
                }
                Some(Tok::Local(_)) if !define => break,
                _ => {
                    self.at += 1;
                    self.skip_parens()?;
                }
            }
        }
        if !define {
            return Ok(());
        }
        self.expect('{')?;
        let mut blocks: Vec<Block> = Vec::new();
        // The entry block is numbered after the arguments when unnamed.
        let mut block_names: Vec<u32> = Vec::new();
        let mut unnamed = params.len() as u32;
        let mut cur: Option<u32> = None;
        let mut insts: Vec<(u32, Inst)> = Vec::new();
        loop {
            if self.eat('}') {
                break;
            }
            // A label: `name:` or `5:`
            let label = match (self.peek().cloned(), self.peek_at(1)) {
                (Some(Tok::Int(n)), Some(Tok::Punct(':'))) => Some(n),
                (Some(Tok::Word(n)), Some(Tok::Punct(':'))) => Some(n),
                (Some(Tok::Str(n)), Some(Tok::Punct(':'))) => Some(unescape(&n)),
                _ => None,
            };
            if let Some(l) = label {
                self.at += 2;
                if let Ok(n) = l.parse::<u32>() {
                    unnamed = n + 1;
                }
                let b = ctx.block(&l);
                cur = Some(b);
                block_names.push(b);
                continue;
            }
            if cur.is_none() {
                let n = unnamed.to_string();
                unnamed += 1;
                let b = ctx.block(&n);
                cur = Some(b);
                block_names.push(b);
            }
            // Instruction.
            let mut result = None;
            if let (Some(Tok::Local(n)), Some(Tok::Punct('='))) =
                (self.peek().cloned(), self.peek_at(1))
            {
                self.at += 2;
                if let Ok(k) = n.parse::<u32>() {
                    unnamed = k + 1;
                }
                result = Some(n);
            }
            let inst = self.inst(&mut ctx, result.is_some())?;
            let inst = match result {
                Some(n) => {
                    let V::Local(id) = ctx.local(&n) else {
                        bail!("%{n} is both an argument and an instruction");
                    };
                    Inst {
                        id: Some(id),
                        ..inst
                    }
                }
                None => inst,
            };
            insts.push((cur.unwrap(), inst));
        }
        // Blocks in textual order; renumber block ids to that order.
        let mut order = vec![0u32; ctx.next_block as usize];
        for (i, b) in block_names.iter().enumerate() {
            order[*b as usize] = i as u32;
        }
        if block_names.len() != ctx.next_block as usize {
            bail!("@{name} branches to a block it doesn't define");
        }
        blocks.resize_with(block_names.len(), Block::default);
        for (b, mut inst) in insts {
            renumber_blocks(&mut inst.op, &order);
            blocks[order[b as usize] as usize].insts.push(inst);
        }
        let f = &mut self.m.functions[id as usize];
        f.blocks = blocks;
        f.next_local = ctx.next_local;
        Ok(())
    }

    /// A value of type `ty` (the type has already been read).
    fn value(&mut self, ty: TyId, ctx: Option<&mut FnCtx>) -> Result<Value> {
        let t = self.next()?;
        let v = match t {
            Tok::Local(n) => match ctx {
                Some(c) => c.local(&n),
                None => bail!("%{n} outside a function"),
            },
            Tok::Global(n) => {
                if let Some(&g) = self.globals.get(&n) {
                    V::Global(g)
                } else if self.m.types.is_ptr(ty) && !self.globals.contains_key(&n) {
                    // A function (or a global defined later: globals come
                    // first in clang's output, so treat it as a function).
                    V::Func(self.func_id(&n))
                } else {
                    bail!("unknown global @{n}")
                }
            }
            Tok::Int(s) => {
                if self.m.types.is_float(ty) {
                    V::Const(Const::Float(parse_float(&s, self.m.types.ty(ty))?))
                } else {
                    V::Const(Const::Int(parse_int(&s)? as u128 & mask(&self.m.types, ty)))
                }
            }
            Tok::Word(w) => match w.as_str() {
                "true" => V::Const(Const::Int(1)),
                "false" => V::Const(Const::Int(0)),
                "null" => V::Const(Const::Null),
                "undef" | "poison" => V::Const(Const::Undef),
                "zeroinitializer" => V::Const(Const::Zero),
                "splat" => {
                    self.expect('(')?;
                    let et = self.ty()?;
                    let e = self.value(et, ctx)?;
                    self.expect(')')?;
                    let n = self.m.types.lanes(ty);
                    V::Const(Const::Agg(vec![e; n as usize]))
                }
                "c" => {
                    let Tok::Str(_) = self.peek().cloned().unwrap_or(Tok::Dots) else {
                        bail!("expected a string after c");
                    };
                    // Re-read the raw string for byte escapes.
                    let raw = self.raw_string()?;
                    let i8t = self.m.types.int(8);
                    V::Const(Const::Agg(
                        raw.into_iter()
                            .map(|b| Value::int(i8t, b as i128))
                            .collect(),
                    ))
                }
                "getelementptr" => {
                    let inbounds = self.eat_word("inbounds");
                    while matches!(self.peek(), Some(Tok::Word(w)) if w == "nuw" || w == "nusw" || w == "inrange")
                    {
                        self.at += 1;
                        self.skip_parens()?;
                    }
                    self.expect('(')?;
                    let source = self.ty()?;
                    self.expect(',')?;
                    let bt = self.ty()?;
                    let base = self.value(bt, None)?;
                    let mut indices = Vec::new();
                    while self.eat(',') {
                        self.eat_word("inrange");
                        let it = self.ty()?;
                        indices.push(self.value(it, None)?);
                    }
                    self.expect(')')?;
                    V::Const(Const::Gep {
                        inbounds,
                        source,
                        base: Box::new(base),
                        indices,
                    })
                }
                "bitcast" | "addrspacecast" | "inttoptr" | "ptrtoint" => {
                    self.expect('(')?;
                    let ft = self.ty()?;
                    let from = self.value(ft, None)?;
                    self.eat_word("to");
                    self.ty()?;
                    self.expect(')')?;
                    let op = match w.as_str() {
                        "bitcast" => CastOp::Bitcast,
                        "addrspacecast" => CastOp::AddrSpaceCast,
                        "inttoptr" => CastOp::IntToPtr,
                        _ => CastOp::PtrToInt,
                    };
                    V::Const(Const::Cast(op, Box::new(from)))
                }
                _ => bail!("unsupported constant {w}"),
            },
            Tok::Punct('<') | Tok::Punct('[') | Tok::Punct('{') => {
                let close = match t {
                    Tok::Punct('<') => '>',
                    Tok::Punct('[') => ']',
                    _ => '}',
                };
                let packed_struct = matches!(t, Tok::Punct('<')) && self.is_punct('{');
                if packed_struct {
                    self.at += 1;
                }
                let close = if packed_struct { '}' } else { close };
                let mut elems = Vec::new();
                let mut ctx = ctx;
                if !self.eat(close) {
                    loop {
                        let et = self.ty()?;
                        elems.push(self.value(et, ctx.as_deref_mut())?);
                        if self.eat(close) {
                            break;
                        }
                        self.expect(',')?;
                    }
                }
                if packed_struct {
                    self.expect('>')?;
                }
                V::Const(Const::Agg(elems))
            }
            t => bail!("expected a value, found {t:?}"),
        };
        Ok(Value::new(ty, v))
    }

    fn raw_string(&mut self) -> Result<Vec<u8>> {
        // The lexer unescaped the string lossily; recover bytes from it.
        match self.next()? {
            Tok::Str(s) => Ok(unescape_bytes(&s)),
            t => bail!("expected a string, found {t:?}"),
        }
    }

    fn typed_value(&mut self, ctx: &mut FnCtx) -> Result<Value> {
        let t = self.ty()?;
        self.skip_attrs()?;
        self.value(t, Some(ctx))
    }

    fn label(&mut self, ctx: &mut FnCtx) -> Result<u32> {
        if !self.eat_word("label") {
            bail!("expected a label");
        }
        match self.next()? {
            Tok::Local(n) => Ok(ctx.block(&n)),
            t => bail!("expected a block, found {t:?}"),
        }
    }

    /// Fast-math and wrap flags before an instruction's operands.
    fn flags(&mut self) -> Flags {
        let mut f = 0;
        loop {
            let bit = match self.peek() {
                Some(Tok::Word(w)) => match w.as_str() {
                    "nuw" => 1,
                    "nsw" => 2,
                    "exact" => 1,
                    "fast" => 0xfe,
                    "nnan" => 1 << 1,
                    "ninf" => 1 << 2,
                    "nsz" => 1 << 3,
                    "arcp" => 1 << 4,
                    "contract" => 1 << 5,
                    "afn" => 1 << 6,
                    "reassoc" => 1 << 7,
                    // Newer flags older readers don't know: dropped.
                    "disjoint" | "nneg" | "samesign" | "inbounds" | "nusw" => 0,
                    _ => return f,
                },
                _ => return f,
            };
            f |= bit;
            self.at += 1;
        }
    }

    fn inst(&mut self, ctx: &mut FnCtx, has_result: bool) -> Result<Inst> {
        let void = self.m.types.void();
        let mut tail = false;
        let mut w = self.word()?;
        if w == "tail" || w == "musttail" || w == "notail" {
            tail = w == "tail";
            w = self.word()?;
        }
        let r = |ty: TyId, op: Op| Ok::<Inst, anyhow::Error>(Inst { ty, id: None, op });
        let inst = match w.as_str() {
            "ret" => {
                if self.eat_word("void") {
                    r(void, Op::Ret(None))
                } else {
                    let v = self.typed_value(ctx)?;
                    r(void, Op::Ret(Some(v)))
                }
            }
            "br" => {
                if self.is_word("label") {
                    let b = self.label(ctx)?;
                    r(void, Op::Br(b))
                } else {
                    let c = self.typed_value(ctx)?;
                    self.expect(',')?;
                    let t = self.label(ctx)?;
                    self.expect(',')?;
                    let f = self.label(ctx)?;
                    r(void, Op::CondBr(c, t, f))
                }
            }
            "switch" => {
                let v = self.typed_value(ctx)?;
                self.expect(',')?;
                let d = self.label(ctx)?;
                self.expect('[')?;
                let mut cases = Vec::new();
                while !self.eat(']') {
                    let c = self.typed_value(ctx)?;
                    self.expect(',')?;
                    let b = self.label(ctx)?;
                    cases.push((c, b));
                }
                r(void, Op::Switch(v, d, cases))
            }
            "unreachable" => r(void, Op::Unreachable),
            "fneg" => {
                let f = self.flags();
                let v = self.typed_value(ctx)?;
                r(v.ty, Op::FNeg(f, v))
            }
            "add" | "sub" | "mul" | "udiv" | "sdiv" | "urem" | "srem" | "shl" | "lshr" | "ashr"
            | "and" | "or" | "xor" | "fadd" | "fsub" | "fmul" | "fdiv" | "frem" => {
                let op = match w.as_str() {
                    "add" => BinOp::Add,
                    "sub" => BinOp::Sub,
                    "mul" => BinOp::Mul,
                    "udiv" => BinOp::UDiv,
                    "sdiv" => BinOp::SDiv,
                    "urem" => BinOp::URem,
                    "srem" => BinOp::SRem,
                    "shl" => BinOp::Shl,
                    "lshr" => BinOp::LShr,
                    "ashr" => BinOp::AShr,
                    "and" => BinOp::And,
                    "or" => BinOp::Or,
                    "xor" => BinOp::Xor,
                    "fadd" => BinOp::FAdd,
                    "fsub" => BinOp::FSub,
                    "fmul" => BinOp::FMul,
                    "fdiv" => BinOp::FDiv,
                    _ => BinOp::FRem,
                };
                let f = self.flags();
                let a = self.typed_value(ctx)?;
                self.expect(',')?;
                let b = self.value(a.ty, Some(ctx))?;
                r(a.ty, Op::Bin(op, f, a, b))
            }
            "icmp" | "fcmp" => {
                let f = self.flags();
                let p = self.word()?;
                let pred = if w == "icmp" {
                    match p.as_str() {
                        "eq" => 32,
                        "ne" => 33,
                        "ugt" => 34,
                        "uge" => 35,
                        "ult" => 36,
                        "ule" => 37,
                        "sgt" => 38,
                        "sge" => 39,
                        "slt" => 40,
                        "sle" => 41,
                        _ => bail!("unknown icmp predicate {p}"),
                    }
                } else {
                    match p.as_str() {
                        "false" => 0,
                        "oeq" => 1,
                        "ogt" => 2,
                        "oge" => 3,
                        "olt" => 4,
                        "ole" => 5,
                        "one" => 6,
                        "ord" => 7,
                        "uno" => 8,
                        "ueq" => 9,
                        "ugt" => 10,
                        "uge" => 11,
                        "ult" => 12,
                        "ule" => 13,
                        "une" => 14,
                        "true" => 15,
                        _ => bail!("unknown fcmp predicate {p}"),
                    }
                };
                let a = self.typed_value(ctx)?;
                self.expect(',')?;
                let b = self.value(a.ty, Some(ctx))?;
                let n = self.m.types.lanes(a.ty);
                let i1 = self.m.types.int(1);
                let ty = if n > 1 {
                    self.m.types.get(Ty::Vector(n, i1))
                } else {
                    i1
                };
                r(ty, Op::Cmp(pred, f, a, b))
            }
            "select" => {
                let f = self.flags();
                let _ = f;
                let c = self.typed_value(ctx)?;
                self.expect(',')?;
                let a = self.typed_value(ctx)?;
                self.expect(',')?;
                let b = self.typed_value(ctx)?;
                r(a.ty, Op::Select(c, a, b))
            }
            "phi" => {
                let _ = self.flags();
                let ty = self.ty()?;
                let mut inc = Vec::new();
                loop {
                    self.expect('[')?;
                    let v = self.value(ty, Some(ctx))?;
                    self.expect(',')?;
                    let b = match self.next()? {
                        Tok::Local(n) => ctx.block(&n),
                        t => bail!("expected a block, found {t:?}"),
                    };
                    self.expect(']')?;
                    inc.push((v, b));
                    if !self.eat(',') {
                        break;
                    }
                    if !self.is_punct('[') {
                        // metadata attachment follows
                        self.at -= 1;
                        break;
                    }
                }
                r(ty, Op::Phi(inc))
            }
            "trunc" | "zext" | "sext" | "fptoui" | "fptosi" | "uitofp" | "sitofp" | "fptrunc"
            | "fpext" | "ptrtoint" | "inttoptr" | "bitcast" | "addrspacecast" => {
                let op = match w.as_str() {
                    "trunc" => CastOp::Trunc,
                    "zext" => CastOp::ZExt,
                    "sext" => CastOp::SExt,
                    "fptoui" => CastOp::FpToUi,
                    "fptosi" => CastOp::FpToSi,
                    "uitofp" => CastOp::UiToFp,
                    "sitofp" => CastOp::SiToFp,
                    "fptrunc" => CastOp::FpTrunc,
                    "fpext" => CastOp::FpExt,
                    "ptrtoint" => CastOp::PtrToInt,
                    "inttoptr" => CastOp::IntToPtr,
                    "bitcast" => CastOp::Bitcast,
                    _ => CastOp::AddrSpaceCast,
                };
                let _ = self.flags();
                let v = self.typed_value(ctx)?;
                if !self.eat_word("to") {
                    bail!("expected 'to' in a cast");
                }
                let to = self.ty()?;
                r(to, Op::Cast(op, v))
            }
            "alloca" => {
                let ty = self.ty()?;
                let mut align = 0;
                while self.eat(',') {
                    if self.eat_word("align") {
                        align = self.int()? as u64;
                    } else if matches!(self.peek(), Some(Tok::Meta(_))) {
                        self.at -= 1;
                        break;
                    } else {
                        // array size
                        let c = self.typed_value(ctx)?;
                        if c.as_int() != Some(1) {
                            bail!("alloca of a dynamic array size");
                        }
                    }
                }
                let p = self.m.types.ptr(0);
                r(p, Op::Alloca { ty, align })
            }
            "load" => {
                let volatile = self.eat_word("volatile");
                if self.eat_word("atomic") {
                    bail!("atomic loads aren't supported; use Metal's atomic functions");
                }
                let ty = self.ty()?;
                self.expect(',')?;
                let ptr = self.typed_value(ctx)?;
                let mut align = 0;
                while self.eat(',') {
                    if self.eat_word("align") {
                        align = self.int()? as u64;
                    } else {
                        self.at -= 1;
                        break;
                    }
                }
                r(
                    ty,
                    Op::Load {
                        ptr,
                        align,
                        volatile,
                    },
                )
            }
            "store" => {
                let volatile = self.eat_word("volatile");
                let val = self.typed_value(ctx)?;
                self.expect(',')?;
                let ptr = self.typed_value(ctx)?;
                let mut align = 0;
                while self.eat(',') {
                    if self.eat_word("align") {
                        align = self.int()? as u64;
                    } else {
                        self.at -= 1;
                        break;
                    }
                }
                r(
                    void,
                    Op::Store {
                        val,
                        ptr,
                        align,
                        volatile,
                    },
                )
            }
            "getelementptr" => {
                let mut inbounds = false;
                while let Some(Tok::Word(w)) = self.peek() {
                    match w.as_str() {
                        "inbounds" => inbounds = true,
                        "nuw" | "nusw" => {}
                        _ => break,
                    }
                    self.at += 1;
                }
                let source = self.ty()?;
                self.expect(',')?;
                let ptr = self.typed_value(ctx)?;
                let mut indices = Vec::new();
                while self.eat(',') {
                    if matches!(self.peek(), Some(Tok::Meta(_))) {
                        self.at -= 1;
                        break;
                    }
                    indices.push(self.typed_value(ctx)?);
                }
                // A vector of pointers is not supported; the result is a
                // pointer in the base's address space.
                let ty = ptr.ty;
                r(
                    ty,
                    Op::Gep {
                        inbounds,
                        source,
                        ptr,
                        indices,
                    },
                )
            }
            "extractelement" => {
                let v = self.typed_value(ctx)?;
                self.expect(',')?;
                let i = self.typed_value(ctx)?;
                let e = self.m.types.scalar(v.ty);
                r(e, Op::ExtractElt(v, i))
            }
            "insertelement" => {
                let v = self.typed_value(ctx)?;
                self.expect(',')?;
                let e = self.typed_value(ctx)?;
                self.expect(',')?;
                let i = self.typed_value(ctx)?;
                r(v.ty, Op::InsertElt(v, e, i))
            }
            "shufflevector" => {
                let a = self.typed_value(ctx)?;
                self.expect(',')?;
                let b = self.typed_value(ctx)?;
                self.expect(',')?;
                let mt = self.ty()?;
                let m = self.value(mt, Some(ctx))?;
                let n = self.m.types.lanes(mt);
                let mask: Vec<i32> = match &m.v {
                    V::Const(Const::Agg(e)) => e
                        .iter()
                        .map(|x| x.as_int().map(|n| n as i32).unwrap_or(-1))
                        .collect(),
                    V::Const(Const::Zero) => vec![0; n as usize],
                    V::Const(Const::Undef) => vec![-1; n as usize],
                    _ => bail!("shufflevector with a non-constant mask"),
                };
                let e = self.m.types.scalar(a.ty);
                let ty = self.m.types.get(Ty::Vector(n, e));
                r(ty, Op::Shuffle(a, b, mask))
            }
            "extractvalue" => {
                let v = self.typed_value(ctx)?;
                let mut idx = Vec::new();
                let mut ty = v.ty;
                while self.eat(',') {
                    if !matches!(self.peek(), Some(Tok::Int(_))) {
                        self.at -= 1;
                        break;
                    }
                    let i = self.int()? as u32;
                    ty = self
                        .m
                        .types
                        .element(ty, i as u64)
                        .ok_or_else(|| anyhow!("extractvalue index out of range"))?;
                    idx.push(i);
                }
                r(ty, Op::ExtractVal(v, idx))
            }
            "insertvalue" => {
                let a = self.typed_value(ctx)?;
                self.expect(',')?;
                let e = self.typed_value(ctx)?;
                let mut idx = Vec::new();
                while self.eat(',') {
                    if !matches!(self.peek(), Some(Tok::Int(_))) {
                        self.at -= 1;
                        break;
                    }
                    idx.push(self.int()? as u32);
                }
                r(a.ty, Op::InsertVal(a, e, idx))
            }
            "call" => {
                let flags = self.flags();
                // calling convention and return attributes
                self.skip_attrs()?;
                let ret = self.ty()?;
                let callee = match self.next()? {
                    Tok::Global(n) => self.func_id(&n),
                    t => bail!("indirect calls aren't supported (calling {t:?})"),
                };
                self.expect('(')?;
                let mut args = Vec::new();
                if !self.eat(')') {
                    loop {
                        args.push(self.typed_value(ctx)?);
                        if self.eat(')') {
                            break;
                        }
                        self.expect(',')?;
                    }
                }
                // Function attributes after the call (#3).
                while matches!(self.peek(), Some(Tok::Attr)) {
                    self.at += 1;
                }
                let ret = match self.m.types.ty(ret) {
                    Ty::Func { ret, .. } => *ret,
                    _ => ret,
                };
                r(
                    ret,
                    Op::Call {
                        callee,
                        args,
                        flags,
                        tail,
                    },
                )
            }
            "freeze" => {
                // freeze x is x for our purposes (older readers lack it).
                let v = self.typed_value(ctx)?;
                let ty = v.ty;
                // Represent as a no-op bitcast; `lower` folds it away.
                r(ty, Op::Cast(CastOp::Bitcast, v))
            }
            "fence" | "atomicrmw" | "cmpxchg" => {
                bail!("LLVM {w} instructions aren't supported; use Metal's atomic functions")
            }
            _ => bail!("unsupported instruction {w}"),
        }?;
        // Metadata attachments: , !name !N
        while self.is_punct(',') && matches!(self.peek_at(1), Some(Tok::Meta(_))) {
            self.at += 2;
            if matches!(self.peek(), Some(Tok::Meta(_))) {
                self.at += 1;
            } else if self.is_punct('{') {
                // inline metadata node
                let mut d = 0;
                loop {
                    match self.next()? {
                        Tok::Punct('{') => d += 1,
                        Tok::Punct('}') => {
                            d -= 1;
                            if d == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        if has_result && inst.ty == void {
            bail!("a void instruction has a name");
        }
        Ok(inst)
    }
}

fn renumber_blocks(op: &mut Op, order: &[u32]) {
    let f = |b: &mut u32| *b = order[*b as usize];
    match op {
        Op::Br(b) => f(b),
        Op::CondBr(_, t, e) => {
            f(t);
            f(e);
        }
        Op::Switch(_, d, cases) => {
            f(d);
            for (_, b) in cases {
                f(b);
            }
        }
        Op::Phi(inc) => {
            for (_, b) in inc {
                f(b);
            }
        }
        _ => {}
    }
}

fn mask(types: &Types, ty: TyId) -> u128 {
    match types.ty(types.scalar(ty)) {
        Ty::Int(b) if *b < 128 => (1u128 << b) - 1,
        _ => u128::MAX,
    }
}

fn parse_int(s: &str) -> Result<i128> {
    if let Some(h) = s.strip_prefix("0x") {
        return Ok(u128::from_str_radix(h, 16)? as i128);
    }
    s.parse::<i128>()
        .with_context(|| format!("bad integer {s}"))
}

/// A float constant's bits at its type's width. LLVM writes floats as
/// decimal when exact, else as 0x + the double's bits; halves as 0xH....
fn parse_float(s: &str, ty: &Ty) -> Result<u64> {
    let as_double = if let Some(h) = s.strip_prefix("0xH") {
        let bits = u16::from_str_radix(h, 16)?;
        return Ok(match ty {
            Ty::Half => bits as u64,
            _ => bail!("half literal for {ty:?}"),
        });
    } else if let Some(h) = s.strip_prefix("0x") {
        f64::from_bits(u64::from_str_radix(h, 16)?)
    } else {
        s.parse::<f64>().with_context(|| format!("bad float {s}"))?
    };
    Ok(match ty {
        Ty::Double => as_double.to_bits(),
        Ty::Float => (as_double as f32).to_bits() as u64,
        Ty::Half => f32_to_f16(as_double as f32) as u64,
        _ => bail!("float literal for {ty:?}"),
    })
}

pub fn f32_to_f16(f: f32) -> u16 {
    let x = f.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xff) as i32;
    let man = x & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (man | 0x80_0000) >> (1 - e);
        let round = (m >> 13) + ((m >> 12) & 1);
        return sign | round as u16;
    }
    let mut h = (sign as u32) | ((e as u32) << 10) | (man >> 13);
    // round to nearest even
    let rest = man & 0x1fff;
    if rest > 0x1000 || (rest == 0x1000 && (h & 1) == 1) {
        h += 1;
    }
    h as u16
}
