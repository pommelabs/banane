//! A small LLVM IR: the parts clang produces for shader code at -O2.
//!
//! Types are interned in a [`Types`] table. Pointers are opaque (`ptr` in
//! an address space) while the module is being transformed; the bitcode
//! writer gives each one a pointee type (see `typed`), since AIR is
//! typed-pointer bitcode.

use std::collections::HashMap;

pub type TyId = u32;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Void,
    Int(u32),
    Half,
    Float,
    Double,
    /// An opaque pointer in an address space.
    Ptr(u32),
    /// A typed pointer: pointee and address space. Only the bitcode
    /// writer makes these.
    TPtr(TyId, u32),
    Vector(u32, TyId),
    Array(u64, TyId),
    /// A literal (unnamed) struct.
    Struct {
        packed: bool,
        fields: Vec<TyId>,
    },
    /// A named struct; its body lives in `Types::bodies`. `None` is opaque.
    Named(String),
    Func {
        ret: TyId,
        params: Vec<TyId>,
        vararg: bool,
    },
    Label,
    Metadata,
}

#[derive(Clone, Debug, Default)]
pub struct Types {
    list: Vec<Ty>,
    ids: HashMap<Ty, TyId>,
    /// Bodies of named structs: (packed, fields), or None when opaque.
    pub bodies: HashMap<String, Option<(bool, Vec<TyId>)>>,
}

impl Types {
    pub fn get(&mut self, t: Ty) -> TyId {
        if let Some(&id) = self.ids.get(&t) {
            return id;
        }
        let id = self.list.len() as TyId;
        self.list.push(t.clone());
        self.ids.insert(t, id);
        id
    }
    /// The id of `t` if it has been interned.
    pub fn lookup(&self, t: &Ty) -> Option<TyId> {
        self.ids.get(t).copied()
    }
    pub fn ty(&self, id: TyId) -> &Ty {
        &self.list[id as usize]
    }
    pub fn len(&self) -> usize {
        self.list.len()
    }
    pub fn void(&mut self) -> TyId {
        self.get(Ty::Void)
    }
    pub fn int(&mut self, bits: u32) -> TyId {
        self.get(Ty::Int(bits))
    }
    pub fn ptr(&mut self, space: u32) -> TyId {
        self.get(Ty::Ptr(space))
    }
    pub fn is_ptr(&self, id: TyId) -> bool {
        matches!(self.ty(id), Ty::Ptr(_) | Ty::TPtr(..))
    }
    pub fn is_float(&self, id: TyId) -> bool {
        match self.ty(id) {
            Ty::Half | Ty::Float | Ty::Double => true,
            Ty::Vector(_, e) => self.is_float(*e),
            _ => false,
        }
    }
    /// The struct fields of a literal or named struct.
    pub fn fields(&self, id: TyId) -> Option<(bool, Vec<TyId>)> {
        match self.ty(id) {
            Ty::Struct { packed, fields } => Some((*packed, fields.clone())),
            Ty::Named(n) => self.bodies.get(n).cloned().flatten(),
            _ => None,
        }
    }
    /// The type of element `i` of an aggregate or vector.
    pub fn element(&self, id: TyId, i: u64) -> Option<TyId> {
        match self.ty(id) {
            Ty::Array(_, e) | Ty::Vector(_, e) => Some(*e),
            _ => self
                .fields(id)
                .and_then(|(_, f)| f.get(i as usize).copied()),
        }
    }
    pub fn scalar(&self, id: TyId) -> TyId {
        match self.ty(id) {
            Ty::Vector(_, e) => *e,
            _ => id,
        }
    }
    pub fn lanes(&self, id: TyId) -> u32 {
        match self.ty(id) {
            Ty::Vector(n, _) => *n,
            _ => 1,
        }
    }

