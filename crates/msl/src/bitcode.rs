//! Writes a typed-pointer module as LLVM bitcode, the form AIR takes.
//!
//! Apple's Metal compiler still writes typed pointers (`float
//! addrspace(1)*`, `%struct._texture_2d_t addrspace(1)*`) in an otherwise
//! current bitcode layout: an identification block, a version 2 module
//! (relative value ids, names in a string table) and a STRTAB block. This
//! writer produces the same layout from the LLVM bitcode format
//! documentation (<https://llvm.org/docs/BitCodeFormat.html>) and LLVM's
//! record definitions (`LLVMBitCodes.h`, Apache-2.0 with LLVM exceptions).
//! Every record is written unabbreviated except the string table's blob,
//! which the format requires to use an abbreviation.

use crate::ir::*;
use anyhow::{bail, Result};
use std::collections::HashMap;

struct Bits {
    out: Vec<u8>,
    cur: u64,
    n: u32,
}

impl Bits {
    fn new() -> Self {
        Bits {
            out: Vec::new(),
            cur: 0,
            n: 0,
        }
    }
    fn emit(&mut self, v: u64, width: u32) {
        debug_assert!(width <= 32);
        self.cur |= (v & ((1u64 << width) - 1)) << self.n;
        self.n += width;
        while self.n >= 8 {
            self.out.push(self.cur as u8);
            self.cur >>= 8;
            self.n -= 8;
        }
    }
    fn vbr(&mut self, mut v: u64, width: u32) {
        let hi = 1u64 << (width - 1);
        while v >= hi {
            self.emit((v & (hi - 1)) | hi, width);
            v >>= width - 1;
        }
        self.emit(v, width);
    }
    fn align32(&mut self) {
        if self.n > 0 {
            self.emit(0, 8 - self.n);
        }
        while !self.out.len().is_multiple_of(4) {
            self.out.push(0);
        }
    }
}

/// A bitstream with nested blocks.
struct Writer {
    b: Bits,
    /// (abbrev width, offset of the block's length word) per open block.
    stack: Vec<(u32, usize)>,
    width: u32,
}

const ENTER_SUBBLOCK: u64 = 1;
const END_BLOCK: u64 = 0;
const DEFINE_ABBREV: u64 = 2;
const UNABBREV_RECORD: u64 = 3;

impl Writer {
    fn new() -> Self {
        Writer {
            b: Bits::new(),
            stack: Vec::new(),
            width: 2,
        }
    }
    fn enter(&mut self, id: u64, width: u32) {
        self.b.emit(ENTER_SUBBLOCK, self.width);
        self.b.vbr(id, 8);
        self.b.vbr(width as u64, 4);
        self.b.align32();
        let at = self.b.out.len();
        self.b.out.extend_from_slice(&[0; 4]);
        self.stack.push((self.width, at));
        self.width = width;
    }
    fn exit(&mut self) {
        self.b.emit(END_BLOCK, self.width);
        self.b.align32();
        let (w, at) = self.stack.pop().unwrap();
        let words = ((self.b.out.len() - at - 4) / 4) as u32;
        self.b.out[at..at + 4].copy_from_slice(&words.to_le_bytes());
        self.width = w;
    }
    fn record(&mut self, code: u64, ops: &[u64]) {
        self.b.emit(UNABBREV_RECORD, self.width);
        self.b.vbr(code, 6);
        self.b.vbr(ops.len() as u64, 6);
        for &o in ops {
            self.b.vbr(o, 6);
        }
    }
    fn record_str(&mut self, code: u64, s: &str) {
        let ops: Vec<u64> = s.bytes().map(|b| b as u64).collect();
        self.record(code, &ops);
    }
    /// Defines abbreviation 4 as [literal code, blob] in the current block
    /// and writes `blob` with it.
    fn blob_record(&mut self, code: u64, blob: &[u8]) {
        self.b.emit(DEFINE_ABBREV, self.width);
        self.b.vbr(2, 5);
        self.b.emit(1, 1); // literal
        self.b.vbr(code, 8);
        self.b.emit(0, 1);
        self.b.emit(5, 3); // blob
        self.b.emit(4, self.width);
        self.b.vbr(blob.len() as u64, 6);
        self.b.align32();
        self.b.out.extend_from_slice(blob);
        while !self.b.out.len().is_multiple_of(4) {
            self.b.out.push(0);
        }
    }
}

// Block ids.
const MODULE_BLOCK: u64 = 8;
const CONSTANTS_BLOCK: u64 = 11;
const FUNCTION_BLOCK: u64 = 12;
const IDENTIFICATION_BLOCK: u64 = 13;
const METADATA_BLOCK: u64 = 15;
const TYPE_BLOCK: u64 = 17;
const STRTAB_BLOCK: u64 = 23;

