//! Turns clang's module into AIR: entry points with AIR's signatures,
//! globals in AIR's address spaces, AIR intrinsics in place of LLVM's, and
//! the metadata Metal reads (`air.vertex`, `air.fragment`, `air.kernel`,
//! versions and compile options).
//!
//! The conventions follow what Apple's compiler writes, as seen in the
//! AIR it makes of our own test shaders: see `docs/formats/air.md`.

use crate::bitcode::{operands, operands_mut, Md, NamedMd};
use crate::front::{Arg, ArgKind, Attr, Entry, Front, Output, Stage};
use crate::ir::*;
use crate::typed::{self, ArgPtr, Hints};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::{HashMap, HashSet};

pub const DATALAYOUT: &str = "e-p:64:64:64-i1:8:8-i8:8:8-i16:16:16-i32:32:32-i64:64:64-f32:32:32-f64:64:64-v16:16:16-v24:32:32-v32:32:32-v48:64:64-v64:64:64-v96:128:128-v128:128:128-v192:256:256-v256:256:256-v512:512:512-v1024:1024:1024-n8:16:32";

#[derive(Clone, Debug)]
pub struct Target {
    /// `ios`, `ios-simulator` (written `ios` + `-simulator`), `macosx`.
    pub os: String,
    pub simulator: bool,
    pub version: (u32, u32, u32),
    /// AIR version, e.g. (2, 3).
    pub air: (u32, u32),
    /// Metal language version, e.g. (2, 3).
    pub language: (u32, u32),
}

impl Target {
    pub fn triple(&self) -> String {
        let (a, b) = self.air;
        let (x, y, z) = self.version;
        let env = if self.simulator { "-simulator" } else { "" };
        format!("air64_v{a}{b}-apple-{}{x}.{y}.{z}{env}", self.os)
    }
    /// The `-target` triple that [`crate::parse_target`] reads back as this
    /// target, such as `air64-apple-ios15.0-simulator`.
    pub fn target_flag(&self) -> String {
        let (x, y, _) = self.version;
        let env = if self.simulator { "-simulator" } else { "" };
        format!("air64-apple-{}{x}.{y}{env}", self.os)
    }
}

/// An entry point after compilation: its AIR function, for the metallib's
/// function list.
#[derive(Clone, Debug)]
pub struct EntryInfo {
    pub name: String,
    pub stage: Stage,
    /// Vertex attributes (`[[attribute(n)]]` stage-in members): (name,
    /// location, AIR type name).
    pub vertex_attributes: Vec<(String, u32, String)>,
}

pub struct Output2 {
    /// One module with every entry point (the `.air` file).
    pub bitcode: Vec<u8>,
    pub entries: Vec<EntryInfo>,
    /// One module per entry point, in `entries` order (for the metallib).
    pub modules: Vec<Vec<u8>>,
}

fn probe_values(m: &mut Module, front: &Front) -> Result<Vec<i64>> {
    let mut vals = vec![None; front.probes.len()];
    let mut keep = Vec::new();
    for g in m.globals.drain(..) {
        if let Some(n) = g
            .name
            .strip_prefix("__air_probe_")
            .and_then(|n| n.parse::<usize>().ok())
        {
            let v = g.init.as_ref().and_then(|i| i.as_int()).ok_or_else(|| {
                anyhow!(
                    "couldn't evaluate `{}` to a constant",
                    front.probes.get(n).map(String::as_str).unwrap_or("?")
                )
            })?;
            let bits = match m.types.ty(g.ty) {
                Ty::Int(b) => *b,
                _ => 64,
            };
            let v = if bits < 64 {
                ((v as i64) << (64 - bits)) >> (64 - bits)
            } else {
                v as i64
            };
            if n < vals.len() {
                vals[n] = Some(v);
            }
        } else if !g.name.starts_with("llvm.") {
            keep.push(g);
        }
    }
    // Global ids changed: renumber references.
    let old_names: Vec<String> = keep.iter().map(|g| g.name.clone()).collect();
    m.globals = keep;
    let _ = old_names;
    vals.into_iter()
        .enumerate()
        .map(|(i, v)| v.ok_or_else(|| anyhow!("`{}` was not evaluated", front.probes[i])))
        .collect()
}

/// Replaces every use of local `from` in `f` with `to`.
fn replace_uses(f: &mut Function, from: &V, to: &Value) {
    for b in f.blocks.iter_mut() {
        for i in b.insts.iter_mut() {
            for o in operands_mut(&mut i.op) {
                if &o.v == from {
                    *o = to.clone();
                }
            }
        }
    }
}

/// Renumbers global references after globals were removed, by name.
fn remap_globals(m: &mut Module, old: &[String]) {
    let new: HashMap<&str, u32> = m
        .globals
        .iter()
        .enumerate()
        .map(|(i, g)| (g.name.as_str(), i as u32))
        .collect();
    let map: Vec<Option<u32>> = old.iter().map(|n| new.get(n.as_str()).copied()).collect();
    fn fix(v: &mut Value, map: &[Option<u32>]) {
        match &mut v.v {
            V::Global(g) => {
                if let Some(Some(n)) = map.get(*g as usize) {
                    *g = *n;
                }
            }
            V::Const(Const::Agg(e)) => e.iter_mut().for_each(|x| fix(x, map)),
            V::Const(Const::Cast(_, x)) => fix(x, map),
            V::Const(Const::Gep { base, indices, .. }) => {
                fix(base, map);
                indices.iter_mut().for_each(|x| fix(x, map));
            }
            _ => {}
        }
    }
    for f in m.functions.iter_mut() {
        for b in f.blocks.iter_mut() {
            for i in b.insts.iter_mut() {
                for o in operands_mut(&mut i.op) {
                    fix(o, &map);
                }
            }
        }
    }
    for g in m.globals.iter_mut() {
        if let Some(i) = g.init.as_mut() {
            fix(i, &map);
        }
    }
}

