//! Compiled nibs in the `NIBArchive` format, as found in `.storyboardc` and
//! `.nib` bundles on iOS. banane writes them; pomme's UIKit reads them.
//!
//! A nib archive is a flat list of objects. Each object has a class and an
//! ordered list of key/value pairs; values are scalars, data, nil, or
//! references to other objects. Object 0 is the root. The format notes are in
//! `docs/formats/nib-archive.md`.

use anyhow::{bail, Context, Result};
use std::collections::HashMap;

/// A reference to an object in an [`Archive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjId(pub u32);

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Bool(bool),
    Float(f32),
    Double(f64),
    Data(Vec<u8>),
    Nil,
    Object(ObjId),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Object {
    pub class: String,
    pub values: Vec<(String, Value)>,
}

impl Object {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

/// An in-memory nib archive.
#[derive(Debug, Clone, Default)]
pub struct Archive {
    pub objects: Vec<Object>,
    /// Classes the reader should fall back to if a class is missing, e.g.
    /// `UIColor` falls back to `NSColor`.
    pub fallbacks: HashMap<String, Vec<String>>,
}

const MAGIC: &[u8; 10] = b"NIBArchive";

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    // Seven bits per byte, least significant first; the last byte has its
    // high bit set.
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b | 0x80);
            return;
        }
        out.push(b);
    }
}

fn get_varint(d: &[u8], at: &mut usize) -> Result<u64> {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let b = *d.get(*at).context("nib truncated")?;
        *at += 1;
        v |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 != 0 {
            return Ok(v);
        }
        shift += 7;
        if shift > 63 {
            bail!("bad varint in nib");
        }
    }
}

impl Archive {
    pub fn new() -> Archive {
        Archive::default()
    }

    /// Adds an object of `class` and returns its id. The first object added is the root.
    pub fn add(&mut self, class: &str) -> ObjId {
        self.objects.push(Object {
            class: class.into(),
            values: Vec::new(),
        });
        ObjId(self.objects.len() as u32 - 1)
    }

    pub fn set(&mut self, id: ObjId, key: &str, value: Value) {
        self.objects[id.0 as usize].values.push((key.into(), value));
    }

    /// Sets `key`, replacing its value if the object already has it.
    pub fn replace(&mut self, id: ObjId, key: &str, value: Value) {
        let values = &mut self.objects[id.0 as usize].values;
        match values.iter_mut().find(|(k, _)| k == key) {
            Some(v) => v.1 = value,
            None => values.push((key.into(), value)),
        }
    }

    pub fn object(&self, id: ObjId) -> &Object {
        &self.objects[id.0 as usize]
    }

    /// Adds an `NSString`.
    pub fn string(&mut self, s: &str) -> ObjId {
        let id = self.add("NSString");
        self.set(id, "NS.bytes", Value::Data(s.as_bytes().to_vec()));
        id
    }

