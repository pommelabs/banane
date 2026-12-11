//! Gives every pointer a pointee type and an address space, as AIR's
//! typed-pointer bitcode needs.
//!
//! The Metal source is compiled with its address-space qualifiers erased
//! (so that ordinary C++ copies, references and member functions work on
//! buffers), so every pointer in clang's output is `ptr`. Each one is
//! traced back to where it comes from: an entry point argument (whose
//! address space and pointee the source declared), a global, or an
//! alloca. Where a use needs a different pointee type than the value has,
//! a bitcast is inserted, as an LLVM with typed pointers would have
//! written it.

use crate::bitcode::operands_mut;
use crate::ir::*;
use anyhow::{anyhow, bail, Result};
use std::collections::HashMap;

/// The pointee type and address space of a pointer argument.
#[derive(Clone, Copy, Debug)]
pub struct ArgPtr {
    pub pointee: TyId,
    pub space: u32,
}

/// Pointer argument types of defined functions (by function index, then
/// argument index), and of declared functions (intrinsics) by name.
pub struct Hints<'a> {
    pub args: HashMap<u32, Vec<Option<ArgPtr>>>,
    /// The pointee type of a declaration's pointer parameter, when it must
    /// be a particular one (textures and samplers).
    pub decl_param: &'a dyn Fn(&mut Types, &str, usize) -> Option<TyId>,
}

/// Replaces opaque pointers inside aggregate types with `i8*` in the same
/// address space (pointers stored in memory keep no other type).
fn deep(t: &mut Types, id: TyId) -> TyId {
    match t.ty(id).clone() {
        Ty::Ptr(s) => {
            let i8t = t.int(8);
            t.get(Ty::TPtr(i8t, s))
        }
        Ty::Vector(n, e) => {
            let e = deep(t, e);
            t.get(Ty::Vector(n, e))
        }
        Ty::Array(n, e) => {
            let e = deep(t, e);
            t.get(Ty::Array(n, e))
        }
        Ty::Struct { packed, fields } => {
            let fields = fields.into_iter().map(|f| deep(t, f)).collect();
            t.get(Ty::Struct { packed, fields })
        }
        Ty::Func {
            ret,
            params,
            vararg,
        } => {
            let ret = deep(t, ret);
            let params = params.into_iter().map(|p| deep(t, p)).collect();
            t.get(Ty::Func {
                ret,
                params,
                vararg,
            })
        }
        _ => id,
    }
}

/// The type a GEP with these indices (after the first) points to.
fn indexed(t: &Types, mut ty: TyId, indices: &[Value]) -> Result<TyId> {
    for i in indices {
        ty = match t.ty(ty) {
            Ty::Array(_, e) | Ty::Vector(_, e) => *e,
            _ => {
                let k = i
                    .as_int()
                    .ok_or_else(|| anyhow!("a struct indexed by a variable"))?;
                t.element(ty, k as u64)
                    .ok_or_else(|| anyhow!("struct index {k} out of range"))?
            }
        };
    }
    Ok(ty)
}

fn space(t: &Types, ty: TyId) -> Option<u32> {
    match t.ty(ty) {
        Ty::TPtr(_, s) | Ty::Ptr(s) => Some(*s),
        _ => None,
    }
}