/// Removes functions that aren't `keep` and aren't called by them,
/// renumbering calls.
fn prune_functions(m: &mut Module, keep: &HashSet<u32>) -> Result<()> {
    let mut used: HashSet<u32> = keep.clone();
    for &k in keep {
        for b in &m.functions[k as usize].blocks {
            for i in &b.insts {
                if let Op::Call { callee, .. } = &i.op {
                    if !m.functions[*callee as usize].is_decl() && !keep.contains(callee) {
                        bail!(
                            "{} still calls {} after inlining (recursion and function pointers aren't supported in Metal)",
                            m.functions[k as usize].name,
                            demangle_hint(&m.functions[*callee as usize].name)
                        );
                    }
                    used.insert(*callee);
                }
                for o in operands(&i.op) {
                    if let V::Func(f) = o.v {
                        used.insert(f);
                    }
                }
            }
        }
    }
    let mut map = vec![None; m.functions.len()];
    let mut out = Vec::new();
    for (i, f) in std::mem::take(&mut m.functions).into_iter().enumerate() {
        if used.contains(&(i as u32)) {
            map[i] = Some(out.len() as u32);
            out.push(f);
        }
    }
    m.functions = out;
    for f in m.functions.iter_mut() {
        for b in f.blocks.iter_mut() {
            for i in b.insts.iter_mut() {
                if let Op::Call { callee, .. } = &mut i.op {
                    *callee = map[*callee as usize].unwrap();
                }
                for o in operands_mut(&mut i.op) {
                    if let V::Func(fi) = &mut o.v {
                        *fi = map[*fi as usize].unwrap();
                    }
                }
            }
        }
    }
    Ok(())
}

fn demangle_hint(name: &str) -> String {
    // _ZL4userPU3AS2...: pull out the identifier.
    let s = name
        .trim_start_matches("_Z")
        .trim_start_matches('L')
        .trim_start_matches('N');
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if let Ok(n) = digits.parse::<usize>() {
        if let Some(id) = s.get(digits.len()..digits.len() + n) {
            return id.to_string();
        }
    }
    name.to_string()
}

/// Builds the AIR entry function for `e` from its wrapper.
fn build_entry(m: &mut Module, e: &Entry) -> Result<u32> {
    let wi = m
        .function(&format!("__air_entry_{}", e.name))
        .ok_or_else(|| anyhow!("clang dropped the entry point {}", e.name))?;
    let n_out = e.outputs.len();
    let mut f = m.functions[wi as usize].clone();
    if f.params.len() < n_out {
        bail!("entry point {} has fewer parameters than outputs", e.name);
    }
    // Output types: what the wrapper stores through each out pointer.
    let mut out_ty: Vec<Option<TyId>> = vec![None; n_out];
    for b in &f.blocks {
        for i in &b.insts {
            if let Op::Store { val, ptr, .. } = &i.op {
                if let V::Arg(a) = ptr.v {
                    if (a as usize) < n_out {
                        out_ty[a as usize] = Some(val.ty);
                    }
                }
            }
        }
    }
    // An output never stored (e.g. clang proved it undefined) keeps the
    // type its name implies.
    let mut out_types = Vec::new();
    for (k, t) in out_ty.iter().enumerate() {
        let t = match t {
            Some(t) => *t,
            None => type_from_name(&mut m.types, &e.outputs[k].ty).ok_or_else(|| {
                anyhow!(
                    "can't tell the type of output {} of {}",
                    e.outputs[k].name,
                    e.name
                )
            })?,
        };
        out_types.push(t);
    }
    // Out pointers become allocas in the entry block.
    let mut allocas = Vec::new();
    for k in 0..n_out {
        let id = f.new_local();
        let p = m.types.ptr(0);
        allocas.push(Inst {
            ty: p,
            id: Some(id),
            op: Op::Alloca {
                ty: out_types[k],
                align: m.types.layout(out_types[k]).1,
            },
        });
        replace_uses(&mut f, &V::Arg(k as u32), &Value::new(p, V::Local(id)));
    }
    // Shift the remaining arguments down.
    for b in f.blocks.iter_mut() {
        for i in b.insts.iter_mut() {
            for o in operands_mut(&mut i.op) {
                if let V::Arg(a) = &mut o.v {
                    if (*a as usize) >= n_out {
                        *a -= n_out as u32;
                    }
                }
            }
        }
    }
    f.params = f.params[n_out..].to_vec();
    if f.blocks.is_empty() {
        bail!("entry point {} has no body", e.name);
    }
    let entry_block = &mut f.blocks[0].insts;
    for (k, a) in allocas.iter().enumerate() {
        entry_block.insert(k, a.clone());
    }
    // AIR's output types: bool is i1.
    let i1 = m.types.int(1);
    let air_out: Vec<TyId> = e
        .outputs
        .iter()
        .zip(&out_types)
        .map(|(o, &t)| if o.ty == "bool" { i1 } else { t })
        .collect();
    let packed = !(n_out == 1 && e.outputs[0].name.is_empty());
    let ret_ty = if n_out == 0 {
        m.types.void()
    } else if !packed {
        air_out[0]
    } else {
        m.types.get(Ty::Struct {
            packed: true,
            fields: air_out.clone(),
        })
    };
    // Each `ret void` loads the outputs and returns them.
    for bi in 0..f.blocks.len() {
        let Some(last) = f.blocks[bi].insts.last() else {
            continue;
        };
        if !matches!(last.op, Op::Ret(None)) {
            continue;
        }
        f.blocks[bi].insts.pop();
        if n_out == 0 {
            f.blocks[bi].insts.push(Inst {
                ty: m.types.void(),
                id: None,
                op: Op::Ret(None),
            });
            continue;
        }
        let mut vals = Vec::new();
        for k in 0..n_out {
            let id = f.new_local();
            let p = m.types.ptr(0);
            let a = allocas[k].id.unwrap();
            f.blocks[bi].insts.push(Inst {
                ty: out_types[k],
                id: Some(id),
                op: Op::Load {
                    ptr: Value::new(p, V::Local(a)),
                    align: m.types.layout(out_types[k]).1,
                    volatile: false,
                },
            });
            let mut v = Value::new(out_types[k], V::Local(id));
            if air_out[k] != out_types[k] {
                // bool: memory i8 -> i1
                let c = f.new_local();
                f.blocks[bi].insts.push(Inst {
                    ty: i1,
                    id: Some(c),
                    op: Op::Cmp(33, 0, v, Value::int(out_types[k], 0)),
                });
                v = Value::new(i1, V::Local(c));
            }
            vals.push(v);
        }
        let ret = if !packed {
            vals.pop().unwrap()
        } else {
            let mut agg = Value::new(ret_ty, V::Const(Const::Undef));
            for (k, v) in vals.into_iter().enumerate() {
                let id = f.new_local();
                f.blocks[bi].insts.push(Inst {
                    ty: ret_ty,
                    id: Some(id),
                    op: Op::InsertVal(agg, v, vec![k as u32]),
                });
                agg = Value::new(ret_ty, V::Local(id));
            }
            agg
        };
        f.blocks[bi].insts.push(Inst {
            ty: m.types.void(),
            id: None,
            op: Op::Ret(Some(ret)),
        });
    }
    f.ret = ret_ty;
    f.name = e.name.clone();
    f.internal = false;
    f.ty = m.types.get(Ty::Func {
        ret: ret_ty,
        params: f.params.clone(),
        vararg: false,
    });
    m.functions.push(f);
    Ok(m.functions.len() as u32 - 1)
}