/// Named metadata to write: (name, nodes), where nodes are built from
/// [`Md`].
#[derive(Clone, Debug)]
pub enum Md {
    Str(String),
    /// A constant or global value.
    Value(Value),
    Node(Vec<Option<Md>>),
}

/// A module's metadata: named lists of nodes.
pub type NamedMd = Vec<(String, Vec<Md>)>;

struct Enc<'a> {
    m: &'a Module,
    /// Type id in the type table, by ir TyId.
    tmap: HashMap<TyId, u64>,
    tlist: Vec<TyId>,
    /// Module-level values: globals, then functions, then constants.
    nglobals: u64,
    consts: Vec<(TyId, Const)>,
    const_ids: HashMap<String, u64>,
}

fn const_key(ty: TyId, c: &Const) -> String {
    format!("{ty}:{c:?}")
}

impl<'a> Enc<'a> {
    fn type_id(&self, t: TyId) -> u64 {
        self.tmap[&t]
    }

    fn add_type(&mut self, t: TyId) -> Result<()> {
        if self.tmap.contains_key(&t) {
            return Ok(());
        }
        let ty = self.m.types.ty(t).clone();
        // Element types come before the types made of them. A pointer to a
        // named struct may come first: the reader allows forward references
        // to structs, which is how recursive structs are written.
        match &ty {
            Ty::TPtr(p, _) => {
                if !matches!(self.m.types.ty(*p), Ty::Named(_)) {
                    self.add_type(*p)?;
                }
            }
            Ty::Ptr(_) => bail!("an opaque pointer reached the bitcode writer"),
            Ty::Vector(_, e) | Ty::Array(_, e) => self.add_type(*e)?,
            Ty::Struct { fields, .. } => {
                for f in fields {
                    self.add_type(*f)?;
                }
            }
            Ty::Named(n) => {
                if let Some(Some((_, fields))) = self.m.types.bodies.get(n) {
                    for f in fields.clone() {
                        self.add_type(f)?;
                    }
                }
            }
            Ty::Func { ret, params, .. } => {
                self.add_type(*ret)?;
                for p in params {
                    self.add_type(*p)?;
                }
            }
            _ => {}
        }
        if self.tmap.contains_key(&t) {
            return Ok(());
        }
        self.tmap.insert(t, self.tlist.len() as u64);
        self.tlist.push(t);
        if let Ty::TPtr(p, _) = &ty {
            self.add_type(*p)?;
        }
        Ok(())
    }

    fn write_types(&self, w: &mut Writer) {
        w.enter(TYPE_BLOCK, 4);
        w.record(1, &[self.tlist.len() as u64]); // NUMENTRY
        for &t in &self.tlist {
            match self.m.types.ty(t) {
                Ty::Void => w.record(2, &[]),
                Ty::Float => w.record(3, &[]),
                Ty::Double => w.record(4, &[]),
                Ty::Label => w.record(5, &[]),
                Ty::Int(b) => w.record(7, &[*b as u64]),
                Ty::TPtr(p, s) => w.record(8, &[self.type_id(*p), *s as u64]),
                Ty::Half => w.record(10, &[]),
                Ty::Array(n, e) => w.record(11, &[*n, self.type_id(*e)]),
                Ty::Vector(n, e) => w.record(12, &[*n as u64, self.type_id(*e)]),
                Ty::Metadata => w.record(16, &[]),
                Ty::Struct { packed, fields } => {
                    let mut ops = vec![*packed as u64];
                    ops.extend(fields.iter().map(|f| self.type_id(*f)));
                    w.record(18, &ops); // STRUCT_ANON
                }
                Ty::Named(n) => {
                    w.record_str(19, n); // STRUCT_NAME
                    match self.m.types.bodies.get(n) {
                        Some(Some((packed, fields))) => {
                            let mut ops = vec![*packed as u64];
                            ops.extend(fields.iter().map(|f| self.type_id(*f)));
                            w.record(20, &ops); // STRUCT_NAMED
                        }
                        _ => w.record(6, &[0]), // OPAQUE
                    }
                }
                Ty::Func {
                    ret,
                    params,
                    vararg,
                } => {
                    let mut ops = vec![*vararg as u64, self.type_id(*ret)];
                    ops.extend(params.iter().map(|p| self.type_id(*p)));
                    w.record(21, &ops);
                }
                Ty::Ptr(_) => unreachable!(),
            }
        }
        w.exit();
    }