    /// Adds an `NSArray` (or `NSMutableArray`) of objects.
    pub fn array(&mut self, class: &str, items: &[ObjId]) -> ObjId {
        let id = self.add(class);
        self.set(id, "NSInlinedValue", Value::Bool(true));
        for i in items {
            self.set(id, "UINibEncoderEmptyKey", Value::Object(*i));
        }
        id
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut classes: Vec<String> = Vec::new();
        let mut class_index: HashMap<&str, usize> = HashMap::new();
        let mut keys: Vec<&str> = Vec::new();
        let mut key_index: HashMap<&str, usize> = HashMap::new();
        for o in &self.objects {
            if !class_index.contains_key(o.class.as_str()) {
                class_index.insert(&o.class, classes.len());
                classes.push(o.class.clone());
            }
            for (k, _) in &o.values {
                if !key_index.contains_key(k.as_str()) {
                    key_index.insert(k, keys.len());
                    keys.push(k);
                }
            }
        }
        // Fallback classes go after the classes objects use.
        let mut extras: Vec<Vec<u32>> = vec![Vec::new(); classes.len()];
        for i in 0..classes.len() {
            if let Some(fb) = self.fallbacks.get(&classes[i]) {
                for f in fb {
                    let idx = match classes.iter().position(|c| c == f) {
                        Some(x) => x,
                        None => {
                            classes.push(f.clone());
                            extras.push(Vec::new());
                            classes.len() - 1
                        }
                    };
                    extras[i].push(idx as u32);
                }
            }
        }

        let mut objs = Vec::new();
        let mut vals = Vec::new();
        let mut first = 0u64;
        for o in &self.objects {
            put_varint(&mut objs, class_index[o.class.as_str()] as u64);
            put_varint(&mut objs, first);
            put_varint(&mut objs, o.values.len() as u64);
            first += o.values.len() as u64;
            for (k, v) in &o.values {
                put_varint(&mut vals, key_index[k.as_str()] as u64);
                match v {
                    Value::Int(i) => {
                        if let Ok(x) = i8::try_from(*i) {
                            vals.push(0);
                            vals.extend_from_slice(&x.to_le_bytes());
                        } else if let Ok(x) = i16::try_from(*i) {
                            vals.push(1);
                            vals.extend_from_slice(&x.to_le_bytes());
                        } else if let Ok(x) = i32::try_from(*i) {
                            vals.push(2);
                            vals.extend_from_slice(&x.to_le_bytes());
                        } else {
                            vals.push(3);
                            vals.extend_from_slice(&i.to_le_bytes());
                        }
                    }
                    Value::Bool(false) => vals.push(4),
                    Value::Bool(true) => vals.push(5),
                    Value::Float(f) => {
                        vals.push(6);
                        vals.extend_from_slice(&f.to_le_bytes());
                    }
                    Value::Double(f) => {
                        vals.push(7);
                        vals.extend_from_slice(&f.to_le_bytes());
                    }
                    Value::Data(d) => {
                        vals.push(8);
                        put_varint(&mut vals, d.len() as u64);
                        vals.extend_from_slice(d);
                    }
                    Value::Nil => vals.push(9),
                    Value::Object(o) => {
                        vals.push(10);
                        vals.extend_from_slice(&o.0.to_le_bytes());
                    }
                }
            }
        }
        let mut keyb = Vec::new();
        for k in &keys {
            put_varint(&mut keyb, k.len() as u64);
            keyb.extend_from_slice(k.as_bytes());
        }
        let mut clsb = Vec::new();
        for (c, ex) in classes.iter().zip(&extras) {
            put_varint(&mut clsb, c.len() as u64 + 1);
            put_varint(&mut clsb, ex.len() as u64);
            for e in ex {
                clsb.extend_from_slice(&e.to_le_bytes());
            }
            clsb.extend_from_slice(c.as_bytes());
            clsb.push(0);
        }

        let header = 10 + 40;
        let o_objs = header;
        let o_keys = o_objs + objs.len();
        let o_vals = o_keys + keyb.len();
        let o_cls = o_vals + vals.len();
        let mut out = Vec::with_capacity(o_cls + clsb.len());
        out.extend_from_slice(MAGIC);
        for x in [
            1u32,
            10,
            self.objects.len() as u32,
            o_objs as u32,
            keys.len() as u32,
            o_keys as u32,
            first as u32,
            o_vals as u32,
            classes.len() as u32,
            o_cls as u32,
        ] {
            out.extend_from_slice(&x.to_le_bytes());
        }
        out.extend_from_slice(&objs);
        out.extend_from_slice(&keyb);
        out.extend_from_slice(&vals);
        out.extend_from_slice(&clsb);
        out
    }