/// The IR type of a Metal type name (scalars and vectors).
fn type_from_name(t: &mut Types, name: &str) -> Option<TyId> {
    let (base, n) = match name.chars().last() {
        Some(c @ '2'..='4') if !name.contains('x') => {
            (&name[..name.len() - 1], c.to_digit(10).unwrap())
        }
        _ => (name, 1),
    };
    let s = match base {
        "float" => t.get(Ty::Float),
        "half" => t.get(Ty::Half),
        "int" | "uint" => t.int(32),
        "short" | "ushort" => t.int(16),
        "char" | "uchar" | "bool" => t.int(8),
        "long" | "ulong" => t.int(64),
        _ => return None,
    };
    Some(if n > 1 { t.get(Ty::Vector(n, s)) } else { s })
}

/// Drops instructions AIR doesn't need and folds no-op casts.
fn cleanup(m: &mut Module) {
    let drop: HashSet<u32> = m
        .functions
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            f.is_decl()
                && (f.name.starts_with("llvm.lifetime.")
                    || f.name.starts_with("llvm.experimental.noalias.scope.decl")
                    || f.name.starts_with("llvm.assume")
                    || f.name.starts_with("llvm.dbg."))
        })
        .map(|(i, _)| i as u32)
        .collect();
    for f in m.functions.iter_mut() {
        let mut folds: Vec<(V, Value)> = Vec::new();
        for b in f.blocks.iter_mut() {
            b.insts
                .retain(|i| !matches!(&i.op, Op::Call { callee, .. } if drop.contains(callee)));
            for i in &b.insts {
                if let Op::Cast(CastOp::Bitcast, v) = &i.op {
                    if v.ty == i.ty {
                        folds.push((V::Local(i.id.unwrap()), v.clone()));
                    }
                }
            }
        }
        for (from, to) in folds {
            // Resolve chains.
            replace_uses(f, &from, &to);
            if let V::Local(id) = from {
                for b in f.blocks.iter_mut() {
                    b.insts.retain(|i| i.id != Some(id));
                }
            }
        }
    }
}

/// The AIR suffix of a scalar or vector type: f32, v4f16, i32 (with
/// `sign` "s."/"u." prefixed for integers when asked).
fn suffix(t: &Types, ty: TyId) -> String {
    let e = t.scalar(ty);
    let s = match t.ty(e) {
        Ty::Float => "f32".to_string(),
        Ty::Half => "f16".to_string(),
        Ty::Double => "f64".to_string(),
        Ty::Int(b) => format!("i{b}"),
        _ => "x".to_string(),
    };
    match t.ty(ty) {
        Ty::Vector(n, _) => format!("v{n}{s}"),
        _ => s,
    }
}

fn new_inst(f: &mut Function, ty: TyId, op: Op) -> (Inst, Value) {
    let id = f.new_local();
    (
        Inst {
            ty,
            id: Some(id),
            op,
        },
        Value::new(ty, V::Local(id)),
    )
}