pub fn run(m: &mut Module, hints: &Hints) -> Result<()> {
    // Named struct bodies.
    let names: Vec<String> = m.types.bodies.keys().cloned().collect();
    for n in names {
        if let Some(Some((packed, fields))) = m.types.bodies.get(&n).cloned() {
            let fields = fields.into_iter().map(|f| deep(&mut m.types, f)).collect();
            m.types.bodies.insert(n, Some((packed, fields)));
        }
    }
    // Globals.
    for g in m.globals.iter_mut() {
        g.ty = deep(&mut m.types, g.ty);
        if let Some(init) = g.init.take() {
            g.init = Some(retype_const(&mut m.types, init, &[])?);
        }
    }
    let global_types: Vec<TyId> = m
        .globals
        .iter()
        .map(|g| (g.ty, g.space))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|(ty, s)| m.types.get(Ty::TPtr(ty, s)))
        .collect();
    // Re-type global initialisers now that global pointer types exist.
    for gi in 0..m.globals.len() {
        if let Some(init) = m.globals[gi].init.take() {
            m.globals[gi].init = Some(retype_const(&mut m.types, init, &global_types)?);
        }
    }

    // Defined functions' parameters.
    for fi in 0..m.functions.len() {
        if m.functions[fi].is_decl() {
            continue;
        }
        let f = &m.functions[fi];
        let hint = hints.args.get(&(fi as u32));
        let mut params = Vec::new();
        for (i, &p) in f.params.clone().iter().enumerate() {
            if matches!(m.types.ty(p), Ty::Ptr(_)) {
                let h = hint
                    .and_then(|h| h.get(i).copied().flatten())
                    .ok_or_else(|| {
                        anyhow!(
                            "argument {i} of {} is a pointer with no known address space",
                            f.name
                        )
                    })?;
                let pointee = deep(&mut m.types, h.pointee);
                params.push(m.types.get(Ty::TPtr(pointee, h.space)));
            } else {
                params.push(deep(&mut m.types, p));
            }
        }
        let ret = deep(&mut m.types, m.functions[fi].ret);
        let f = &mut m.functions[fi];
        f.params = params;
        f.ret = ret;
    }

    // Pointer types of locals in each defined function.
    let mut local_types: Vec<HashMap<u32, TyId>> = vec![HashMap::new(); m.functions.len()];
    for fi in 0..m.functions.len() {
        if m.functions[fi].is_decl() {
            continue;
        }
        local_types[fi] = local_pointer_types(m, fi, &global_types)?;
    }

    // Declarations' parameter types: what the intrinsic requires, else
    // what the first call passes.
    let mut decl_params: HashMap<u32, Vec<TyId>> = HashMap::new();
    for fi in 0..m.functions.len() {
        if m.functions[fi].is_decl() {
            continue;
        }
        let f = m.functions[fi].clone();
        for b in &f.blocks {
            for i in &b.insts {
                if let Op::Call { callee, args, .. } = &i.op {
                    if decl_params.contains_key(callee) || !m.functions[*callee as usize].is_decl()
                    {
                        continue;
                    }
                    let callee_f = m.functions[*callee as usize].clone();
                    let mut ps = Vec::new();
                    for (k, p) in callee_f.params.iter().enumerate() {
                        if matches!(m.types.ty(*p), Ty::Ptr(_)) {
                            let actual =
                                value_type(m, &f, &local_types[fi], &global_types, &args[k]);
                            let s = space(&m.types, actual).unwrap_or(0);
                            let pointee = match (hints.decl_param)(&mut m.types, &callee_f.name, k)
                            {
                                Some(t) => t,
                                None => match m.types.ty(actual) {
                                    Ty::TPtr(p, _) => *p,
                                    _ => m.types.int(8),
                                },
                            };
                            ps.push(m.types.get(Ty::TPtr(pointee, s)));
                        } else {
                            ps.push(deep(&mut m.types, *p));
                        }
                    }
                    decl_params.insert(*callee, ps);
                }
            }
        }
    }
    for fi in 0..m.functions.len() {
        if !m.functions[fi].is_decl() {
            continue;
        }
        let ps = match decl_params.remove(&(fi as u32)) {
            Some(p) => p,
            None => {
                let ps = m.functions[fi].params.clone();
                ps.into_iter().map(|p| deep(&mut m.types, p)).collect()
            }
        };
        let ret = deep(&mut m.types, m.functions[fi].ret);
        let f = &mut m.functions[fi];
        f.params = ps;
        f.ret = ret;
    }
    // Function types.
    for f in m.functions.iter_mut() {
        f.ty = m.types.get(Ty::Func {
            ret: f.ret,
            params: f.params.clone(),
            vararg: false,
        });
    }
    let func_types: Vec<TyId> = m
        .functions
        .iter()
        .map(|f| f.ty)
        .collect::<Vec<_>>()
        .into_iter()
        .map(|t| m.types.get(Ty::TPtr(t, 0)))
        .collect();

    // Rewrite bodies.
    for fi in 0..m.functions.len() {
        if m.functions[fi].is_decl() {
            continue;
        }
        rewrite(m, fi, &local_types[fi], &global_types, &func_types)?;
    }

    // Types the writer needs.
    let i32t = m.types.int(32);
    let mut masks = Vec::new();
    for f in &m.functions {
        for b in &f.blocks {
            for i in &b.insts {
                if let Op::Shuffle(_, _, mask) = &i.op {
                    masks.push(mask.len() as u32);
                }
            }
        }
    }
    for n in masks {
        m.types.get(Ty::Vector(n, i32t));
    }
    Ok(())
}