    /// Size and alignment in bytes under AIR's data layout (vectors of 3
    /// are padded to 4, as in Metal).
    pub fn layout(&self, id: TyId) -> (u64, u64) {
        match self.ty(id) {
            Ty::Int(1) | Ty::Int(8) => (1, 1),
            Ty::Int(b) => {
                let n = (*b as u64).div_ceil(8).next_power_of_two();
                (n, n)
            }
            Ty::Half => (2, 2),
            Ty::Float => (4, 4),
            Ty::Double | Ty::Ptr(_) | Ty::TPtr(..) => (8, 8),
            Ty::Vector(n, e) => {
                let (s, _) = self.layout(*e);
                let n = (*n as u64).next_power_of_two();
                (s * n, s * n)
            }
            Ty::Array(n, e) => {
                let (s, a) = self.layout(*e);
                (s * n, a)
            }
            Ty::Struct { .. } | Ty::Named(_) => {
                let Some((packed, fields)) = self.fields(id) else {
                    return (0, 1);
                };
                let (mut off, mut align) = (0u64, 1u64);
                for f in fields {
                    let (s, a) = self.layout(f);
                    let a = if packed { 1 } else { a };
                    off = off.div_ceil(a) * a + s;
                    align = align.max(a);
                }
                (off.div_ceil(align) * align, align)
            }
            _ => (0, 1),
        }
    }
    /// Byte offset of field `i` of a struct.
    pub fn field_offset(&self, id: TyId, i: usize) -> u64 {
        let Some((packed, fields)) = self.fields(id) else {
            return 0;
        };
        let mut off = 0u64;
        for (k, f) in fields.iter().enumerate() {
            let (s, a) = self.layout(*f);
            let a = if packed { 1 } else { a };
            off = off.div_ceil(a) * a;
            if k == i {
                return off;
            }
            off += s;
        }
        off
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Const {
    /// An integer, as its two's-complement bits.
    Int(u128),
    /// A float, as the bits of its type.
    Float(u64),
    Null,
    Undef,
    Zero,
    /// Elements of a vector, array or struct.
    Agg(Vec<Value>),
    Cast(CastOp, Box<Value>),
    Gep {
        inbounds: bool,
        source: TyId,
        base: Box<Value>,
        indices: Vec<Value>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum V {
    /// An instruction result, by its index in the function's local values.
    Local(u32),
    Arg(u32),
    Global(u32),
    Func(u32),
    Const(Const),
}

/// A value with its type.
#[derive(Clone, Debug, PartialEq)]
pub struct Value {
    pub ty: TyId,
    pub v: V,
}

impl Value {
    pub fn new(ty: TyId, v: V) -> Self {
        Value { ty, v }
    }
    pub fn int(ty: TyId, n: i128) -> Self {
        Value::new(ty, V::Const(Const::Int(n as u128)))
    }
    pub fn as_int(&self) -> Option<i128> {
        match &self.v {
            V::Const(Const::Int(n)) => Some(*n as i128),
            V::Const(Const::Zero) | V::Const(Const::Null) => Some(0),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    UDiv,
    SDiv,
    URem,
    SRem,
    Shl,
    LShr,
    AShr,
    And,
    Or,
    Xor,
    FAdd,
    FSub,
    FMul,
    FDiv,
    FRem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CastOp {
    Trunc,
    ZExt,
    SExt,
    FpToUi,
    FpToSi,
    UiToFp,
    SiToFp,
    FpTrunc,
    FpExt,
    PtrToInt,
    IntToPtr,
    Bitcast,
    AddrSpaceCast,
}

/// Flags: nuw (1), nsw (2), exact (1), or fast-math flags as bitcode
/// encodes them.
pub type Flags = u32;

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Bin(BinOp, Flags, Value, Value),
    FNeg(Flags, Value),
    /// Predicate as LLVM numbers it (fcmp 0-15, icmp 32-41).
    Cmp(u32, Flags, Value, Value),
    Select(Value, Value, Value),
    Phi(Vec<(Value, u32)>),
    Cast(CastOp, Value),
    Alloca {
        ty: TyId,
        align: u64,
    },
    Load {
        ptr: Value,
        align: u64,
        volatile: bool,
    },
    Store {
        val: Value,
        ptr: Value,
        align: u64,
        volatile: bool,
    },
    Gep {
        inbounds: bool,
        source: TyId,
        ptr: Value,
        indices: Vec<Value>,
    },
    ExtractElt(Value, Value),
    InsertElt(Value, Value, Value),
    /// Mask elements; -1 is undef.
    Shuffle(Value, Value, Vec<i32>),
    ExtractVal(Value, Vec<u32>),
    InsertVal(Value, Value, Vec<u32>),
    Call {
        callee: u32,
        args: Vec<Value>,
        flags: Flags,
        tail: bool,
    },
    Ret(Option<Value>),
    Br(u32),
    CondBr(Value, u32, u32),
    Switch(Value, u32, Vec<(Value, u32)>),
    Unreachable,
}

#[derive(Clone, Debug)]
pub struct Inst {
    /// The result's type (void for none).
    pub ty: TyId,
    /// The local value this defines, if it has a result.
    pub id: Option<u32>,
    pub op: Op,
}

#[derive(Clone, Debug, Default)]
pub struct Block {
    pub insts: Vec<Inst>,
}

#[derive(Clone, Debug)]
pub struct Function {
    pub name: String,
    pub ty: TyId,
    pub ret: TyId,
    pub params: Vec<TyId>,
    /// Empty for a declaration.
    pub blocks: Vec<Block>,
    pub internal: bool,
    /// Number of local values (instruction results) ids are drawn from.
    pub next_local: u32,
}

impl Function {
    pub fn is_decl(&self) -> bool {
        self.blocks.is_empty()
    }
    pub fn new_local(&mut self) -> u32 {
        self.next_local += 1;
        self.next_local - 1
    }
}

#[derive(Clone, Debug)]
pub struct Global {
    pub name: String,
    /// The value type.
    pub ty: TyId,
    pub space: u32,
    pub constant: bool,
    pub init: Option<Value>,
    pub internal: bool,
    pub align: u64,
    pub section: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Module {
    pub types: Types,
    pub globals: Vec<Global>,
    pub functions: Vec<Function>,
}

impl Module {
    pub fn function(&self, name: &str) -> Option<u32> {
        self.functions
            .iter()
            .position(|f| f.name == name)
            .map(|i| i as u32)
    }
    /// The function `name` with type (ret, params), declared if missing.
    pub fn declare(&mut self, name: &str, ret: TyId, params: Vec<TyId>) -> u32 {
        if let Some(i) = self.function(name) {
            return i;
        }
        let ty = self.types.get(Ty::Func {
            ret,
            params: params.clone(),
            vararg: false,
        });
        self.functions.push(Function {
            name: name.to_string(),
            ty,
            ret,
            params,
            blocks: Vec::new(),
            internal: false,
            next_local: 0,
        });
        self.functions.len() as u32 - 1
    }
}