/// Replaces LLVM intrinsics clang emitted with AIR's, and float
/// conversions with `air.convert`, as Apple's compiler writes them.
fn lower_intrinsics(m: &mut Module) -> Result<()> {
    for fi in 0..m.functions.len() {
        if m.functions[fi].is_decl() {
            continue;
        }
        let mut f = std::mem::replace(&mut m.functions[fi], placeholder());
        for bi in 0..f.blocks.len() {
            let insts = std::mem::take(&mut f.blocks[bi].insts);
            let mut out = Vec::with_capacity(insts.len());
            for inst in insts {
                match &inst.op {
                    Op::Cast(op, v)
                        if matches!(
                            op,
                            CastOp::FpExt
                                | CastOp::FpTrunc
                                | CastOp::UiToFp
                                | CastOp::SiToFp
                                | CastOp::FpToUi
                                | CastOp::FpToSi
                        ) =>
                    {
                        let kind = |t: &Types, ty: TyId, signed: bool| -> &'static str {
                            if t.is_float(ty) {
                                "f"
                            } else if signed {
                                "s"
                            } else {
                                "u"
                            }
                        };
                        let (src_signed, dst_signed) = match op {
                            CastOp::SiToFp => (true, false),
                            CastOp::FpToSi => (false, true),
                            _ => (false, false),
                        };
                        let name = format!(
                            "air.convert.{}.{}.{}.{}",
                            kind(&m.types, inst.ty, dst_signed),
                            suffix(&m.types, inst.ty),
                            kind(&m.types, v.ty, src_signed),
                            suffix(&m.types, v.ty)
                        );
                        let callee = m.declare(&name, inst.ty, vec![v.ty]);
                        let flags = if m.types.is_float(inst.ty) { 0xfe } else { 0 };
                        out.push(Inst {
                            ty: inst.ty,
                            id: inst.id,
                            op: Op::Call {
                                callee,
                                args: vec![v.clone()],
                                flags,
                                tail: true,
                            },
                        });
                    }
                    Op::Call {
                        callee,
                        args,
                        flags,
                        ..
                    } if m.functions[*callee as usize].name.starts_with("llvm.") => {
                        let name = m.functions[*callee as usize].name.clone();
                        let base = name
                            .trim_start_matches("llvm.")
                            .split('.')
                            .next()
                            .unwrap_or("")
                            .to_string();
                        let ty = inst.ty;
                        let sfx = suffix(&m.types, ty);
                        let fast = if m.types.scalar(ty) == m.types.get(Ty::Float) {
                            "fast_"
                        } else {
                            ""
                        };
                        let air_name = match base.as_str() {
                            "fabs" | "sqrt" | "floor" | "ceil" | "trunc" | "rint" | "sin"
                            | "cos" | "exp" | "exp2" | "log" | "log2" | "log10" | "pow"
                            | "copysign" | "fma" => Some(format!("air.{fast}{base}.{sfx}")),
                            "round" | "roundeven" | "nearbyint" => {
                                Some(format!("air.{fast}rint.{sfx}"))
                            }
                            "minnum" | "minimum" => Some(format!("air.{fast}fmin.{sfx}")),
                            "maxnum" | "maximum" => Some(format!("air.{fast}fmax.{sfx}")),
                            "fmuladd" => Some(format!("air.{fast}fma.{sfx}")),
                            _ => None,
                        };
                        if let Some(n) = air_name {
                            let ps: Vec<TyId> = args.iter().map(|a| a.ty).collect();
                            let c = m.declare(&n, ty, ps);
                            out.push(Inst {
                                ty,
                                id: inst.id,
                                op: Op::Call {
                                    callee: c,
                                    args: args.clone(),
                                    flags: *flags,
                                    tail: true,
                                },
                            });
                            continue;
                        }
                        match base.as_str() {
                            "smin" | "smax" | "umin" | "umax" => {
                                let pred = match base.as_str() {
                                    "smin" => 40,
                                    "smax" => 38,
                                    "umin" => 36,
                                    _ => 34,
                                };
                                let n = m.types.lanes(ty);
                                let i1 = m.types.int(1);
                                let ct = if n > 1 {
                                    m.types.get(Ty::Vector(n, i1))
                                } else {
                                    i1
                                };
                                let (c, cv) = new_inst(
                                    &mut f,
                                    ct,
                                    Op::Cmp(pred, 0, args[0].clone(), args[1].clone()),
                                );
                                out.push(c);
                                out.push(Inst {
                                    ty,
                                    id: inst.id,
                                    op: Op::Select(cv, args[0].clone(), args[1].clone()),
                                });
                            }
                            "abs" => {
                                let n = m.types.lanes(ty);
                                let i1 = m.types.int(1);
                                let ct = if n > 1 {
                                    m.types.get(Ty::Vector(n, i1))
                                } else {
                                    i1
                                };
                                let zero = Value::new(ty, V::Const(Const::Zero));
                                let (neg, negv) = new_inst(
                                    &mut f,
                                    ty,
                                    Op::Bin(BinOp::Sub, 0, zero.clone(), args[0].clone()),
                                );
                                let (c, cv) =
                                    new_inst(&mut f, ct, Op::Cmp(40, 0, args[0].clone(), zero));
                                out.push(neg);
                                out.push(c);
                                out.push(Inst {
                                    ty,
                                    id: inst.id,
                                    op: Op::Select(cv, negv, args[0].clone()),
                                });
                            }
                            "memcpy" | "memset" | "memmove" => out.push(inst.clone()),
                            _ => bail!(
                                "{}: LLVM intrinsic {name} has no AIR equivalent yet",
                                f.name
                            ),
                        }
                    }
                    _ => out.push(inst),
                }
            }
            f.blocks[bi].insts = out;
        }
        m.functions[fi] = f;
    }
    Ok(())
}

fn placeholder() -> Function {
    Function {
        name: String::new(),
        ty: 0,
        ret: 0,
        params: vec![],
        blocks: vec![],
        internal: false,
        next_local: 0,
    }
}

/// Gives memcpy/memset declarations their typed-pointer names
/// (`llvm.memcpy.p0i8.p2i8.i64`).
fn rename_mem_intrinsics(m: &mut Module) {
    for f in m.functions.iter_mut() {
        if !(f.name.starts_with("llvm.memcpy")
            || f.name.starts_with("llvm.memset")
            || f.name.starts_with("llvm.memmove"))
        {
            continue;
        }
        let base = f.name.split('.').take(2).collect::<Vec<_>>().join(".");
        let mut parts = vec![base];
        for p in &f.params {
            match m.types.ty(*p) {
                Ty::TPtr(_, s) => parts.push(format!("p{s}i8")),
                Ty::Int(b) if parts.len() == 2 && f.name.starts_with("llvm.memset") => {
                    let _ = b;
                }
                _ => {}
            }
        }
        // The length type.
        if let Some(len) = f.params.get(2) {
            if let Ty::Int(b) = m.types.ty(*len) {
                parts.push(format!("i{b}"));
            }
        }
        f.name = parts.join(".");
    }
}

/// Picks `global` or `local` for atomics from the pointer's address space.
fn resolve_atomic_spaces(m: &mut Module) -> Result<()> {
    let mut sites: Vec<(usize, usize, usize, String, Vec<TyId>, TyId)> = Vec::new();
    for fi in 0..m.functions.len() {
        for bi in 0..m.functions[fi].blocks.len() {
            for ii in 0..m.functions[fi].blocks[bi].insts.len() {
                let Op::Call { callee, args, .. } = &m.functions[fi].blocks[bi].insts[ii].op else {
                    continue;
                };
                let cf = &m.functions[*callee as usize];
                if !cf.name.contains(".__space__.") {
                    continue;
                }
                let space = match m.types.ty(args[0].ty) {
                    Ty::TPtr(_, 1) => "global",
                    Ty::TPtr(_, 3) => "local",
                    _ => bail!(
                        "{}: an atomic in neither device nor threadgroup memory",
                        m.functions[fi].name
                    ),
                };
                let name = cf.name.replace("__space__", space);
                sites.push((
                    fi,
                    bi,
                    ii,
                    name,
                    args.iter().map(|a| a.ty).collect(),
                    cf.ret,
                ));
            }
        }
    }
    for (fi, bi, ii, name, params, ret) in sites {
        let new = m.declare(&name, ret, params);
        let fty = m.functions[new as usize].ty;
        m.types.get(Ty::TPtr(fty, 0));
        if let Op::Call { callee, .. } = &mut m.functions[fi].blocks[bi].insts[ii].op {
            *callee = new;
        }
    }
    Ok(())
}