/// Re-types a constant: opaque pointers to i8*, globals to their typed
/// pointer.
fn retype_const(t: &mut Types, v: Value, globals: &[TyId]) -> Result<Value> {
    let ty = deep(t, v.ty);
    let v2 = match v.v {
        V::Global(g) => {
            let gt = globals.get(g as usize).copied().unwrap_or(ty);
            return Ok(Value::new(gt, V::Global(g)));
        }
        V::Const(Const::Agg(e)) => {
            let e: Result<Vec<Value>> =
                e.into_iter().map(|x| retype_const(t, x, globals)).collect();
            V::Const(Const::Agg(e?))
        }
        other => other,
    };
    Ok(Value::new(ty, v2))
}

fn value_type(
    m: &Module,
    f: &Function,
    locals: &HashMap<u32, TyId>,
    globals: &[TyId],
    v: &Value,
) -> TyId {
    match &v.v {
        V::Arg(a) => f.params[*a as usize],
        V::Local(l) => locals.get(l).copied().unwrap_or(v.ty),
        V::Global(g) => globals[*g as usize],
        _ => {
            let _ = m;
            v.ty
        }
    }
}

fn local_pointer_types(m: &mut Module, fi: usize, globals: &[TyId]) -> Result<HashMap<u32, TyId>> {
    let f = m.functions[fi].clone();
    let mut out: HashMap<u32, TyId> = HashMap::new();
    let ty_of = |out: &HashMap<u32, TyId>, v: &Value| -> Option<TyId> {
        match &v.v {
            V::Arg(a) => Some(f.params[*a as usize]),
            V::Local(l) => out.get(l).copied(),
            V::Global(g) => Some(globals[*g as usize]),
            V::Const(Const::Gep { .. }) | V::Const(Const::Cast(..)) => None,
            _ => None,
        }
    };
    loop {
        let mut changed = false;
        for b in &f.blocks {
            for i in &b.insts {
                let Some(id) = i.id else { continue };
                if !matches!(m.types.ty(i.ty), Ty::Ptr(_)) || out.contains_key(&id) {
                    continue;
                }
                let t = match &i.op {
                    Op::Alloca { ty, .. } => {
                        let p = deep(&mut m.types, *ty);
                        Some(m.types.get(Ty::TPtr(p, 0)))
                    }
                    Op::Gep { source, ptr, indices, .. } => {
                        let s = match &ptr.v {
                            V::Const(Const::Gep { base, .. }) => ty_of(&out, base).and_then(|t| space(&m.types, t)),
                            _ => ty_of(&out, ptr).and_then(|t| space(&m.types, t)),
                        };
                        match s {
                            Some(s) => {
                                let src = deep(&mut m.types, *source);
                                let p = indexed(&m.types, src, &indices[1..])?;
                                Some(m.types.get(Ty::TPtr(p, s)))
                            }
                            None => None,
                        }
                    }
                    Op::Cast(CastOp::Bitcast, v) => ty_of(&out, v),
                    Op::Select(_, a, b) => ty_of(&out, a).or_else(|| ty_of(&out, b)),
                    Op::Phi(inc) => inc.iter().find_map(|(v, _)| ty_of(&out, v)),
                    Op::Load { .. } => bail!(
                        "{}: a pointer is loaded from memory, so its address space is unknown (pointers stored in buffers aren't supported yet)",
                        f.name
                    ),
                    Op::Cast(CastOp::IntToPtr, _) => bail!("{}: an integer is cast to a pointer", f.name),
                    Op::Call { callee, .. } => {
                        bail!("{}: a call to {} returns a pointer", f.name, m.functions[*callee as usize].name)
                    }
                    _ => None,
                };
                if let Some(t) = t {
                    out.insert(id, t);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    // Anything left (e.g. a GEP on a constant expression) is an error.
    for b in &f.blocks {
        for i in &b.insts {
            if let Some(id) = i.id {
                if matches!(m.types.ty(i.ty), Ty::Ptr(_)) && !out.contains_key(&id) {
                    bail!("{}: can't tell which address space a pointer is in", f.name);
                }
            }
        }
    }
    Ok(out)
}

fn rewrite(
    m: &mut Module,
    fi: usize,
    locals: &HashMap<u32, TyId>,
    globals: &[TyId],
    funcs: &[TyId],
) -> Result<()> {
    let mut f = std::mem::replace(
        &mut m.functions[fi],
        Function {
            name: String::new(),
            ty: 0,
            ret: 0,
            params: vec![],
            blocks: vec![],
            internal: false,
            next_local: 0,
        },
    );
    let params = f.params.clone();
    let callee_params: Vec<Vec<TyId>> = m.functions.iter().map(|g| g.params.clone()).collect();
    let callee_rets: Vec<TyId> = m.functions.iter().map(|g| g.ret).collect();
    let t = &mut m.types;

    // The type a value has after re-typing.
    let actual = |t: &mut Types, v: &mut Value| -> Result<()> {
        match &mut v.v {
            V::Arg(a) => v.ty = params[*a as usize],
            V::Local(l) => {
                if let Some(&lt) = locals.get(l) {
                    v.ty = lt;
                } else {
                    v.ty = deep(t, v.ty);
                }
            }
            V::Global(g) => v.ty = globals[*g as usize],
            V::Func(fi) => v.ty = funcs[*fi as usize],
            V::Const(_) => {
                let c = std::mem::replace(v, Value::new(0, V::Const(Const::Undef)));
                *v = retype_operand_const(t, c, globals)?;
            }
        }
        Ok(())
    };

    let mut phi_casts: Vec<(u32, Inst)> = Vec::new();
    for bi in 0..f.blocks.len() {
        let insts = std::mem::take(&mut f.blocks[bi].insts);
        let mut out = Vec::with_capacity(insts.len());
        for mut inst in insts {
            for o in operands_mut(&mut inst.op) {
                actual(t, o)?;
            }
            // The result type.
            if let Some(id) = inst.id {
                if let Some(&lt) = locals.get(&id) {
                    inst.ty = lt;
                } else {
                    inst.ty = deep(t, inst.ty);
                }
            } else {
                inst.ty = deep(t, inst.ty);
            }
            let mut pre: Vec<Inst> = Vec::new();
            let cast = |t: &mut Types,
                        v: &mut Value,
                        want: TyId,
                        pre: &mut Vec<Inst>,
                        f: &mut Function|
             -> Result<()> {
                if v.ty == want {
                    return Ok(());
                }
                let (Ty::TPtr(_, s1), Ty::TPtr(_, s2)) = (t.ty(v.ty).clone(), t.ty(want).clone())
                else {
                    bail!(
                        "type mismatch ({:?} for {:?}) in {}",
                        t.ty(v.ty),
                        t.ty(want),
                        f.name
                    );
                };
                if s1 != s2 {
                    bail!(
                        "{}: a pointer in address space {s1} is used as one in {s2}",
                        f.name
                    );
                }
                match &v.v {
                    V::Const(Const::Null) | V::Const(Const::Undef) | V::Const(Const::Zero) => {
                        v.ty = want;
                    }
                    V::Const(_) | V::Global(_) => {
                        let old = std::mem::replace(v, Value::new(want, V::Const(Const::Undef)));
                        *v =
                            Value::new(want, V::Const(Const::Cast(CastOp::Bitcast, Box::new(old))));
                    }
                    _ => {
                        let id = f.new_local();
                        let old = std::mem::replace(v, Value::new(want, V::Local(id)));
                        pre.push(Inst {
                            ty: want,
                            id: Some(id),
                            op: Op::Cast(CastOp::Bitcast, old),
                        });
                    }
                }
                Ok(())
            };
            match &mut inst.op {
                Op::Load { ptr, .. } => {
                    let s = space(t, ptr.ty).unwrap_or(0);
                    let want = t.get(Ty::TPtr(inst.ty, s));
                    cast(t, ptr, want, &mut pre, &mut f)?;
                }
                Op::Store { val, ptr, .. } => {
                    let s = space(t, ptr.ty).unwrap_or(0);
                    let want = t.get(Ty::TPtr(val.ty, s));
                    cast(t, ptr, want, &mut pre, &mut f)?;
                }
                Op::Gep { source, ptr, .. } => {
                    *source = deep(t, *source);
                    let s = space(t, ptr.ty).unwrap_or(0);
                    let want = t.get(Ty::TPtr(*source, s));
                    cast(t, ptr, want, &mut pre, &mut f)?;
                }
                Op::Call { callee, args, .. } => {
                    let ps = &callee_params[*callee as usize];
                    for (k, a) in args.iter_mut().enumerate() {
                        if t.is_ptr(ps[k]) {
                            cast(t, a, ps[k], &mut pre, &mut f)?;
                        }
                    }
                    inst.ty = callee_rets[*callee as usize];
                }
                Op::Select(_, a, b) => {
                    if t.is_ptr(inst.ty) {
                        let want = inst.ty;
                        cast(t, a, want, &mut pre, &mut f)?;
                        cast(t, b, want, &mut pre, &mut f)?;
                    }
                }
                Op::Cmp(_, _, a, b) => {
                    if t.is_ptr(a.ty) {
                        let want = a.ty;
                        cast(t, b, want, &mut pre, &mut f)?;
                    }
                }
                Op::Phi(inc) => {
                    if t.is_ptr(inst.ty) {
                        let want = inst.ty;
                        for (v, pred) in inc.iter_mut() {
                            let mut extra = Vec::new();
                            cast(t, v, want, &mut extra, &mut f)?;
                            for e in extra {
                                phi_casts.push((*pred, e));
                            }
                        }
                    }
                }
                Op::Ret(Some(v)) => {
                    if t.is_ptr(v.ty) {
                        bail!("{} returns a pointer", f.name);
                    }
                }
                _ => {}
            }
            out.extend(pre);
            out.push(inst);
        }
        f.blocks[bi].insts = out;
    }
    // Casts for phi operands go at the end of the predecessor, before its
    // terminator.
    for (pred, inst) in phi_casts {
        let b = &mut f.blocks[pred as usize].insts;
        let at = b.len().saturating_sub(1);
        b.insert(at, inst);
    }
    m.functions[fi] = f;
    Ok(())
}

/// Re-types a constant operand of an instruction.
fn retype_operand_const(t: &mut Types, v: Value, globals: &[TyId]) -> Result<Value> {
    match v.v {
        V::Const(Const::Gep {
            inbounds,
            source,
            base,
            indices,
        }) => {
            let source = deep(t, source);
            let base = retype_operand_const(t, *base, globals)?;
            let s = space(t, base.ty).unwrap_or(0);
            let want = t.get(Ty::TPtr(source, s));
            let base = if base.ty != want {
                Value::new(want, V::Const(Const::Cast(CastOp::Bitcast, Box::new(base))))
            } else {
                base
            };
            let indices: Vec<Value> = indices
                .into_iter()
                .map(|x| retype_operand_const(t, x, globals))
                .collect::<Result<_>>()?;
            let p = indexed(t, source, &indices[1..])?;
            let ty = t.get(Ty::TPtr(p, s));
            Ok(Value::new(
                ty,
                V::Const(Const::Gep {
                    inbounds,
                    source,
                    base: Box::new(base),
                    indices,
                }),
            ))
        }
        V::Const(Const::Cast(op, x)) => {
            let x = retype_operand_const(t, *x, globals)?;
            let ty = deep(t, v.ty);
            Ok(Value::new(ty, V::Const(Const::Cast(op, Box::new(x)))))
        }
        V::Global(g) => Ok(Value::new(globals[g as usize], V::Global(g))),
        other => retype_const(t, Value::new(v.ty, other), globals),
    }
}