    /// Collects the types a value mentions, and its constants.
    fn visit_value_types(&mut self, v: &Value) -> Result<()> {
        self.add_type(v.ty)?;
        if let V::Const(c) = &v.v {
            match c {
                Const::Agg(e) => {
                    for x in e {
                        self.visit_value_types(x)?;
                    }
                }
                Const::Cast(_, x) => self.visit_value_types(x)?,
                Const::Gep {
                    source,
                    base,
                    indices,
                    ..
                } => {
                    self.add_type(*source)?;
                    self.visit_value_types(base)?;
                    for x in indices {
                        self.visit_value_types(x)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Visits each operand of an instruction.
pub fn operands(op: &Op) -> Vec<&Value> {
    match op {
        Op::Bin(_, _, a, b) | Op::Cmp(_, _, a, b) => vec![a, b],
        Op::FNeg(_, a) | Op::Cast(_, a) => vec![a],
        Op::Select(c, a, b) => vec![c, a, b],
        Op::Phi(inc) => inc.iter().map(|(v, _)| v).collect(),
        Op::Alloca { .. } => vec![],
        Op::Load { ptr, .. } => vec![ptr],
        Op::Store { val, ptr, .. } => vec![val, ptr],
        Op::Gep { ptr, indices, .. } => {
            let mut v = vec![ptr];
            v.extend(indices.iter());
            v
        }
        Op::ExtractElt(a, b) => vec![a, b],
        Op::InsertElt(a, b, c) => vec![a, b, c],
        Op::Shuffle(a, b, _) => vec![a, b],
        Op::ExtractVal(a, _) => vec![a],
        Op::InsertVal(a, b, _) => vec![a, b],
        Op::Call { args, .. } => args.iter().collect(),
        Op::Ret(v) => v.iter().collect(),
        Op::Br(_) | Op::Unreachable => vec![],
        Op::CondBr(c, _, _) => vec![c],
        Op::Switch(v, _, cases) => {
            let mut x = vec![v];
            x.extend(cases.iter().map(|(c, _)| c));
            x
        }
    }
}

pub fn operands_mut(op: &mut Op) -> Vec<&mut Value> {
    match op {
        Op::Bin(_, _, a, b) | Op::Cmp(_, _, a, b) => vec![a, b],
        Op::FNeg(_, a) | Op::Cast(_, a) => vec![a],
        Op::Select(c, a, b) => vec![c, a, b],
        Op::Phi(inc) => inc.iter_mut().map(|(v, _)| v).collect(),
        Op::Alloca { .. } => vec![],
        Op::Load { ptr, .. } => vec![ptr],
        Op::Store { val, ptr, .. } => vec![val, ptr],
        Op::Gep { ptr, indices, .. } => {
            let mut v = vec![ptr];
            v.extend(indices.iter_mut());
            v
        }
        Op::ExtractElt(a, b) => vec![a, b],
        Op::InsertElt(a, b, c) => vec![a, b, c],
        Op::Shuffle(a, b, _) => vec![a, b],
        Op::ExtractVal(a, _) => vec![a],
        Op::InsertVal(a, b, _) => vec![a, b],
        Op::Call { args, .. } => args.iter_mut().collect(),
        Op::Ret(v) => v.iter_mut().collect(),
        Op::Br(_) | Op::Unreachable => vec![],
        Op::CondBr(c, _, _) => vec![c],
        Op::Switch(v, _, cases) => {
            let mut x = vec![v];
            x.extend(cases.iter_mut().map(|(c, _)| c));
            x
        }
    }
}

/// Function-level value numbering while writing a function block.
struct FnEnc {
    /// Absolute value id of each local, by local id.
    locals: HashMap<u32, u64>,
    first_arg: u64,
    consts: Vec<(TyId, Const)>,
    const_ids: HashMap<String, u64>,
    first_const: u64,
}

fn encode_signed(v: i64) -> u64 {
    if v >= 0 {
        (v as u64) << 1
    } else {
        ((-v) as u64) << 1 | 1
    }
}

fn align_enc(a: u64) -> u64 {
    if a == 0 {
        0
    } else {
        a.trailing_zeros() as u64 + 1
    }
}

/// Writes `m` (typed pointers only) with `md` as its named metadata.
pub fn write(
    m: &Module,
    source_filename: &str,
    triple: &str,
    datalayout: &str,
    md: &NamedMd,
) -> Result<Vec<u8>> {
    let mut e = Enc {
        m,
        tmap: HashMap::new(),
        tlist: Vec::new(),
        nglobals: (m.globals.len() + m.functions.len()) as u64,
        consts: Vec::new(),
        const_ids: HashMap::new(),
    };
    // Types: globals, functions, everything in bodies and metadata.
    for g in &m.globals {
        e.add_type(g.ty)?;
        e.add_type(global_ptr_type(m, g))?;
        if let Some(i) = &g.init {
            e.visit_value_types(i)?;
        }
    }
    for f in &m.functions {
        e.add_type(f.ty)?;
        e.add_type(func_ptr_type(m, f)?)?;
        for b in &f.blocks {
            for i in &b.insts {
                e.add_type(i.ty)?;
                for o in operands(&i.op) {
                    e.visit_value_types(o)?;
                }
                match &i.op {
                    Op::Alloca { ty, .. } => {
                        e.add_type(*ty)?;
                        let i32t = m.types.lookup(&Ty::Int(32));
                        if let Some(t) = i32t {
                            e.add_type(t)?;
                        }
                    }
                    Op::Gep { source, .. } => e.add_type(*source)?,
                    Op::Shuffle(_, _, mask) => {
                        if let Some(t) = m.types.lookup(&Ty::Int(32)) {
                            e.add_type(t)?;
                            if let Some(v) = m.types.lookup(&Ty::Vector(mask.len() as u32, t)) {
                                e.add_type(v)?;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let mut md_values = Vec::new();
    for (_, nodes) in md {
        for n in nodes {
            collect_md_values(n, &mut md_values);
        }
    }
    for v in &md_values {
        e.visit_value_types(v)?;
    }

    // Module-level constants: global initialisers and metadata values.
    let mut module_consts: Vec<Value> = Vec::new();
    for g in &m.globals {
        if let Some(i) = &g.init {
            module_consts.push(i.clone());
        }
    }
    module_consts.extend(md_values.iter().cloned());
    for v in &module_consts {
        add_const(&mut e.consts, &mut e.const_ids, e.nglobals, v);
    }

    let mut w = Writer::new();
    for b in [b'B', b'C', 0xc0, 0xde] {
        w.b.emit(b as u64, 8);
    }
    // Identification block: producer and epoch, as Apple's compiler writes.
    w.enter(IDENTIFICATION_BLOCK, 5);
    w.record_str(1, "");
    w.record(2, &[0]);
    w.exit();

    w.enter(MODULE_BLOCK, 3);
    w.record(1, &[2]); // VERSION 2: relative ids, string table
    e.write_types(&mut w);
    w.record_str(2, triple);
    w.record_str(3, datalayout);
    w.record_str(16, source_filename);

    let mut strtab = Vec::new();
    let mut name = |s: &str| -> (u64, u64) {
        let off = strtab.len() as u64;
        strtab.extend_from_slice(s.as_bytes());
        (off, s.len() as u64)
    };
    let const_base = e.nglobals;
    for g in &m.globals {
        let (off, len) = name(&g.name);
        let init = match &g.init {
            Some(v) => value_id_module(&e, v, const_base)? + 1,
            None => 0,
        };
        let linkage = if g.internal { 3 } else { 0 };
        let flags = g.constant as u64 | 2 | (g.space as u64) << 2;
        w.record(
            7,
            &[
                off,
                len,
                e.type_id(g.ty),
                flags,
                init,
                linkage,
                align_enc(g.align),
                0, // section
                0, // visibility
                0, // thread local
                0, // unnamed_addr
                0, // externally initialised
                0, // dll storage
                0, // comdat
                0, // attributes
                0, // preemption
            ],
        );
    }
    for f in &m.functions {
        let (off, len) = name(&f.name);
        let linkage = if f.internal { 3 } else { 0 };
        w.record(
            8,
            &[
                off,
                len,
                e.type_id(f.ty),
                0, // calling convention: C
                f.is_decl() as u64,
                linkage,
                0, // attributes
                0, // alignment
                0, // section
                0, // visibility
                0, // gc
                0, // unnamed_addr
                0, // prologue data
                0, // dll storage
                0, // comdat
                0, // prefix data
                0, // personality
                0, // preemption
                0, // address space
            ],
        );
    }

    if !e.consts.is_empty() {
        let consts = e.consts.clone();
        write_consts(&mut w, &e, &consts, |v| value_id_module(&e, v, const_base))?;
    }

    // Metadata.
    if !md.is_empty() {
        write_metadata(&mut w, &e, md, const_base)?;
    }

    for (fi, f) in m.functions.iter().enumerate() {
        if f.is_decl() {
            continue;
        }
        let _ = fi;
        write_function(&mut w, &e, f, const_base + e.consts.len() as u64)?;
    }
    w.exit();

    w.enter(STRTAB_BLOCK, 3);
    w.blob_record(1, &strtab);
    w.exit();

    // Bitcode wrapper header, as in metallibs.
    let body = w.b.out;
    let mut out = Vec::with_capacity(body.len() + 20);
    for v in [0x0B17_C0DEu32, 0, 20, body.len() as u32, 0xffff_ffff] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&body);
    Ok(out)
}

/// Appends a top-level block holding `blob` to a wrapped bitcode file.
/// LLVM's reader skips top-level blocks it doesn't know, so the file stays
/// valid bitcode.
pub fn append_block(bitcode: &[u8], block_id: u64, blob: &[u8]) -> Result<Vec<u8>> {
    if bitcode.len() < 20 || bitcode[..4] != [0xde, 0xc0, 0x17, 0x0b] {
        anyhow::bail!("not wrapped bitcode");
    }
    let off = u32::from_le_bytes(bitcode[8..12].try_into()?) as usize;
    let size = u32::from_le_bytes(bitcode[12..16].try_into()?) as usize;
    let mut w = Writer::new();
    w.enter(block_id, 3);
    w.blob_record(1, blob);
    w.exit();
    let mut out = bitcode[..off + size].to_vec();
    out.extend_from_slice(&w.b.out);
    let new_size = (out.len() - off) as u32;
    out[12..16].copy_from_slice(&new_size.to_le_bytes());
    Ok(out)
}

pub fn global_ptr_type(m: &Module, g: &Global) -> TyId {
    m.types
        .lookup(&Ty::TPtr(g.ty, g.space))
        .expect("typed pointer to each global is interned")
}

pub fn func_ptr_type(m: &Module, f: &Function) -> Result<TyId> {
    m.types
        .lookup(&Ty::TPtr(f.ty, 0))
        .ok_or_else(|| anyhow::anyhow!("no pointer type for @{}", f.name))
}

fn collect_md_values(n: &Md, out: &mut Vec<Value>) {
    match n {
        Md::Value(v) => out.push(v.clone()),
        Md::Node(e) => {
            for x in e.iter().flatten() {
                collect_md_values(x, out);
            }
        }
        Md::Str(_) => {}
    }
}

/// Adds a constant (and the constants it is made of, first) to a table.
fn add_const(list: &mut Vec<(TyId, Const)>, ids: &mut HashMap<String, u64>, base: u64, v: &Value) {
    let V::Const(c) = &v.v else {
        return;
    };
    match c {
        Const::Agg(e) => {
            for x in e {
                add_const(list, ids, base, x);
            }
        }
        Const::Cast(_, x) => add_const(list, ids, base, x),
        Const::Gep {
            base: b, indices, ..
        } => {
            add_const(list, ids, base, b);
            for x in indices {
                add_const(list, ids, base, x);
            }
        }
        _ => {}
    }
    let k = const_key(v.ty, c);
    if ids.contains_key(&k) {
        return;
    }
    ids.insert(k, base + list.len() as u64);
    list.push((v.ty, c.clone()));
}

fn value_id_module(e: &Enc, v: &Value, _const_base: u64) -> Result<u64> {
    match &v.v {
        V::Global(g) => Ok(*g as u64),
        V::Func(f) => Ok(e.m.globals.len() as u64 + *f as u64),
        V::Const(c) => e
            .const_ids
            .get(&const_key(v.ty, c))
            .copied()
            .ok_or_else(|| anyhow::anyhow!("constant not enumerated: {c:?}")),
        _ => bail!("a local value at module level"),
    }
}

fn write_consts(
    w: &mut Writer,
    e: &Enc,
    consts: &[(TyId, Const)],
    id: impl Fn(&Value) -> Result<u64>,
) -> Result<()> {
    w.enter(CONSTANTS_BLOCK, 4);
    let mut cur_ty = None;
    for (ty, c) in consts {
        if cur_ty != Some(*ty) {
            w.record(1, &[e.type_id(*ty)]); // SETTYPE
            cur_ty = Some(*ty);
        }
        match c {
            Const::Null | Const::Zero => w.record(2, &[]),
            Const::Undef => w.record(3, &[]),
            Const::Int(n) => {
                let bits = match e.m.types.ty(*ty) {
                    Ty::Int(b) => *b,
                    _ => 64,
                };
                // Sign-extend to i64 then encode as a signed VBR.
                let v = if bits >= 64 {
                    *n as u64 as i64
                } else {
                    let sh = 64 - bits;
                    ((*n as u64) << sh) as i64 >> sh
                };
                w.record(4, &[encode_signed(v)]);
            }
            Const::Float(b) => w.record(6, &[*b]),
            Const::Agg(elems) => {
                let ops: Result<Vec<u64>> = elems.iter().map(&id).collect();
                w.record(7, &ops?);
            }
            Const::Cast(op, v) => {
                w.record(11, &[cast_code(*op), e.type_id(v.ty), id(v)?]);
            }
            Const::Gep {
                inbounds,
                source,
                base,
                indices,
            } => {
                let mut ops = vec![e.type_id(*source)];
                ops.push(e.type_id(base.ty));
                ops.push(id(base)?);
                for x in indices {
                    ops.push(e.type_id(x.ty));
                    ops.push(id(x)?);
                }
                // CE_INBOUNDS_GEP (20) / CE_GEP (12), with the explicit
                // source type first (odd operand count).
                w.record(if *inbounds { 20 } else { 12 }, &ops);
            }
        }
    }
    w.exit();
    Ok(())
}

fn write_metadata(w: &mut Writer, e: &Enc, md: &NamedMd, const_base: u64) -> Result<()> {
    w.enter(METADATA_BLOCK, 3);
    let mut next = 0u64;
    // Strings and values are deduplicated, as LLVM uniques them.
    let mut strings: HashMap<String, u64> = HashMap::new();
    let mut values: HashMap<String, u64> = HashMap::new();
    fn emit(
        w: &mut Writer,
        e: &Enc,
        n: &Md,
        next: &mut u64,
        strings: &mut HashMap<String, u64>,
        values: &mut HashMap<String, u64>,
        const_base: u64,
    ) -> Result<u64> {
        match n {
            Md::Str(s) => {
                if let Some(&i) = strings.get(s) {
                    return Ok(i);
                }
                w.record_str(1, s); // METADATA_STRING_OLD
                strings.insert(s.clone(), *next);
                *next += 1;
                Ok(*next - 1)
            }
            Md::Value(v) => {
                let k = format!("{v:?}");
                if let Some(&i) = values.get(&k) {
                    return Ok(i);
                }
                let id = value_id_module(e, v, const_base)?;
                w.record(2, &[e.type_id(v.ty), id]); // METADATA_VALUE
                values.insert(k, *next);
                *next += 1;
                Ok(*next - 1)
            }
            Md::Node(elems) => {
                let mut ops = Vec::new();
                for x in elems {
                    match x {
                        Some(x) => ops.push(emit(w, e, x, next, strings, values, const_base)? + 1),
                        None => ops.push(0),
                    }
                }
                w.record(3, &ops); // METADATA_NODE
                *next += 1;
                Ok(*next - 1)
            }
        }
    }
    for (name, nodes) in md {
        let mut ids = Vec::new();
        for n in nodes {
            ids.push(emit(
                w,
                e,
                n,
                &mut next,
                &mut strings,
                &mut values,
                const_base,
            )?);
        }
        w.record_str(4, name); // METADATA_NAME
        w.record(10, &ids); // METADATA_NAMED_NODE
    }
    w.exit();
    Ok(())
}

fn cast_code(op: CastOp) -> u64 {
    match op {
        CastOp::Trunc => 0,
        CastOp::ZExt => 1,
        CastOp::SExt => 2,
        CastOp::FpToUi => 3,
        CastOp::FpToSi => 4,
        CastOp::UiToFp => 5,
        CastOp::SiToFp => 6,
        CastOp::FpTrunc => 7,
        CastOp::FpExt => 8,
        CastOp::PtrToInt => 9,
        CastOp::IntToPtr => 10,
        CastOp::Bitcast => 11,
        CastOp::AddrSpaceCast => 12,
    }
}

fn binop_code(op: BinOp) -> u64 {
    match op {
        BinOp::Add | BinOp::FAdd => 0,
        BinOp::Sub | BinOp::FSub => 1,
        BinOp::Mul | BinOp::FMul => 2,
        BinOp::UDiv => 3,
        BinOp::SDiv | BinOp::FDiv => 4,
        BinOp::URem => 5,
        BinOp::SRem | BinOp::FRem => 6,
        BinOp::Shl => 7,
        BinOp::LShr => 8,
        BinOp::AShr => 9,
        BinOp::And => 10,
        BinOp::Or => 11,
        BinOp::Xor => 12,
    }
}

fn write_function(w: &mut Writer, e: &Enc, f: &Function, first_arg: u64) -> Result<()> {
    let m = e.m;
    let mut fe = FnEnc {
        locals: HashMap::new(),
        first_arg,
        consts: Vec::new(),
        const_ids: HashMap::new(),
        first_const: first_arg + f.params.len() as u64,
    };
    // Function-local constants: every constant operand not already a
    // module constant.
    let i32t = m.types.lookup(&Ty::Int(32));
    for b in &f.blocks {
        for i in &b.insts {
            for o in operands(&i.op) {
                if matches!(o.v, V::Const(_)) {
                    add_const_fn(&mut fe, e, o);
                }
            }
            match &i.op {
                Op::Alloca { .. } => {
                    let t = i32t.ok_or_else(|| anyhow::anyhow!("i32 type missing"))?;
                    add_const_fn(&mut fe, e, &Value::int(t, 1));
                }
                Op::Shuffle(_, _, mask) => {
                    let t = i32t.ok_or_else(|| anyhow::anyhow!("i32 type missing"))?;
                    let mv = shuffle_mask_value(m, t, mask)?;
                    add_const_fn(&mut fe, e, &mv);
                }
                _ => {}
            }
        }
    }
    // Number instruction results.
    let mut next = fe.first_const + fe.consts.len() as u64;
    for b in &f.blocks {
        for i in &b.insts {
            if let Some(id) = i.id {
                if !matches!(m.types.ty(i.ty), Ty::Void) {
                    fe.locals.insert(id, next);
                    next += 1;
                }
            }
        }
    }

    w.enter(FUNCTION_BLOCK, 4);
    w.record(1, &[f.blocks.len() as u64]); // DECLAREBLOCKS
    if !fe.consts.is_empty() {
        let consts = fe.consts.clone();
        write_consts(w, e, &consts, |v| abs_id(e, &fe, v))?;
    }
    let mut inst_id = fe.first_const + fe.consts.len() as u64;
    for b in &f.blocks {
        for i in &b.insts {
            write_inst(w, e, &fe, i, inst_id)?;
            if i.id.is_some() && !matches!(m.types.ty(i.ty), Ty::Void) {
                inst_id += 1;
            }
        }
    }
    w.exit();
    Ok(())
}

fn shuffle_mask_value(m: &Module, i32t: TyId, mask: &[i32]) -> Result<Value> {
    let vt = m
        .types
        .lookup(&Ty::Vector(mask.len() as u32, i32t))
        .ok_or_else(|| anyhow::anyhow!("shuffle mask type <{} x i32> missing", mask.len()))?;
    Ok(Value::new(
        vt,
        V::Const(Const::Agg(
            mask.iter()
                .map(|&x| {
                    if x < 0 {
                        Value::new(i32t, V::Const(Const::Undef))
                    } else {
                        Value::int(i32t, x as i128)
                    }
                })
                .collect(),
        )),
    ))
}

fn add_const_fn(fe: &mut FnEnc, e: &Enc, v: &Value) {
    let V::Const(c) = &v.v else {
        return;
    };
    if e.const_ids.contains_key(&const_key(v.ty, c)) {
        return;
    }
    match c {
        Const::Agg(x) => {
            for y in x {
                add_const_fn(fe, e, y);
            }
        }
        Const::Cast(_, x) => add_const_fn(fe, e, x),
        Const::Gep { base, indices, .. } => {
            add_const_fn(fe, e, base);
            for y in indices {
                add_const_fn(fe, e, y);
            }
        }
        _ => {}
    }
    let k = const_key(v.ty, c);
    if fe.const_ids.contains_key(&k) {
        return;
    }
    fe.const_ids
        .insert(k, fe.first_const + fe.consts.len() as u64);
    fe.consts.push((v.ty, c.clone()));
}

fn abs_id(e: &Enc, fe: &FnEnc, v: &Value) -> Result<u64> {
    match &v.v {
        V::Global(g) => Ok(*g as u64),
        V::Func(f) => Ok(e.m.globals.len() as u64 + *f as u64),
        V::Arg(a) => Ok(fe.first_arg + *a as u64),
        V::Local(l) => fe
            .locals
            .get(l)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("use of undefined local %{l}")),
        V::Const(c) => {
            let k = const_key(v.ty, c);
            e.const_ids
                .get(&k)
                .or_else(|| fe.const_ids.get(&k))
                .copied()
                .ok_or_else(|| anyhow::anyhow!("constant not enumerated: {c:?}"))
        }
    }
}

fn write_inst(w: &mut Writer, e: &Enc, fe: &FnEnc, i: &Inst, inst_id: u64) -> Result<()> {
    let m = e.m;
    let mut ops: Vec<u64> = Vec::new();
    // Relative id, plus the type for forward references.
    let push_vt = |ops: &mut Vec<u64>, v: &Value| -> Result<()> {
        let id = abs_id(e, fe, v)?;
        ops.push(inst_id.wrapping_sub(id));
        if id >= inst_id {
            ops.push(e.type_id(v.ty));
        }
        Ok(())
    };
    let push_v = |ops: &mut Vec<u64>, v: &Value| -> Result<()> {
        let id = abs_id(e, fe, v)?;
        ops.push(inst_id.wrapping_sub(id));
        Ok(())
    };
    let code = match &i.op {
        Op::Bin(op, flags, a, b) => {
            push_vt(&mut ops, a)?;
            push_v(&mut ops, b)?;
            ops.push(binop_code(*op));
            let float = m.types.is_float(a.ty);
            let f = if float {
                *flags
            } else {
                match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Shl => *flags & 3,
                    BinOp::UDiv | BinOp::SDiv | BinOp::LShr | BinOp::AShr => *flags & 1,
                    _ => 0,
                }
            };
            if f != 0 {
                ops.push(f as u64);
            }
            2
        }
        Op::FNeg(flags, a) => {
            push_vt(&mut ops, a)?;
            ops.push(0);
            if *flags != 0 {
                ops.push(*flags as u64);
            }
            56
        }
        Op::Cast(op, a) => {
            push_vt(&mut ops, a)?;
            ops.push(e.type_id(i.ty));
            ops.push(cast_code(*op));
            3
        }
        Op::Cmp(pred, flags, a, b) => {
            push_vt(&mut ops, a)?;
            push_v(&mut ops, b)?;
            ops.push(*pred as u64);
            if *flags != 0 && m.types.is_float(a.ty) {
                ops.push(*flags as u64);
            }
            28
        }
        Op::Select(c, a, b) => {
            push_vt(&mut ops, a)?;
            push_v(&mut ops, b)?;
            push_vt(&mut ops, c)?;
            29
        }
        Op::Phi(inc) => {
            ops.push(e.type_id(i.ty));
            for (v, b) in inc {
                let id = abs_id(e, fe, v)?;
                ops.push(encode_signed(inst_id as i64 - id as i64));
                ops.push(*b as u64);
            }
            16
        }
        Op::Alloca { ty, align } => {
            let i32t = m.types.lookup(&Ty::Int(32)).unwrap();
            let one = Value::int(i32t, 1);
            ops.push(e.type_id(*ty));
            ops.push(e.type_id(i32t));
            ops.push(abs_id(e, fe, &one)?);
            let a = align_enc((*align).max(1));
            ops.push((a & 31) | (1 << 6) | ((a >> 5) << 8));
            19
        }
        Op::Load {
            ptr,
            align,
            volatile,
        } => {
            push_vt(&mut ops, ptr)?;
            ops.push(e.type_id(i.ty));
            ops.push(align_enc(*align));
            ops.push(*volatile as u64);
            20
        }
        Op::Store {
            val,
            ptr,
            align,
            volatile,
        } => {
            push_vt(&mut ops, ptr)?;
            push_vt(&mut ops, val)?;
            ops.push(align_enc(*align));
            ops.push(*volatile as u64);
            44
        }
        Op::Gep {
            inbounds,
            source,
            ptr,
            indices,
        } => {
            ops.push(*inbounds as u64);
            ops.push(e.type_id(*source));
            push_vt(&mut ops, ptr)?;
            for x in indices {
                push_vt(&mut ops, x)?;
            }
            43
        }
        Op::ExtractElt(v, x) => {
            push_vt(&mut ops, v)?;
            push_vt(&mut ops, x)?;
            6
        }
        Op::InsertElt(v, x, idx) => {
            push_vt(&mut ops, v)?;
            push_v(&mut ops, x)?;
            push_vt(&mut ops, idx)?;
            7
        }
        Op::Shuffle(a, b, mask) => {
            push_vt(&mut ops, a)?;
            push_v(&mut ops, b)?;
            let i32t = m.types.lookup(&Ty::Int(32)).unwrap();
            let mv = shuffle_mask_value(m, i32t, mask)?;
            push_v(&mut ops, &mv)?;
            8
        }
        Op::ExtractVal(v, idx) => {
            push_vt(&mut ops, v)?;
            ops.extend(idx.iter().map(|&x| x as u64));
            26
        }
        Op::InsertVal(a, v, idx) => {
            push_vt(&mut ops, a)?;
            push_vt(&mut ops, v)?;
            ops.extend(idx.iter().map(|&x| x as u64));
            27
        }
        Op::Call {
            callee,
            args,
            flags,
            tail,
        } => {
            let f = &m.functions[*callee as usize];
            ops.push(0); // attributes
                         // Only calls returning floats may carry fast-math flags.
            let fmf = *flags != 0 && m.types.is_float(i.ty);
            ops.push((*tail as u64) | (1 << 15) | ((fmf as u64) << 17));
            if fmf {
                ops.push(*flags as u64);
            }
            ops.push(e.type_id(f.ty));
            let callee_v = Value::new(func_ptr_type(m, f)?, V::Func(*callee));
            push_vt(&mut ops, &callee_v)?;
            for a in args {
                push_v(&mut ops, a)?;
            }
            34
        }
        Op::Ret(None) => 10,
        Op::Ret(Some(v)) => {
            push_vt(&mut ops, v)?;
            10
        }
        Op::Br(b) => {
            ops.push(*b as u64);
            11
        }
        Op::CondBr(c, t, f) => {
            ops.push(*t as u64);
            ops.push(*f as u64);
            push_v(&mut ops, c)?;
            11
        }
        Op::Switch(v, d, cases) => {
            ops.push(e.type_id(v.ty));
            push_v(&mut ops, v)?;
            ops.push(*d as u64);
            for (c, b) in cases {
                ops.push(abs_id(e, fe, c)?);
                ops.push(*b as u64);
            }
            12
        }
        Op::Unreachable => 15,
    };
    w.record(code, &ops);
    Ok(())
}