fn md_str(s: &str) -> Md {
    Md::Str(s.to_string())
}

fn md_i32(t: &mut Types, v: i64) -> Md {
    let i32t = t.int(32);
    Md::Value(Value::int(i32t, v as i128))
}

fn md_node(v: Vec<Md>) -> Md {
    Md::Node(v.into_iter().map(Some).collect())
}

/// Itanium-mangled spelling of a Metal scalar or vector type, as AIR's
/// `generated(...)` varying names use.
fn mangle(ty: &str) -> String {
    let scalar = |s: &str| -> Option<&'static str> {
        Some(match s {
            "float" => "f",
            "half" => "Dh",
            "int" => "i",
            "uint" => "j",
            "short" => "s",
            "ushort" => "t",
            "char" => "c",
            "uchar" => "h",
            "bool" => "b",
            "long" => "l",
            "ulong" => "m",
            _ => return None,
        })
    };
    if let Some(s) = scalar(ty) {
        return s.to_string();
    }
    if let Some(n @ ('2' | '3' | '4')) = ty.chars().last() {
        if let Some(s) = scalar(&ty[..ty.len() - 1]) {
            return format!("Dv{n}_{s}");
        }
    }
    format!("{}{}", ty.len(), ty)
}

fn is_integer_type(ty: &str) -> bool {
    let b = ty.trim_end_matches(['2', '3', '4']);
    matches!(
        b,
        "bool" | "char" | "uchar" | "short" | "ushort" | "int" | "uint" | "long" | "ulong"
    )
}

fn varying_name(name: &str, ty: &str, attrs: &[Attr]) -> String {
    if let Some(u) = attrs.iter().find(|a| a.name == "user") {
        return format!("user({})", u.args.first().map(String::as_str).unwrap_or(""));
    }
    format!("generated({}{}{})", name.len(), name, mangle(ty))
}

fn interpolation(ty: &str, attrs: &[Attr]) -> Vec<&'static str> {
    if attrs.iter().any(|a| a.name == "flat") || is_integer_type(ty) {
        return vec!["air.flat"];
    }
    for a in attrs {
        let v = match a.name.as_str() {
            "center_perspective" => ["air.center", "air.perspective"],
            "center_no_perspective" => ["air.center", "air.no_perspective"],
            "centroid_perspective" => ["air.centroid", "air.perspective"],
            "centroid_no_perspective" => ["air.centroid", "air.no_perspective"],
            "sample_perspective" => ["air.sample", "air.perspective"],
            "sample_no_perspective" => ["air.sample", "air.no_perspective"],
            _ => continue,
        };
        return v.to_vec();
    }
    vec!["air.center", "air.perspective"]
}

fn arg_md(t: &mut Types, stage: Stage, i: usize, a: &Arg, probes: &[i64]) -> Result<Md> {
    let mut v = vec![md_i32(t, i as i64)];
    let p = |n: Option<usize>| -> Result<i64> {
        n.and_then(|n| probes.get(n).copied())
            .ok_or_else(|| anyhow!("missing probe"))
    };
    match &a.kind {
        ArgKind::Buffer {
            writable, by_ref, ..
        } => {
            v.push(md_str("air.buffer"));
            if *by_ref {
                v.push(md_str("air.buffer_size"));
                v.push(md_i32(t, p(a.size_probe)?));
            }
            v.push(md_str("air.location_index"));
            v.push(md_i32(t, p(a.slot_probe)?));
            v.push(md_i32(t, 1));
            v.push(md_str(if *writable {
                "air.read_write"
            } else {
                "air.read"
            }));
            if !a.members.is_empty() {
                let mut info = Vec::new();
                for (name, ty, off, size) in &a.members {
                    info.push(md_i32(t, p(Some(*off))?));
                    info.push(md_i32(t, p(Some(*size))?));
                    info.push(md_i32(t, 0));
                    info.push(md_str(ty));
                    info.push(md_str(name));
                }
                v.push(md_str("air.struct_type_info"));
                v.push(md_node(info));
            }
            v.push(md_str("air.arg_type_size"));
            v.push(md_i32(t, p(a.size_probe)?));
            v.push(md_str("air.arg_type_align_size"));
            v.push(md_i32(t, p(a.align_probe)?));
        }
        ArgKind::Threadgroup => {
            v.push(md_str("air.buffer"));
            v.push(md_str("air.location_index"));
            v.push(md_i32(t, p(a.slot_probe)?));
            v.push(md_i32(t, 1));
            v.push(md_str("air.read_write"));
            v.push(md_str("air.arg_type_size"));
            v.push(md_i32(t, p(a.size_probe)?));
            v.push(md_str("air.arg_type_align_size"));
            v.push(md_i32(t, p(a.align_probe)?));
        }
        ArgKind::Texture { access, .. } => {
            v.push(md_str("air.texture"));
            v.push(md_str("air.location_index"));
            v.push(md_i32(t, p(a.slot_probe)?));
            v.push(md_i32(t, 1));
            v.push(md_str(match access.as_str() {
                "read" => "air.read",
                "write" => "air.write",
                "read_write" => "air.read_write",
                _ => "air.sample",
            }));
        }
        ArgKind::Sampler => {
            v.push(md_str("air.sampler"));
            v.push(md_str("air.location_index"));
            v.push(md_i32(t, p(a.slot_probe)?));
            v.push(md_i32(t, 1));
        }
        ArgKind::Builtin { attr } => {
            if attr.name == "position" && stage == Stage::Fragment {
                v.push(md_str("air.position"));
                v.push(md_str("air.center"));
                v.push(md_str("air.no_perspective"));
            } else {
                v.push(md_str(&format!("air.{}", attr.name)));
            }
        }
        ArgKind::StageIn { member, attrs } => match stage {
            Stage::Fragment => {
                if attrs.iter().any(|x| x.name == "position") {
                    v.push(md_str("air.position"));
                    v.push(md_str("air.center"));
                    v.push(md_str("air.no_perspective"));
                } else {
                    v.push(md_str("air.fragment_input"));
                    v.push(md_str(&varying_name(member, &a.ty, attrs)));
                    for s in interpolation(&a.ty, attrs) {
                        v.push(md_str(s));
                    }
                }
            }
            Stage::Vertex => {
                let loc = attrs
                    .iter()
                    .find(|x| x.name == "attribute")
                    .and_then(|x| x.args.first())
                    .ok_or_else(|| anyhow!("stage-in member {member} has no [[attribute(n)]]"))?;
                let loc: i64 = loc
                    .trim()
                    .parse()
                    .with_context(|| format!("[[attribute({loc})]] must be a number"))?;
                v.push(md_str("air.vertex_input"));
                v.push(md_str("air.location_index"));
                v.push(md_i32(t, loc));
                v.push(md_i32(t, 1));
            }
            Stage::Kernel => bail!("[[stage_in]] in a kernel"),
        },
    }
    v.push(md_str("air.arg_type_name"));
    v.push(md_str(&a.ty));
    v.push(md_str("air.arg_name"));
    v.push(md_str(&a.name));
    Ok(md_node(v))
}