    pub fn parse(d: &[u8]) -> Result<Archive> {
        if d.get(..10) != Some(MAGIC.as_slice()) {
            bail!("not a NIBArchive");
        }
        let h = |i: usize| -> Result<usize> {
            let b = d.get(10 + 4 * i..14 + 4 * i).context("nib truncated")?;
            Ok(u32::from_le_bytes(b.try_into().unwrap()) as usize)
        };
        let (nobj, oobj, nkey, okey, nval, oval, ncls, ocls) =
            (h(2)?, h(3)?, h(4)?, h(5)?, h(6)?, h(7)?, h(8)?, h(9)?);
        let mut at = ocls;
        let mut classes = Vec::new();
        let mut class_extras = Vec::new();
        for _ in 0..ncls {
            let len = get_varint(d, &mut at)? as usize;
            let nex = get_varint(d, &mut at)? as usize;
            let mut ex = Vec::new();
            for _ in 0..nex {
                let b = d.get(at..at + 4).context("nib truncated")?;
                ex.push(u32::from_le_bytes(b.try_into().unwrap()) as usize);
                at += 4;
            }
            let name = d.get(at..at + len).context("nib truncated")?;
            at += len;
            classes.push(
                String::from_utf8_lossy(name.strip_suffix(&[0]).unwrap_or(name)).into_owned(),
            );
            class_extras.push(ex);
        }
        let mut fallbacks = HashMap::new();
        for (i, ex) in class_extras.iter().enumerate() {
            if !ex.is_empty() {
                fallbacks.insert(
                    classes[i].clone(),
                    ex.iter().filter_map(|x| classes.get(*x).cloned()).collect(),
                );
            }
        }
        at = okey;
        let mut keys = Vec::new();
        for _ in 0..nkey {
            let len = get_varint(d, &mut at)? as usize;
            let k = d.get(at..at + len).context("nib truncated")?;
            keys.push(String::from_utf8_lossy(k).into_owned());
            at += len;
        }
        at = oval;
        let mut values = Vec::new();
        for _ in 0..nval {
            let k = get_varint(d, &mut at)? as usize;
            let t = *d.get(at).context("nib truncated")?;
            at += 1;
            let mut take = |n: usize| -> Result<&[u8]> {
                let b = d.get(at..at + n).context("nib truncated")?;
                at += n;
                Ok(b)
            };
            let v = match t {
                0 => Value::Int(take(1)?[0] as i8 as i64),
                1 => Value::Int(i16::from_le_bytes(take(2)?.try_into().unwrap()) as i64),
                2 => Value::Int(i32::from_le_bytes(take(4)?.try_into().unwrap()) as i64),
                3 => Value::Int(i64::from_le_bytes(take(8)?.try_into().unwrap())),
                4 => Value::Bool(false),
                5 => Value::Bool(true),
                6 => Value::Float(f32::from_le_bytes(take(4)?.try_into().unwrap())),
                7 => Value::Double(f64::from_le_bytes(take(8)?.try_into().unwrap())),
                8 => {
                    let n = get_varint(d, &mut at)? as usize;
                    let b = d.get(at..at + n).context("nib truncated")?.to_vec();
                    at += n;
                    Value::Data(b)
                }
                9 => Value::Nil,
                10 => Value::Object(ObjId(u32::from_le_bytes(take(4)?.try_into().unwrap()))),
                _ => bail!("unknown nib value type {t}"),
            };
            let key = keys.get(k).context("bad nib key index")?.clone();
            values.push((key, v));
        }
        at = oobj;
        let mut objects = Vec::new();
        for _ in 0..nobj {
            let c = get_varint(d, &mut at)? as usize;
            let first = get_varint(d, &mut at)? as usize;
            let n = get_varint(d, &mut at)? as usize;
            objects.push(Object {
                class: classes.get(c).context("bad nib class index")?.clone(),
                values: values
                    .get(first..first + n)
                    .context("bad nib value range")?
                    .to_vec(),
            });
        }
        Ok(Archive { objects, fallbacks })
    }

    /// A readable dump, for tests and debugging.
    pub fn dump(&self) -> String {
        let mut s = String::new();
        for (i, o) in self.objects.iter().enumerate() {
            s += &format!("#{i} {}\n", o.class);
            for (k, v) in &o.values {
                let v = match v {
                    Value::Data(d) => match std::str::from_utf8(d) {
                        Ok(t) if k == "NS.bytes" || k == "NSRGB" => format!("{t:?}"),
                        _ => format!(
                            "data {}",
                            d.iter().map(|b| format!("{b:02x}")).collect::<String>()
                        ),
                    },
                    Value::Object(o) => format!("#{}", o.0),
                    other => format!("{other:?}"),
                };
                s += &format!("    {k} = {v}\n");
            }
        }
        s
    }
}

/// Encodes a list of doubles the way UIKit stores geometry (`CGRect`,
/// `CGPoint`, `CGSize`) in nibs: a 0x07 tag, then the values.
pub fn geometry(values: &[f64]) -> Value {
    let mut d = vec![7u8];
    for v in values {
        d.extend_from_slice(&v.to_le_bytes());
    }
    Value::Data(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints() {
        for v in [0u64, 1, 127, 128, 300, 1 << 20] {
            let mut b = Vec::new();
            put_varint(&mut b, v);
            let mut at = 0;
            assert_eq!(get_varint(&b, &mut at).unwrap(), v);
            assert_eq!(at, b.len());
        }
    }

    #[test]
    fn round_trip() {
        let mut a = Archive::new();
        let root = a.add("NSObject");
        let s = a.string("hello");
        let arr = a.array("NSArray", &[s]);
        let c = a.add("UIColor");
        a.set(c, "UIRed", Value::Float(0.5));
        a.set(root, "UINibTopLevelObjectsKey", Value::Object(arr));
        a.set(root, "UIColorKey", Value::Object(c));
        a.set(root, "Flag", Value::Bool(true));
        a.set(root, "Big", Value::Int(70000));
        a.set(root, "Bounds", geometry(&[0.0, 0.0, 10.0, 20.0]));
        a.set(root, "None", Value::Nil);
        a.fallbacks.insert("UIColor".into(), vec!["NSColor".into()]);
        let b = Archive::parse(&a.to_bytes()).unwrap();
        assert_eq!(b.objects, a.objects);
        assert_eq!(b.fallbacks["UIColor"], vec!["NSColor".to_string()]);
    }
}