fn output_md(t: &mut Types, stage: Stage, o: &Output) -> Result<Md> {
    let mut v = Vec::new();
    let attr = o.attrs.first();
    match (stage, attr.map(|a| a.name.as_str())) {
        (Stage::Vertex, Some("position")) => v.push(md_str("air.position")),
        (Stage::Vertex, Some("point_size")) => v.push(md_str("air.point_size")),
        (Stage::Vertex, Some("clip_distance")) => v.push(md_str("air.clip_distance")),
        (Stage::Vertex, Some("invariant")) => v.push(md_str("air.position")),
        (Stage::Vertex, _) => {
            v.push(md_str("air.vertex_output"));
            v.push(md_str(&varying_name(&o.name, &o.ty, &o.attrs)));
        }
        (Stage::Fragment, Some("color")) => {
            let a = attr.unwrap();
            let n: i64 = a
                .args
                .first()
                .map(|s| s.trim().parse())
                .transpose()
                .context("[[color(n)]] must be a number")?
                .unwrap_or(0);
            let idx: i64 = a
                .args
                .get(1)
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            v.push(md_str("air.render_target"));
            v.push(md_i32(t, n));
            v.push(md_i32(t, idx));
        }
        (Stage::Fragment, Some("depth")) => {
            v.push(md_str("air.depth"));
            v.push(md_str("air.depth_qualifier"));
            let q = attr
                .unwrap()
                .args
                .first()
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| "any".into());
            v.push(md_str(&format!("air.{q}")));
        }
        (Stage::Fragment, Some("sample_mask")) => v.push(md_str("air.sample_mask")),
        (s, a) => bail!("unsupported output attribute {a:?} on a {s:?} function"),
    }
    v.push(md_str("air.arg_type_name"));
    v.push(md_str(&o.ty));
    if !o.name.is_empty() {
        v.push(md_str("air.arg_name"));
        v.push(md_str(&o.name));
    }
    Ok(md_node(v))
}

/// The pointee type of a pointer argument, from its first direct use.
fn infer_pointee(f: &Function, arg: u32) -> Option<TyId> {
    for b in &f.blocks {
        for i in &b.insts {
            match &i.op {
                Op::Gep { source, ptr, .. } if ptr.v == V::Arg(arg) => return Some(*source),
                Op::Load { ptr, .. } if ptr.v == V::Arg(arg) => return Some(i.ty),
                Op::Store { val, ptr, .. } if ptr.v == V::Arg(arg) => return Some(val.ty),
                _ => {}
            }
        }
    }
    None
}

pub fn compile(
    mut m: Module,
    front: &Front,
    target: &Target,
    source_file: &str,
) -> Result<Output2> {
    let old_globals: Vec<String> = m.globals.iter().map(|g| g.name.clone()).collect();
    let probes = probe_values(&mut m, front)?;
    remap_globals(&mut m, &old_globals);

    // Globals' address spaces.
    for g in m.globals.iter_mut() {
        match g.section.as_deref() {
            Some("__air_threadgroup") => {
                g.space = 3;
                g.init = Some(Value::new(g.ty, V::Const(Const::Undef)));
                g.internal = true;
                g.constant = false;
            }
            Some("__air_constant") => {
                g.space = 2;
                g.constant = true;
            }
            _ if g.constant => g.space = 2,
            _ => bail!("program-scope variable {} must be `constant`", g.name),
        }
        g.section = None;
    }

    let mut keep = HashSet::new();
    let mut entry_ids = Vec::new();
    for e in &front.entries {
        let id = build_entry(&mut m, e)?;
        keep.insert(id);
        entry_ids.push(id);
    }
    // Remove globals only the probes used: none are left; prune functions.
    let names: Vec<String> = entry_ids
        .iter()
        .map(|&i| m.functions[i as usize].name.clone())
        .collect();
    prune_functions(&mut m, &keep)?;
    let entry_ids: Vec<u32> = names.iter().map(|n| m.function(n).unwrap()).collect();
    cleanup(&mut m);
    lower_intrinsics(&mut m)?;
    upgrade_texture_calls(&mut m)?;
    for &fi in &entry_ids {
        forward_output_slots(&mut m.functions[fi as usize]);
    }

    // Argument pointer types.
    let mut args_hint: HashMap<u32, Vec<Option<ArgPtr>>> = HashMap::new();
    for (e, &fi) in front.entries.iter().zip(&entry_ids) {
        let f = &m.functions[fi as usize];
        let mut hints = Vec::new();
        for (k, a) in e.args.iter().enumerate() {
            let h = match &a.kind {
                ArgKind::Buffer { space, .. } => {
                    let i8t = m.types.int(8);
                    Some(ArgPtr {
                        pointee: infer_pointee(f, k as u32).unwrap_or(i8t),
                        space: *space,
                    })
                }
                ArgKind::Threadgroup => {
                    let i8t = m.types.int(8);
                    Some(ArgPtr {
                        pointee: infer_pointee(f, k as u32).unwrap_or(i8t),
                        space: 3,
                    })
                }
                ArgKind::Texture { handle, .. } => Some(ArgPtr {
                    pointee: named_opaque(&mut m.types, handle),
                    space: 1,
                }),
                ArgKind::Sampler => Some(ArgPtr {
                    pointee: named_opaque(&mut m.types, "struct._sampler_t"),
                    space: 2,
                }),
                _ => None,
            };
            hints.push(h);
        }
        args_hint.insert(fi, hints);
    }
    let decl_param = |t: &mut Types, name: &str, k: usize| -> Option<TyId> {
        if name.contains("texture_2d") && k == 0 {
            return Some(named_opaque(t, "struct._texture_2d_t"));
        }
        if name.starts_with("air.sample_texture") && k == 1 {
            return Some(named_opaque(t, "struct._sampler_t"));
        }
        if name.starts_with("llvm.mem") && k < 2 {
            return Some(t.int(8));
        }
        None
    };
    typed::run(
        &mut m,
        &Hints {
            args: args_hint,
            decl_param: &decl_param,
        },
    )?;
    rename_mem_intrinsics(&mut m);
    resolve_atomic_spaces(&mut m)?;
    prune_unused_decls(&mut m)?;
    for f in &m.functions {
        let fty = f.ty;
        let _ = fty;
    }
    let fn_ptr_types: Vec<TyId> = m.functions.iter().map(|f| f.ty).collect();
    for t in fn_ptr_types {
        m.types.get(Ty::TPtr(t, 0));
    }
    let gtys: Vec<(TyId, u32)> = m.globals.iter().map(|g| (g.ty, g.space)).collect();
    for (t, s) in gtys {
        m.types.get(Ty::TPtr(t, s));
    }

    // Metadata.
    let infos: Vec<EntryInfo> = front.entries.iter().map(entry_info).collect();
    let file_name = std::path::Path::new(source_file)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(source_file)
        .to_string();
    let triple = target.triple();
    let all: Vec<&Entry> = front.entries.iter().collect();
    let md = make_md(&mut m, &all, &probes, target, Some(source_file))?;
    let bitcode = crate::bitcode::write(&m, &file_name, &triple, DATALAYOUT, &md)?;
    // A metallib holds one module per function, with only that function.
    let mut modules = Vec::new();
    for e in &front.entries {
        let mut one = m.clone();
        let keep: HashSet<u32> = one.function(&e.name).into_iter().collect();
        prune_functions(&mut one, &keep)?;
        let md = make_md(&mut one, &[e], &probes, target, None)?;
        modules.push(crate::bitcode::write(
            &one, &file_name, &triple, DATALAYOUT, &md,
        )?);
    }
    Ok(Output2 {
        bitcode,
        entries: infos,
        modules,
    })
}

fn entry_info(e: &Entry) -> EntryInfo {
    let mut vattrs = Vec::new();
    if e.stage == Stage::Vertex {
        for a in &e.args {
            if let ArgKind::StageIn { member, attrs } = &a.kind {
                if let Some(loc) = attrs
                    .iter()
                    .find(|x| x.name == "attribute")
                    .and_then(|x| x.args.first())
                {
                    vattrs.push((
                        member.clone(),
                        loc.trim().parse().unwrap_or(0),
                        a.ty.clone(),
                    ));
                }
            }
        }
    }
    EntryInfo {
        name: e.name.clone(),
        stage: e.stage,
        vertex_attributes: vattrs,
    }
}

/// The module's named metadata for `entries`.
fn make_md(
    m: &mut Module,
    entries: &[&Entry],
    probes: &[i64],
    target: &Target,
    source_file: Option<&str>,
) -> Result<NamedMd> {
    let entry_ids: Vec<u32> = entries
        .iter()
        .map(|e| {
            m.function(&e.name)
                .ok_or_else(|| anyhow!("internal: {} is missing", e.name))
        })
        .collect::<Result<_>>()?;
    let mut md: NamedMd = Vec::new();
    let i32t = m.types.int(32);
    let flag = |t: &mut Types, b: i64, name: &str, v: i64| {
        md_node(vec![md_i32(t, b), md_str(name), md_i32(t, v)])
    };
    let flags = vec![
        flag(&mut m.types, 1, "wchar_size", 4),
        flag(&mut m.types, 7, "air.max_device_buffers", 31),
        flag(&mut m.types, 7, "air.max_constant_buffers", 31),
        flag(&mut m.types, 7, "air.max_threadgroup_buffers", 31),
        flag(&mut m.types, 7, "air.max_textures", 128),
        flag(&mut m.types, 7, "air.max_read_write_textures", 8),
        flag(&mut m.types, 7, "air.max_samplers", 16),
    ];
    md.push(("llvm.module.flags".into(), flags));
    let mut by_stage: Vec<(&str, Vec<Md>)> = vec![
        ("air.vertex", vec![]),
        ("air.fragment", vec![]),
        ("air.kernel", vec![]),
    ];
    for (e, &fi) in entries.iter().zip(&entry_ids) {
        let f = &m.functions[fi as usize];
        let fptr = m.types.lookup(&Ty::TPtr(f.ty, 0)).unwrap();
        let outs: Vec<Md> = e
            .outputs
            .iter()
            .map(|o| output_md(&mut m.types, e.stage, o))
            .collect::<Result<_>>()?;
        let args: Vec<Md> = e
            .args
            .iter()
            .enumerate()
            .map(|(i, a)| arg_md(&mut m.types, e.stage, i, a, probes))
            .collect::<Result<_>>()?;
        let node = md_node(vec![
            Md::Value(Value::new(fptr, V::Func(fi))),
            md_node(outs),
            md_node(args),
        ]);
        let slot = match e.stage {
            Stage::Vertex => 0,
            Stage::Fragment => 1,
            Stage::Kernel => 2,
        };
        by_stage[slot].1.push(node);
    }
    for (n, nodes) in by_stage {
        if !nodes.is_empty() {
            md.push((n.into(), nodes));
        }
    }
    md.push((
        "air.compile_options".into(),
        vec![
            md_node(vec![md_str("air.compile.denorms_disable")]),
            md_node(vec![md_str("air.compile.fast_math_enable")]),
            md_node(vec![md_str("air.compile.framebuffer_fetch_enable")]),
        ],
    ));
    md.push((
        "llvm.ident".into(),
        vec![md_node(vec![md_str(&format!(
            "banane metal {}",
            env!("CARGO_PKG_VERSION")
        ))])],
    ));
    let (a, b) = target.air;
    md.push((
        "air.version".into(),
        vec![md_node(vec![
            md_i32(&mut m.types, a as i64),
            md_i32(&mut m.types, b as i64),
            md_i32(&mut m.types, 0),
        ])],
    ));
    let (la, lb) = target.language;
    md.push((
        "air.language_version".into(),
        vec![md_node(vec![
            md_str("Metal"),
            md_i32(&mut m.types, la as i64),
            md_i32(&mut m.types, lb as i64),
            md_i32(&mut m.types, 0),
        ])],
    ));
    if let Some(f) = source_file {
        md.push((
            "air.source_file_name".into(),
            vec![md_node(vec![md_str(f)])],
        ));
    }
    let _ = i32t;

    Ok(md)
}

fn named_opaque(t: &mut Types, name: &str) -> TyId {
    t.bodies.entry(name.to_string()).or_insert(None);
    t.get(Ty::Named(name.to_string()))
}

fn prune_unused_decls(m: &mut Module) -> Result<()> {
    let keep: HashSet<u32> = m
        .functions
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.is_decl())
        .map(|(i, _)| i as u32)
        .collect();
    prune_functions(m, &keep)
}

/// AIR 2.3 texture sampling returns the colour with a residency byte, and
/// takes a minimum-LOD clamp before the final argument:
/// `{ <4 x T>, i8 } @air.sample_texture_2d.v4T(tex, smp, coord, i1, offset,
/// i1 lod, float bias_or_lod, float min_lod_clamp, i32)`. The headers
/// declare the shorter form that returns the colour alone; this rewrites
/// each call into the long form and an `extractvalue`.
fn upgrade_texture_calls(m: &mut Module) -> Result<()> {
    // callee -> (new callee, argument to insert at index, wraps result)
    let mut map: HashMap<u32, (u32, Option<(usize, Value)>, bool)> = HashMap::new();
    let i32t = m.types.int(32);
    let i8t = m.types.int(8);
    let ft = m.types.get(Ty::Float);
    for i in 0..m.functions.len() {
        let f = &m.functions[i];
        let (ret, params, name) = (f.ret, f.params.clone(), f.name.clone());
        let vec_ret = matches!(m.types.ty(ret), Ty::Vector(..));
        let (extra, wrap) =
            if name.starts_with("air.sample_texture_") && params.len() == 8 && vec_ret {
                ((7, Value::new(ft, V::Const(Const::Float(0)))), true)
            } else if name.starts_with("air.read_texture_") && params.len() == 3 && vec_ret {
                ((3, Value::int(i32t, 1)), true)
            } else if name.starts_with("air.write_texture_") && params.len() == 4 {
                ((4, Value::int(i32t, 2)), false)
            } else {
                continue;
            };
        let mut params = params;
        params.insert(extra.0, extra.1.ty);
        let new_ret = if wrap {
            m.types.get(Ty::Struct {
                packed: false,
                fields: vec![ret, i8t],
            })
        } else {
            ret
        };
        m.functions[i].name = format!("{name}.__short");
        let new = m.declare(&name, new_ret, params);
        map.insert(i as u32, (new, Some(extra), wrap));
    }
    if map.is_empty() {
        return Ok(());
    }
    let rets: HashMap<u32, TyId> = map
        .values()
        .map(|(n, _, _)| (*n, m.functions[*n as usize].ret))
        .collect();
    for f in m.functions.iter_mut() {
        for bi in 0..f.blocks.len() {
            let insts = std::mem::take(&mut f.blocks[bi].insts);
            let mut out = Vec::with_capacity(insts.len());
            for mut inst in insts {
                if let Op::Call { callee, args, .. } = &mut inst.op {
                    if let Some((new, extra, wrap)) = map.get(callee).cloned() {
                        *callee = new;
                        if let Some((at, v)) = extra {
                            args.insert(at, v);
                        }
                        if wrap {
                            let st = rets[&new];
                            let id = f.new_local();
                            let ty = inst.ty;
                            let orig = inst.id.replace(id);
                            inst.ty = st;
                            out.push(inst);
                            out.push(Inst {
                                ty,
                                id: orig,
                                op: Op::ExtractVal(Value::new(st, V::Local(id)), vec![0]),
                            });
                            continue;
                        }
                    }
                }
                out.push(inst);
            }
            f.blocks[bi].insts = out;
        }
    }
    Ok(())
}

/// Forwards each output slot's single store to the loads after it in the
/// same block, and drops the slot, so entry points return their values
/// directly as Apple's compiler does.
fn forward_output_slots(f: &mut Function) {
    let mut allocas: HashSet<u32> = HashSet::new();
    for b in &f.blocks {
        for i in &b.insts {
            if let (Op::Alloca { .. }, Some(id)) = (&i.op, i.id) {
                allocas.insert(id);
            }
        }
    }
    'next: for &a in allocas.iter() {
        let mut store: Option<(usize, usize)> = None;
        let mut loads = Vec::new();
        for (bi, b) in f.blocks.iter().enumerate() {
            for (ii, i) in b.insts.iter().enumerate() {
                let uses: Vec<&Value> = operands(&i.op);
                let is_ptr = |v: &Value| v.v == V::Local(a);
                match &i.op {
                    Op::Store { ptr, val, .. } if is_ptr(ptr) && !is_ptr(val) => {
                        if store.is_some() {
                            continue 'next;
                        }
                        store = Some((bi, ii));
                    }
                    Op::Load { ptr, .. } if is_ptr(ptr) => loads.push((bi, ii)),
                    _ => {
                        if uses.iter().any(|v| is_ptr(v)) {
                            continue 'next;
                        }
                    }
                }
            }
        }
        let Some((sb, si)) = store else { continue };
        if loads.iter().any(|&(lb, li)| lb != sb || li < si) {
            continue;
        }
        let Op::Store { val, .. } = f.blocks[sb].insts[si].op.clone() else {
            unreachable!()
        };
        for &(lb, li) in &loads {
            let id = f.blocks[lb].insts[li].id.unwrap();
            replace_uses(f, &V::Local(id), &val);
        }
        let dead: HashSet<(usize, usize)> = loads.iter().copied().chain([(sb, si)]).collect();
        for (bi, b) in f.blocks.iter_mut().enumerate() {
            let mut ii = 0;
            b.insts.retain(|i| {
                let keep = !dead.contains(&(bi, ii))
                    && !(matches!(i.op, Op::Alloca { .. }) && i.id == Some(a));
                ii += 1;
                keep
            });
        }
    }
}
